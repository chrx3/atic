//! Los menús de la app (Archivo, Edición…) que se muestran solo al pasar el mouse por la barra
//! de menús, como en el iPad: una opción de macOS 27 que Ajustes del Sistema no ofrece. Es
//! `MenuBarShowMenuItemsOnHover`, en la carpeta de grupo `com.apple.MenuBar`.
//!
//! Esa carpeta está protegida: sin Acceso total al disco, macOS niega leerla o escribirla y no
//! muestra ningún aviso. Por eso lo que se ve es lo último que se eligió aquí, y si lo niega el
//! panel lo explica y lleva a Ajustes del Sistema (`ask_access`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use super::os::Outcome;

/// La primera versión de macOS que la trae.
const SINCE: u32 = 27;

/// Lo que se muestra: lo elegido, aunque todavía se esté aplicando.
static GOAL: Mutex<Option<bool>> = Mutex::new(None);
/// De a uno: lo elegido y los reintentos de `ask_access` no se cruzan.
static TURN: Mutex<()> = Mutex::new(());
static ACCESS: Mutex<Access> = Mutex::new(Access { wanted: None, waiting: false });

/// Cada cuánto se reintenta con Ajustes del Sistema abierto, y cuántas veces (5 minutos).
const RETRY_EVERY: Duration = Duration::from_secs(3);
const RETRIES: u32 = 100;

struct Access {
    /// Lo que se eligió y macOS no dejó aplicar.
    wanted: Option<bool>,
    /// Se está esperando a que la persona dé el permiso.
    waiting: bool,
}

/// Lo que el panel dice bajo la opción cuando macOS no la dejó cambiar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// Falta el permiso.
    NeedsAccess,
    /// Ajustes del Sistema ya se abrió: se aplica solo cuando lo den.
    Waiting,
}

pub fn blocked() -> Option<Blocked> {
    let access = lock(&ACCESS);
    access.wanted.map(|_| if access.waiting { Blocked::Waiting } else { Blocked::NeedsAccess })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lo último que se aplicó.
fn applied() -> bool {
    file().is_some_and(|path| load(&path))
}

/// Si los menús se muestran solo al pasar el mouse. `None`: este macOS no lo tiene.
pub fn on_hover() -> Option<bool> {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    if !*SUPPORTED.get_or_init(|| product_version().is_some_and(|v| supported(&v))) {
        return None;
    }
    Some(*lock(&GOAL).get_or_insert_with(applied))
}

/// Lo aplica en un hilo aparte: el de Sistema (volumen, brillo) tiene que seguir andando. Si
/// macOS no deja, vuelve a lo de antes y queda en `blocked`.
pub fn set_on_hover(on: bool) {
    *lock(&GOAL) = Some(on);
    std::thread::spawn(move || {
        let _turn = lock(&TURN);
        // Mientras esperaba su turno se eligió lo otro.
        if *lock(&GOAL) != Some(on) {
            return;
        }
        // Volver a lo que ya había es arrepentirse: no hay nada que aplicar ni permiso que pedir.
        if lock(&ACCESS).wanted.is_some() && on == applied() {
            lock(&ACCESS).wanted = None;
            return;
        }
        if let Err(error) = apply(on) {
            tracing::warn!(%error, on, "sistema: macOS no dejó cambiar los menús de la barra");
            let mut goal = lock(&GOAL);
            if *goal == Some(on) {
                *goal = Some(applied());
            }
            drop(goal);
            lock(&ACCESS).wanted = Some(on);
        }
    });
}

/// Abre Ajustes del Sistema en Acceso total al disco (macOS no deja pedirlo con un aviso) y
/// aplica lo elegido apenas lo den.
pub fn ask_access(outcomes: &Arc<Mutex<Vec<Outcome>>>) {
    let _ = Command::new("/usr/bin/open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles").spawn();
    {
        let mut access = lock(&ACCESS);
        if access.wanted.is_none() || access.waiting {
            return;
        }
        access.waiting = true;
    }
    let outcomes = outcomes.clone();
    std::thread::spawn(move || {
        for _ in 0..RETRIES {
            std::thread::sleep(RETRY_EVERY);
            let _turn = lock(&TURN);
            // Se arrepintió, o se aplicó por otro lado.
            let Some(on) = lock(&ACCESS).wanted else { break };
            // Acaba de elegir otra cosa: que pase primero.
            if *lock(&GOAL) != Some(applied()) {
                continue;
            }
            if apply(on).is_ok() {
                *lock(&GOAL) = Some(on);
                break;
            }
        }
        let mut access = lock(&ACCESS);
        access.waiting = false;
        let failed = access.wanted.is_some();
        drop(access);
        if failed {
            super::os::report(&outcomes, Err(crate::i18n::t("pill.system.menusDenied").to_string()));
        }
    });
}

/// Lo escribe y lo recuerda.
fn apply(on: bool) -> Result<(), String> {
    write(on)?;
    if let Some(path) = file() {
        save(&path, on);
    }
    lock(&ACCESS).wanted = None;
    Ok(())
}

fn write(on: bool) -> Result<(), String> {
    let out = Command::new("/usr/bin/defaults")
        .args(["-container", "com.apple.MenuBar", "write", "com.apple.MenuBar", "MenuBarShowMenuItemsOnHover", "-bool"])
        .arg(if on { "true" } else { "false" })
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn product_version() -> Option<String> {
    let out = Command::new("/usr/sbin/sysctl").args(["-n", "kern.osproductversion"]).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn supported(version: &str) -> bool {
    version.trim().split('.').next().and_then(|major| major.parse::<u32>().ok()).is_some_and(|major| major >= SINCE)
}

fn file() -> Option<PathBuf> {
    crate::paths::file("menu_bar_hover.json")
}

fn load(path: &Path) -> bool {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(false)
}

fn save(path: &Path, on: bool) {
    if let Err(error) = std::fs::write(path, on.to_string()) {
        tracing::warn!(%error, "sistema: no se pudo guardar cómo quedaron los menús de la barra");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_menus_al_pasar_el_mouse_solo_desde_macos_27() {
        assert!(supported("27.2.1\n"));
        assert!(supported("28.0"));
        assert!(!supported("26.5"));
        assert!(!supported(""));
    }

    #[test]
    fn recuerda_lo_elegido_y_un_archivo_danado_vale_como_apagado() {
        let path = std::env::temp_dir().join(format!("atic-menu-bar-{}.json", std::process::id()));
        assert!(!load(&path));
        save(&path, true);
        assert!(load(&path));
        std::fs::write(&path, "roto").unwrap();
        assert!(!load(&path));
        let _ = std::fs::remove_file(&path);
    }
}
