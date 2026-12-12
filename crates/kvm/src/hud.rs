//! Las teclas que el otro equipo tiene apretadas en este, para mostrarlas en pantalla.
//!
//! Entre un Mac y un PC, Ctrl y ⌘ (o Windows) se cambian (`keys::swap_ctrl_meta`): la
//! ⌘ del teclado del Mac llega como Ctrl al PC y su ⌃ Control como Windows. Quien
//! escribe con el teclado del otro no sabe qué tecla de su teclado es cuál de este, así
//! que la app muestra las dos: la que se apretó allá (`sent`) y la que llega aquí
//! (`local`). [`crate::target::Target`] lo pone al día; la app lo lee con [`snapshot`].

use std::sync::Mutex;

use crate::proto::Os;

/// Una tecla apretada: el código HID que mandó el otro y el que se inyecta aquí.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    pub sent: u16,
    pub local: u16,
}

/// Las teclas apretadas ahora, en el orden en que se apretaron.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Cambia con cada tecla que baja o sube.
    pub seq: u64,
    pub keys: Vec<Held>,
    /// El sistema del equipo cuyo teclado se está usando.
    pub peer: Os,
}

static STATE: Mutex<Snapshot> = Mutex::new(Snapshot { seq: 0, keys: Vec::new(), peer: Os::Other });

fn lock() -> std::sync::MutexGuard<'static, Snapshot> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Lo que hay ahora.
pub fn snapshot() -> Snapshot {
    lock().clone()
}

pub(crate) fn key(sent: u16, local: u16, down: bool, peer: Os) {
    let mut state = lock();
    let before = state.keys.len();
    if down {
        if !state.keys.iter().any(|held| held.local == local) {
            state.keys.push(Held { sent, local });
        }
    } else {
        state.keys.retain(|held| held.local != local);
    }
    if state.keys.len() != before || state.peer != peer {
        state.peer = peer;
        state.seq += 1;
    }
}

/// Se soltó todo (el cursor se fue o se cortó la sesión).
pub(crate) fn clear() {
    let mut state = lock();
    if !state.keys.is_empty() {
        state.keys.clear();
        state.seq += 1;
    }
}
