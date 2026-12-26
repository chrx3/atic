//! Las marcas de las conversaciones, sus opciones, los chats nuevos y volver atrás, para el celular.

use gpui::{Context, Window};
use serde_json::Value;

use super::OpDone;
use crate::code::CodeView;
use crate::phone::ops::OpError;

/// Lo que atiende este módulo.
pub(super) const OPS: &[&str] = &[];

pub(super) fn run(_view: &mut CodeView, _op: &str, _input: Value, done: OpDone, _window: &mut Window, _cx: &mut Context<CodeView>) {
    done(Err(OpError::bad_request()));
}
