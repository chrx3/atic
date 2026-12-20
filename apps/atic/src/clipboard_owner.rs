//! La pill es dueña del historial del portapapeles: corre el watcher de
//! `atic-clipboard`, que guarda en `history.json` de Atic. El panel lo sigue
//! leyendo de ahí (`history.rs`), igual que cuando lo escribía la app de Tauri.
//!
//! Solo con `native_pill`: sin ella, el dueño es Tauri y aquí no se captura.
//! Se mira `config.json` en cada vuelta del watcher (con caché por fecha de
//! modificación), así que apagar el historial en Ajustes surte efecto en el
//! acto.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use atic_clipboard::{History, Hooks};
use atic_core::{AppDirs, Config, MutexExt};

/// El historial en memoria y su carpeta, para fijar y borrar desde el panel.
static SHARED: OnceLock<(Arc<Mutex<History>>, PathBuf)> = OnceLock::new();
/// `native_pill` según la última lectura de `config.json`.
static OWNER: AtomicBool = AtomicBool::new(false);

/// Arranca el watcher. No hace nada si no se encuentra la carpeta de Atic.
pub fn start() {
    let Ok(dirs) = AppDirs::new() else {
        tracing::warn!("portapapeles: sin carpeta de datos de Atic");
        return;
    };
    let dir = dirs.clipboard_dir();
    let shared = Arc::new(Mutex::new(History::load(&dir)));
    let _ = SHARED.set((shared.clone(), dir.clone()));
    let mut owner = Owner::new(dirs.config_path());
    owner.capturing();
    atic_clipboard::spawn_watcher(
        shared,
        dir,
        Hooks {
            enabled: Box::new(move || owner.capturing()),
            image_label,
            on_change: Box::new(|change| {
                // Lo nuevo viaja al celular si el portapapeles compartido está
                // encendido (`phone.rs`).
                if let atic_clipboard::Change::Text(text) = change {
                    crate::phone::clipboard_copied(text);
                }
                emit_copied(&change);
            }),
        },
    );
}

/// Cuánto del texto copiado viaja en el evento `clipboard.copied`.
const EVENT_TEXT_CHARS: usize = 2000;

/// Lo último que copió una automatización (`clipboard.copy`): su regla, el texto (`None` si
/// fue una imagen) y cuándo. El vigilante del portapapeles lo ve en otro hilo, así que el
/// `CAUSE` de `automations` no llega: con esto la regla no se dispara con su propia copia.
static RULE_COPY: std::sync::Mutex<Option<(String, Option<String>, std::time::Instant)>> = std::sync::Mutex::new(None);
const RULE_COPY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) fn note_rule_copy(rule: String, text: Option<&str>) {
    *RULE_COPY.lock().unwrap_or_else(|e| e.into_inner()) = Some((rule, text.map(str::to_string), std::time::Instant::now()));
}

/// La regla que causó este cambio, si lo copió una automatización hace poco.
fn rule_of(change: &atic_clipboard::Change<'_>) -> Option<String> {
    let mut slot = RULE_COPY.lock().unwrap_or_else(|e| e.into_inner());
    let (rule, text, at) = slot.as_ref()?;
    if at.elapsed() > RULE_COPY_WINDOW {
        *slot = None;
        return None;
    }
    let same = match change {
        atic_clipboard::Change::Text(copied) => text.as_deref() == Some(*copied),
        atic_clipboard::Change::Image => text.is_none(),
    };
    if !same {
        return None;
    }
    let rule = rule.clone();
    *slot = None;
    Some(rule)
}

/// Avisa a las automatizaciones que entró algo nuevo al historial. El texto sale con lo que
/// parece una clave tapado (`secrets::mask`).
fn emit_copied(change: &atic_clipboard::Change<'_>) {
    let payload = match change {
        atic_clipboard::Change::Text(text) => {
            let (masked, _) = crate::secrets::mask(text);
            let shown: String = masked.chars().take(EVENT_TEXT_CHARS).collect();
            serde_json::json!({ "kind": "text", "text": shown, "path": "" })
        }
        atic_clipboard::Change::Image => {
            let path = with_history(|history, _| history.items.first().and_then(|item| item.image_path.clone())).flatten().unwrap_or_default();
            serde_json::json!({ "kind": "image", "text": "", "path": path })
        }
    };
    crate::events::emit_caused("clipboard.copied", payload, rule_of(change));
}

/// La pill es la dueña de `history.json` (`native_pill`): fijar y borrar van
/// ahí y no a su `local.json`.
pub fn owns() -> bool {
    SHARED.get().is_some() && OWNER.load(Ordering::Relaxed)
}

/// Fija o suelta un ítem en `history.json`. `false` si la pill no es la dueña
/// o el ítem no está.
pub fn set_pinned(id: &str, pinned: bool) -> bool {
    let Some((shared, dir)) = SHARED.get().filter(|_| owns()) else {
        return false;
    };
    shared.lock_or_recover().set_pinned(dir, id, pinned)
}

/// Borra un ítem de `history.json` (no vuelve aunque se copie otra vez).
/// `false` si la pill no es la dueña o el ítem no está.
pub fn delete(id: &str) -> bool {
    let Some((shared, dir)) = SHARED.get().filter(|_| owns()) else {
        return false;
    };
    shared.lock_or_recover().delete(dir, id).is_some()
}

/// El historial compartido y su carpeta, si la pill es la dueña: para lo que
/// trae y borra el celular.
pub fn with_history<R>(f: impl FnOnce(&mut History, &std::path::Path) -> R) -> Option<R> {
    let (shared, dir) = SHARED.get().filter(|_| owns())?;
    Some(f(&mut shared.lock_or_recover(), dir))
}

pub(crate) fn image_label(width: usize, height: usize) -> String {
    crate::i18n::tf("pill.clipboard.imageLabel", &[("w", &width), ("h", &height)])
}

/// Si la pill debe capturar, releyendo `config.json` solo cuando cambia.
struct Owner {
    path: PathBuf,
    modified: Option<SystemTime>,
    capturing: bool,
}

impl Owner {
    fn new(path: PathBuf) -> Self {
        Self { path, modified: None, capturing: false }
    }

    fn capturing(&mut self) -> bool {
        let modified = std::fs::metadata(&self.path).and_then(|meta| meta.modified()).ok();
        if modified != self.modified || modified.is_none() {
            self.modified = modified;
            let cfg = Config::load(&self.path);
            OWNER.store(cfg.native_pill, Ordering::Relaxed);
            self.capturing = should_capture(&cfg);
        }
        self.capturing
    }
}

fn should_capture(cfg: &Config) -> bool {
    // La pill de desarrollo no: lo guarda la de siempre.
    cfg.native_pill && cfg.clipboard_history && !crate::dev::on()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captura_solo_con_la_pill_nativa_y_el_historial_encendido() {
        let mut cfg = Config::default();
        cfg.native_pill = true;
        cfg.clipboard_history = true;
        assert!(should_capture(&cfg));
        cfg.native_pill = false;
        assert!(!should_capture(&cfg));
        cfg.native_pill = true;
        cfg.clipboard_history = false;
        assert!(!should_capture(&cfg));
    }
}
