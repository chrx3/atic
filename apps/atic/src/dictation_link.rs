//! El micrófono de Atic Code: le pide el dictado a la pill, que es la dueña del
//! micrófono, y sigue en qué va para pintar el botón.
//!
//! En Mac, Atic Code corre en su propio proceso (`Atic Code.app`): el pedido y la
//! fase van por archivos en la carpeta de la pill. Si comparten proceso, van en
//! memoria.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const REQUEST_FILE: &str = "dictation-request";
const LIVE_FILE: &str = "dictation-live.json";
/// Con el micrófono abierto, el nivel se cuenta a lo más cada tanto.
const LEVEL_EVERY: Duration = Duration::from_millis(40);
/// Un pedido más viejo que esto no se atiende: nadie espera ya ese dictado.
const REQUEST_MAX_AGE: Duration = Duration::from_secs(3);
/// Lo que se espera a que la pill tome el pedido antes de darla por cerrada.
pub const CLAIM_WAIT: Duration = Duration::from_millis(1500);

/// En qué va el dictado, para el botón.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MicPhase {
    #[default]
    Idle,
    Listening,
    Transcribing,
}

/// Lo que la pill cuenta del dictado en curso. En reposo va vacío: lo dicho no queda
/// en el disco.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Live {
    pub phase: MicPhase,
    /// El nivel del micrófono, de 0 a 1.
    pub level: f32,
    /// Lo reconocido en vivo: lo que ya no cambia y lo provisorio.
    pub confirmed: String,
    pub volatile: String,
}

/// La pill corre en este proceso.
static PILL_HERE: AtomicBool = AtomicBool::new(false);
static REQUESTED: AtomicBool = AtomicBool::new(false);
static PUBLISHED: Mutex<Option<(Live, Instant)>> = Mutex::new(None);

/// La pill arrancó: los pedidos de este proceso le llegan en memoria.
pub fn register_pill() {
    PILL_HERE.store(true, Ordering::Relaxed);
    publish(Live::default());
}

/// La pill cuenta en qué va el dictado. Solo escribe si cambió.
pub fn publish(live: Live) {
    let Ok(mut last) = PUBLISHED.lock() else { return };
    if let Some((previous, at)) = last.as_ref() {
        let only_level = previous.phase == live.phase && previous.confirmed == live.confirmed && previous.volatile == live.volatile;
        if *previous == live || (only_level && at.elapsed() < LEVEL_EVERY) {
            return;
        }
    }
    if let (Some(path), Ok(body)) = (crate::paths::file(LIVE_FILE), serde_json::to_vec(&live)) {
        // Aparte y renombrado: quien lee nunca lo ve a medias.
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    *last = Some((live, Instant::now()));
}

/// En qué va el dictado de la pill.
pub fn live() -> Live {
    if PILL_HERE.load(Ordering::Relaxed) {
        return PUBLISHED.lock().ok().and_then(|last| last.as_ref().map(|(live, _)| live.clone())).unwrap_or_default();
    }
    crate::paths::file(LIVE_FILE).and_then(|path| std::fs::read(path).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Pide empezar o terminar el dictado. Devuelve el archivo del pedido si va a otro
/// proceso: si pasado [`CLAIM_WAIT`] sigue ahí, la pill no está ([`unclaimed`]).
pub fn request() -> Option<PathBuf> {
    if PILL_HERE.load(Ordering::Relaxed) {
        REQUESTED.store(true, Ordering::Relaxed);
        return None;
    }
    let path = crate::paths::file(REQUEST_FILE)?;
    if let Err(error) = std::fs::write(&path, b"toggle") {
        tracing::warn!(%error, "dictado: no se pudo dejar el pedido para la pill");
    }
    Some(path)
}

/// Nadie tomó el pedido: lo retira y deja la fase en reposo (la de una pill que se
/// cerró dictando quedaba en «escuchando»).
pub fn unclaimed(path: &Path) -> bool {
    let left = std::fs::remove_file(path).is_ok();
    if left {
        if let Some(live) = crate::paths::file(LIVE_FILE) {
            let _ = std::fs::remove_file(live);
        }
    }
    left
}

/// La pill toma el pedido, una sola vez.
pub fn take_request() -> bool {
    if REQUESTED.swap(false, Ordering::Relaxed) {
        return true;
    }
    crate::paths::file(REQUEST_FILE).is_some_and(|path| claim(&path))
}

fn claim(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let fresh = meta.modified().ok().and_then(|at| at.elapsed().ok()).is_none_or(|age| age <= REQUEST_MAX_AGE);
    std::fs::remove_file(path).is_ok() && fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_publicado_se_lee_igual_desde_el_otro_proceso() {
        let live = Live { phase: MicPhase::Listening, level: 0.5, confirmed: "¿Qué".into(), volatile: " tal".into() };
        let text = serde_json::to_string(&live).unwrap();
        assert!(text.contains("\"listening\""));
        assert_eq!(serde_json::from_str::<Live>(&text).unwrap(), live);
    }

    #[test]
    fn el_pedido_se_toma_una_vez_y_el_viejo_se_descarta() {
        let path = crate::paths::data_dir().unwrap().join("dictation-request-prueba");
        std::fs::write(&path, b"toggle").unwrap();
        assert!(claim(&path));
        assert!(!claim(&path));

        std::fs::write(&path, b"toggle").unwrap();
        let old = std::time::SystemTime::now() - REQUEST_MAX_AGE * 2;
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
        assert!(!claim(&path));
        assert!(!path.exists());
    }
}
