//! Lo que las operaciones del celular (`phone/ops`) necesitan de la ventana de Atic Code:
//! sus conversaciones, sus marcas, crear un chat, volver atrás. En macOS corre en
//! `Atic Code.app` y la pill lo pide por archivos (`link.rs`, `Remote::Op`).
//!
//! Cada módulo contesta con `done`, al tiro o después (si lanza algo en segundo plano).
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.

use gpui::App;
use serde_json::Value;

use crate::phone::ops::{OpError, OpResult};

mod chat;
mod sessions;

/// Recibe el resultado de una operación, una sola vez y desde cualquier hilo.
pub type OpDone = Box<dyn FnOnce(OpResult) + Send + 'static>;

pub fn run(cx: &mut App, op: &str, input: String, done: OpDone) {
    let Some(handle) = super::link::handle(cx) else {
        return done(Err(OpError::closed()));
    };
    let Ok(input) = serde_json::from_str::<Value>(&input) else {
        return done(Err(OpError::bad_request()));
    };
    // Si la ventana se cerró justo ahora, `done` se pierde y quien pidió ve que no contestó.
    let _ = handle.update(cx, |view, window, cx| {
        if chat::OPS.contains(&op) {
            chat::run(view, op, input, done, window, cx)
        } else if sessions::OPS.contains(&op) {
            sessions::run(view, op, input, done, window, cx)
        } else {
            done(Err(OpError::bad_request()))
        }
    });
}
