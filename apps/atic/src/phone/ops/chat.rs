//! Escribirle a un agente con confirmación, la cola y la salida completa de una herramienta (`chat.prompt`, `chat.queue.*`, `tool.output`).
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.

use serde_json::Value;

use super::{OpError, OpResult, OpSpec};

/// Lo que atiende este módulo. Una operación entra aquí recién cuando funciona: con estar
/// en la lista ya se anuncia al celular.
pub const OPS: &[OpSpec] = &[];

pub async fn run(_device: &str, _op: &str, _input: Value) -> OpResult {
    Err(OpError::bad_request())
}
