//! Los menús de la app (Archivo, Edición…) que se muestran solo al pasar el mouse por la barra
//! de menús, como en el iPad: una opción de macOS 27 que Ajustes del Sistema no ofrece. Es
//! `MenuBarShowMenuItemsOnHover`, en la carpeta de grupo `com.apple.MenuBar`.
//!
//! Esa carpeta está protegida: leerla o escribirla hace que macOS pregunte si Atic puede
//! acceder a los datos de otras apps. Por eso solo se toca cuando la persona elige, nunca al
//! abrir el panel, y lo que se muestra es lo último que se eligió aquí.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

use super::os::Outcome;

/// La primera versión de macOS que la trae.
const SINCE: u32 = 27;

/// Lo que se muestra: lo elegido, aunque todavía se esté aplicando.
static GOAL: Mutex<Option<bool>> = Mutex::new(None);
/// De a uno: el aviso de macOS puede quedar esperando respuesta.
static TURN: Mutex<()> = Mutex::new(());

/// Si los menús se muestran solo al pasar el mouse. `None`: este macOS no lo tiene.
pub fn on_hover() -> Option<bool> {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    if !*SUPPORTED.get_or_init(|| product_version().is_some_and(|v| supported(&v))) {
        return None;
    }
    let mut goal = GOAL.lock().unwrap_or_else(|e| e.into_inner());
    Some(*goal.get_or_insert_with(|| file().is_some_and(|path| load(&path))))
}

/// Lo aplica en un hilo aparte: con el aviso de macOS abierto, el de Sistema (volumen, brillo)
/// tiene que seguir andando. Si no se pudo, vuelve a lo de antes y lo dice en el panel.
pub fn set_on_hover(on: bool, outcomes: &Arc<Mutex<Vec<Outcome>>>) {
    *GOAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(on);
    let outcomes = outcomes.clone();
    std::thread::spawn(move || {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        // Mientras esperaba su turno se eligió lo otro.
        if *GOAL.lock().unwrap_or_else(|e| e.into_inner()) != Some(on) {
            return;
        }
        match write(on) {
            Ok(()) => {
                if let Some(path) = file() {
                    save(&path, on);
                }
            }
            Err(error) => {
                tracing::warn!(%error, on, "sistema: macOS no dejó cambiar los menús de la barra");
                let mut goal = GOAL.lock().unwrap_or_else(|e| e.into_inner());
                if *goal == Some(on) {
                    *goal = Some(file().is_some_and(|path| load(&path)));
                }
                drop(goal);
                super::os::report(&outcomes, Err(crate::i18n::t("pill.system.menusDenied").to_string()));
            }
        }
    });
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
