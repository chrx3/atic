//! La pill con hot reload (`scripts/pill-hot-mac.sh`) la abre `dx` como proceso hijo,
//! y macOS revisa los permisos (Accesibilidad, Monitoreo de entrada, Pantalla) del
//! «responsable» de la cadena: la terminal u OpenCode, no la pill. Pedía todo de
//! nuevo aunque «Atic Pill» ya los tuviera, y darlos la reiniciaba fuera de `dx`.
//!
//! Con `PILL_HOT_RELOAD` (lo pone el script), la pill se vuelve a lanzar como hija
//! responsable de sí misma (`responsibility_spawnattrs_setdisclaim`, lo mismo que
//! hace Terminal) con el mismo entorno, así que se conecta igual a `dx`. El padre
//! la espera para que `dx` la siga viendo viva, y la hija se cierra si el padre
//! muere (`dx` lo mata al recompilar). La hija recibe el PID del padre en
//! `GPUI_HOT_RELOAD_PID`: `dx` dirige los parches a ese PID.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt;

const CHILD: &str = "PILL_HOT_CHILD";

extern "C" {
    // Privada pero estable desde macOS 10.14; la usan Terminal, iTerm y Chromium.
    fn responsibility_spawnattrs_setdisclaim(attrs: *mut libc::posix_spawnattr_t, disclaim: libc::c_int) -> libc::c_int;
}

/// En la pill de hot reload: lanza la hija y no vuelve (sale con su código). En la
/// hija, vigila al padre. Fuera de ese modo no hace nada.
pub fn relaunch_disclaimed() {
    if std::env::var_os("PILL_HOT_RELOAD").is_none() {
        return;
    }
    if std::env::var_os(CHILD).is_some() {
        watch_parent();
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let cstr = |s: &std::ffi::OsStr| CString::new(s.as_bytes()).ok();
    let Some(path) = cstr(exe.as_os_str()) else { return };
    let args: Vec<CString> = std::env::args_os().filter_map(|a| cstr(&a)).collect();
    let mut env: Vec<CString> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let mut pair = OsString::from(k);
            pair.push("=");
            pair.push(v);
            cstr(&pair)
        })
        .collect();
    env.extend(CString::new(format!("{CHILD}=1")));
    // `dx` manda cada parche al PID que lanzó (este padre): sin esto, la hija los descartaba
    // y el hot reload «parchaba» sin cambiar nada (`vendor/gpui/src/hot_reload.rs`).
    env.extend(CString::new(format!("GPUI_HOT_RELOAD_PID={}", std::process::id())));
    let mut argv: Vec<*mut libc::c_char> = args.iter().map(|a| a.as_ptr() as *mut _).collect();
    argv.push(std::ptr::null_mut());
    let mut envp: Vec<*mut libc::c_char> = env.iter().map(|e| e.as_ptr() as *mut _).collect();
    envp.push(std::ptr::null_mut());
    // SAFETY: `attrs`, `argv` y `envp` viven hasta después de `posix_spawn`, y las
    // listas terminan en nulo.
    unsafe {
        let mut attrs: libc::posix_spawnattr_t = std::mem::zeroed();
        if libc::posix_spawnattr_init(&mut attrs) != 0 {
            return;
        }
        responsibility_spawnattrs_setdisclaim(&mut attrs, 1);
        let mut pid: libc::pid_t = 0;
        let spawned = libc::posix_spawn(&mut pid, path.as_ptr(), std::ptr::null(), &attrs, argv.as_ptr(), envp.as_ptr());
        libc::posix_spawnattr_destroy(&mut attrs);
        if spawned != 0 {
            eprintln!("hot reload: no se pudo relanzar la pill ({spawned}); sigue sin sus permisos");
            return;
        }
        let mut status: libc::c_int = 0;
        libc::waitpid(pid, &mut status, 0);
        let code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 1 };
        std::process::exit(code);
    }
}

/// La hija se cierra cuando el padre (el que lanzó `dx`) ya no está.
fn watch_parent() {
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        // SAFETY: `getppid` no tiene precondiciones.
        if unsafe { libc::getppid() } == 1 {
            std::process::exit(0);
        }
    });
}
