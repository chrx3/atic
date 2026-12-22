//! La pill es dueña del historial del portapapeles: corre el watcher de
//! `atic-clipboard`, que guarda en la base de Atic (`history.db3`). El panel la
//! lee por su cuenta (`history.rs`).
//!
//! Solo con `native_pill`: sin ella, el dueño es Tauri y aquí no se captura.
//! Se mira `config.json` en cada vuelta del watcher (con caché por fecha de
//! modificación), así que apagar el historial en Ajustes surte efecto en el
//! acto.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use atic_clipboard::{History, Hooks, Removed, Stats, Store};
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
    let demo = crate::history::demo_dir();
    let dir = demo.map_or_else(|| dirs.clipboard_dir(), Path::to_path_buf);
    let mut history = History::load(&dir);
    let own = dir.clone();
    history.on_removed(move |removed| forget(&own, removed));
    let shared = Arc::new(Mutex::new(history));
    let _ = SHARED.set((shared.clone(), dir.clone()));
    // Con los datos de prueba no se captura ni se lee la configuración.
    if demo.is_some() {
        OWNER.store(true, Ordering::Relaxed);
        return;
    }
    let mut owner = Owner::new(dirs.config_path());
    owner.capturing();
    let mut retention = Owner::new(dirs.config_path());
    if !crate::dev::on() {
        clean_up(dir.clone());
    }
    atic_clipboard::spawn_watcher(
        shared,
        dir,
        Hooks {
            enabled: Box::new(move || owner.capturing()),
            retention_days: Box::new(move || retention.retention_days()),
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

/// Lo que la pill guarda aparte de cada imagen (su miniatura y el texto que
/// leyó) se va con ella.
fn forget(dir: &Path, removed: &[Removed]) {
    let images: Vec<&Removed> = removed.iter().filter(|item| item.image_path.is_some()).collect();
    let keys: Vec<String> = images
        .iter()
        .map(|item| crate::clipboard::ocr_index::key(&item.fingerprint, "", 0))
        .collect();
    crate::clipboard::ocr_index::forget(&keys);
    // Las miniaturas de las capturas quedan: la captura sigue existiendo.
    let own: Vec<&Path> = images
        .iter()
        .filter_map(|item| item.image_path.as_deref().map(Path::new))
        .filter(|path| path.starts_with(dir))
        .collect();
    crate::clipboard::forget_thumbnails(&own);
}

/// Al arrancar, en otro hilo: los PNG que quedaron sin dueño y el texto leído de
/// imágenes que ya no están.
fn clean_up(dir: PathBuf) {
    let spawned = std::thread::Builder::new().name("portapapeles-limpieza".into()).spawn(move || {
        let Ok(store) = Store::open(&dir) else {
            return;
        };
        let orphans = store.sweep_orphans();
        if orphans > 0 {
            tracing::info!(orphans, "portapapeles: imágenes sin dueño borradas");
        }
        if let Ok(images) = store.images() {
            let keys = images
                .iter()
                .map(|(path, fingerprint)| {
                    let file_name = Path::new(path).file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
                    let size = std::fs::metadata(path).map_or(0, |meta| meta.len());
                    crate::clipboard::ocr_index::key(fingerprint, &file_name, size)
                })
                .collect();
            crate::clipboard::ocr_index::retain(&keys);
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "portapapeles: no se pudo abrir el hilo de limpieza");
    }
}

/// Cuánto hay guardado. Lee el disco: para un hilo de fondo.
pub fn stats() -> Option<Stats> {
    Some(Store::open(&crate::history::dir()?).ok()?.stats())
}

/// Cuántos ítems se borrarían con un plazo de `days` días.
pub fn expiring(days: u32) -> Option<u64> {
    let store = Store::open(&crate::history::dir()?).ok()?;
    Some(store.count_unpinned_before(atic_clipboard::retention_cutoff(days, atic_clipboard::now_ms())))
}

/// Aplica el plazo ya, sin esperar al watcher. `None` si la pill no es la dueña.
pub fn apply_retention(days: u32) -> Option<usize> {
    with_history(|history, dir| history.apply_retention(dir, days))
}

/// Vacía el historial (lo fijado se queda). `None` si la pill no es la dueña.
pub fn clear() -> Option<usize> {
    with_history(|history, dir| history.clear(dir))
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
            let path = with_history(|history, _| history.latest().and_then(|item| item.image_path)).flatten().unwrap_or_default();
            serde_json::json!({ "kind": "image", "text": "", "path": path })
        }
    };
    crate::events::emit_caused("clipboard.copied", payload, rule_of(change));
}

/// La pill es la dueña del historial (`native_pill`): fijar y borrar van ahí y
/// no a su `local.json`.
pub fn owns() -> bool {
    SHARED.get().is_some() && OWNER.load(Ordering::Relaxed)
}

/// Fija o suelta un ítem del historial. `false` si la pill no es la dueña
/// o el ítem no está.
pub fn set_pinned(id: &str, pinned: bool) -> bool {
    let Some((shared, dir)) = SHARED.get().filter(|_| owns()) else {
        return false;
    };
    shared.lock_or_recover().set_pinned(dir, id, pinned)
}

/// Borra un ítem del historial (no vuelve aunque se copie otra vez).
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

/// Si la pill debe capturar y con qué plazo, releyendo `config.json` solo
/// cuando cambia.
struct Owner {
    path: PathBuf,
    modified: Option<SystemTime>,
    capturing: bool,
    retention_days: u32,
}

impl Owner {
    fn new(path: PathBuf) -> Self {
        Self { path, modified: None, capturing: false, retention_days: 0 }
    }

    fn refresh(&mut self) {
        let modified = std::fs::metadata(&self.path).and_then(|meta| meta.modified()).ok();
        if modified != self.modified || modified.is_none() {
            self.modified = modified;
            let cfg = Config::load(&self.path);
            OWNER.store(cfg.native_pill, Ordering::Relaxed);
            self.capturing = should_capture(&cfg);
            self.retention_days = retention_of(&cfg);
        }
    }

    fn capturing(&mut self) -> bool {
        self.refresh();
        self.capturing
    }

    fn retention_days(&mut self) -> u32 {
        self.refresh();
        self.retention_days
    }
}

fn should_capture(cfg: &Config) -> bool {
    // La pill de desarrollo no: lo guarda la de siempre.
    cfg.native_pill && cfg.clipboard_history && !crate::dev::on()
}

/// El plazo que se aplica solo. Vale aunque no se esté guardando lo nuevo, pero
/// la pill de desarrollo no borra nada por su cuenta.
fn retention_of(cfg: &Config) -> u32 {
    if cfg.native_pill && !crate::dev::on() {
        cfg.clipboard_retention_days
    } else {
        0
    }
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

    #[test]
    fn el_plazo_vale_con_el_historial_apagado_y_no_sin_la_pill_nativa() {
        let mut cfg = Config::default();
        cfg.native_pill = true;
        cfg.clipboard_history = false;
        cfg.clipboard_retention_days = 30;
        assert_eq!(retention_of(&cfg), 30);
        cfg.native_pill = false;
        assert_eq!(retention_of(&cfg), 0);
    }
}
