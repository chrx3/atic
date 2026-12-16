//! El micrófono de Atic Code: le pide el dictado a la pill, que es la dueña del
//! micrófono, y sigue en qué va para pintar el botón.
//!
//! En Mac, Atic Code corre en su propio proceso (`Atic Code.app`): el pedido y la
//! fase van por archivos en la carpeta de la pill. Si comparten proceso, van en
//! memoria.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const REQUEST_FILE: &str = "dictation-request";
const PHASE_FILE: &str = "dictation-phase";
/// Un pedido más viejo que esto no se atiende: nadie espera ya ese dictado.
const REQUEST_MAX_AGE: Duration = Duration::from_secs(3);
/// Lo que se espera a que la pill tome el pedido antes de darla por cerrada.
pub const CLAIM_WAIT: Duration = Duration::from_millis(1500);

/// En qué va el dictado, para el botón.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MicPhase {
    #[default]
    Idle,
    Listening,
    Transcribing,
}

impl MicPhase {
    fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listening => "listening",
            Self::Transcribing => "transcribing",
        }
    }

    fn parse(text: &str) -> Self {
        match text.trim() {
            "listening" => Self::Listening,
            "transcribing" => Self::Transcribing,
            _ => Self::Idle,
        }
    }
}

/// La pill corre en este proceso.
static PILL_HERE: AtomicBool = AtomicBool::new(false);
static REQUESTED: AtomicBool = AtomicBool::new(false);
static PHASE: AtomicU8 = AtomicU8::new(0);
static PUBLISHED: Mutex<Option<MicPhase>> = Mutex::new(None);

/// La pill arrancó: los pedidos de este proceso le llegan en memoria.
pub fn register_pill() {
    PILL_HERE.store(true, Ordering::Relaxed);
    publish(MicPhase::Idle);
}

/// La pill cuenta en qué va el dictado. Solo escribe si cambió.
pub fn publish(phase: MicPhase) {
    let Ok(mut last) = PUBLISHED.lock() else { return };
    if *last == Some(phase) {
        return;
    }
    *last = Some(phase);
    PHASE.store(phase as u8, Ordering::Relaxed);
    if let Some(path) = crate::paths::file(PHASE_FILE) {
        let _ = std::fs::write(path, phase.name());
    }
}

/// En qué va el dictado de la pill.
pub fn phase() -> MicPhase {
    if PILL_HERE.load(Ordering::Relaxed) {
        return match PHASE.load(Ordering::Relaxed) {
            1 => MicPhase::Listening,
            2 => MicPhase::Transcribing,
            _ => MicPhase::Idle,
        };
    }
    crate::paths::file(PHASE_FILE).and_then(|path| std::fs::read_to_string(path).ok()).map(|text| MicPhase::parse(&text)).unwrap_or_default()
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
        if let Some(phase) = crate::paths::file(PHASE_FILE) {
            let _ = std::fs::remove_file(phase);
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
    fn la_fase_se_lee_como_se_escribe() {
        for phase in [MicPhase::Idle, MicPhase::Listening, MicPhase::Transcribing] {
            assert_eq!(MicPhase::parse(phase.name()), phase);
        }
        assert_eq!(MicPhase::parse(""), MicPhase::Idle);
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
