//! Cerrar una consola de verdad: el shell y todo lo que dejó andando.
//!
//! Soltar la consola solo le manda SIGHUP al shell (y espera a que salga). Aquí se termina toda
//! su sesión, también lo que quedó en segundo plano o ignora el SIGHUP. En Windows basta con
//! soltarla: al cerrar la consola de ConPTY, el sistema termina lo que colgaba de ella.
//!
//! Lo que se va a otra sesión a propósito y queda huérfano (un servidor de tmux) no se alcanza.

use std::time::Duration;

use crate::kit::console::Console;

/// Termina las consolas. `grace`: cuánto se espera a que salgan solos antes de matarlos.
/// Bloquea hasta entonces.
#[cfg(unix)]
pub fn end(consoles: Vec<Console>, grace: Duration) {
    if consoles.is_empty() {
        return;
    }
    let shells: Vec<(u32, bool)> = consoles.iter().map(|console| (console.pid(), console.exited())).collect();
    // La foto se toma antes de tocar nada: muerto el padre, los hijos quedan huérfanos.
    let mut family = members(&shells);
    signal(&family, libc::SIGHUP);
    // Un trabajo detenido (Ctrl+Z) no atiende el aviso hasta que sigue.
    signal(&family, libc::SIGCONT);
    drop(consoles);
    let deadline = std::time::Instant::now() + grace;
    while std::time::Instant::now() < deadline && family.iter().any(|&pid| alive(pid)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Lo que se haya sumado entretanto. Los shells ya salieron (o salen ahora).
    let gone: Vec<(u32, bool)> = shells.iter().map(|&(pid, exited)| (pid, exited || !alive(pid))).collect();
    for pid in members(&gone) {
        if !family.contains(&pid) {
            family.push(pid);
        }
    }
    signal(&family, libc::SIGKILL);
}

#[cfg(not(unix))]
pub fn end(consoles: Vec<Console>, _grace: Duration) {
    drop(consoles);
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // SAFETY: con señal 0 solo se consulta.
    pid > 1 && unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
}

#[cfg(unix)]
fn signal(pids: &[u32], signal: libc::c_int) {
    for &pid in pids {
        if alive(pid) {
            // SAFETY: señales a procesos que nacieron de estas consolas.
            unsafe { libc::kill(pid as libc::pid_t, signal) };
        }
    }
}

/// Los de la sesión de cada shell (`(pid, ya salió)`) y sus descendientes.
#[cfg(unix)]
fn members(shells: &[(u32, bool)]) -> Vec<u32> {
    let output = std::process::Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output();
    let table = output.map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default();
    let rows: Vec<(u32, u32)> = table
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace().map(|part| part.parse::<u32>().ok());
            Some((parts.next()??, parts.next()??))
        })
        .collect();
    // SAFETY: solo consulta la sesión de un proceso.
    let session = |pid: u32| unsafe { libc::getsid(pid as libc::pid_t) };
    let mut family: Vec<u32> = Vec::new();
    for &(shell, exited) in shells {
        // Con el shell ya cosechado, un proceso vivo con su número es de otro: mientras quede
        // alguien de su sesión, el sistema no lo reutiliza.
        if shell <= 1 || (exited && alive(shell)) {
            continue;
        }
        family.extend(rows.iter().map(|row| row.0).filter(|&pid| session(pid) == shell as libc::pid_t || (!exited && pid == shell)));
    }
    let mut next = 0;
    while next < family.len() {
        let parent = family[next];
        for &(pid, ppid) in &rows {
            if ppid == parent && !family.contains(&pid) {
                family.push(pid);
            }
        }
        next += 1;
    }
    // La tabla incluye al propio `ps`, que es de la sesión de la pill, no de estas.
    family.retain(|&pid| pid > 1 && pid != std::process::id());
    family
}
