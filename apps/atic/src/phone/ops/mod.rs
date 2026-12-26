//! Las operaciones con nombre que el celular le pide a Atic Code (`feature::CODE_OPS`): git,
//! organizar conversaciones, uso, la cola… El contrato, con lo que lleva y devuelve cada
//! una, está en `docs/CONTRATO_AGENTES_CELULAR.md`.
//!
//! Cada módulo dice en `OPS` qué atiende y con qué permiso; con eso el PC anuncia
//! `op:<nombre>` y el celular solo ofrece lo que hay. Lo que necesita la ventana de Atic
//! Code (que en macOS es otro proceso) se le pide con [`ask_code`], que lo atiende
//! `code/phone_ops/`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use atic_core::MutexExt;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

use super::{CodeRequest, Devices, RUNNING};

pub mod attachments;
mod chat;
mod git;
mod sessions;
pub mod terminal;
mod usage;

/// El barrido del notch avisa las marcas que cambiaron (`sessions.marks`).
pub use sessions::marks_tick;

/// Qué hay que tener prendido en Ajustes → Celular para que una operación exista.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// Mirar lo que el celular ya puede ver (proyectos, cambios, uso).
    Nothing,
    /// Cambia algo o le escribe a un agente: `devices.prompt`.
    Prompt,
    /// Ejecuta lo que sea en este PC: `devices.terminal`, que no depende de `prompt`.
    Terminal,
}

/// Una operación y su permiso.
pub type OpSpec = (&'static str, Needs);

/// Por qué no se hizo. `code` es estable (el celular decide con él) y `message` se muestra.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpError {
    pub code: String,
    pub message: String,
}

pub type OpResult = Result<Value, OpError>;

impl OpError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
    /// El pedido no se entiende o le falta algo.
    pub fn bad_request() -> Self {
        Self::new("bad_request", crate::i18n::t("pill.phone.op.badRequest"))
    }
    /// Lo que se pidió ya no está (la conversación, el archivo, el mensaje en cola).
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }
    /// Apagado en este PC.
    pub fn not_allowed(message: impl Into<String>) -> Self {
        Self::new("not_allowed", message)
    }
    /// Se intentó y falló (git, el agente, el disco).
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }
    /// Atic Code no está abierto.
    pub fn closed() -> Self {
        Self::new("closed", crate::i18n::t("pill.phone.code.closed"))
    }
    pub fn timeout() -> Self {
        Self::new("timeout", crate::i18n::t("pill.phone.code.timeout"))
    }
}

/// Lee la entrada de una operación en su tipo.
pub fn parse<T: DeserializeOwned>(input: Value) -> Result<T, OpError> {
    serde_json::from_value(input).map_err(|error| {
        tracing::info!(%error, "celular: operación con una entrada que no se entiende");
        OpError::bad_request()
    })
}

fn all() -> impl Iterator<Item = &'static OpSpec> {
    [chat::OPS, git::OPS, sessions::OPS, terminal::OPS, usage::OPS].into_iter().flatten()
}

/// Las `op:<nombre>` que este PC anuncia, según lo prendido.
pub(super) fn features(devices: &Devices) -> Vec<String> {
    all()
        .filter(|(_, needs)| match needs {
            Needs::Nothing => true,
            Needs::Prompt => devices.prompt,
            Needs::Terminal => devices.terminal,
        })
        .map(|(op, _)| atic_sync::op_feature(op))
        .collect()
}

/// Atiende una operación y contesta. El crate ya revisó que este PC la anuncia.
pub(super) async fn serve(device: String, req_id: String, op: String, input: String) {
    let input = if input.trim().is_empty() { Ok(Value::Object(Default::default())) } else { serde_json::from_str::<Value>(&input) };
    let result = match input {
        Ok(input) => run(&device, &op, input).await,
        Err(_) => Err(OpError::bad_request()),
    };
    if let Err(error) = &result {
        // Lo que dijo un hook o git puede citar líneas de los archivos: eso no va al log.
        let message = if error.code == "failed" { "" } else { error.message.as_str() };
        tracing::info!(equipo = %device, %op, code = %error.code, message, "celular: operación sin hacer");
    }
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.reply_op(&device, req_id, result.map(|value| value.to_string()).map_err(|error| (error.code, error.message)));
    }
    // Después de soltar `RUNNING`: los avisos lo vuelven a tomar.
    terminal::replied(&device, &op);
}

async fn run(device: &str, op: &str, input: Value) -> OpResult {
    let has = |ops: &[OpSpec]| ops.iter().any(|(name, _)| *name == op);
    if has(chat::OPS) {
        chat::run(device, op, input).await
    } else if has(git::OPS) {
        git::run(device, op, input).await
    } else if has(sessions::OPS) {
        sessions::run(device, op, input).await
    } else if has(terminal::OPS) {
        terminal::run(device, op, input).await
    } else if has(usage::OPS) {
        usage::run(device, op, input).await
    } else {
        Err(OpError::bad_request())
    }
}

/// Avisa a los celulares que algo cambió (`PhoneEvent::CodePush`).
pub fn push(topic: &str, payload: &Value) {
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.push_code(topic, &payload.to_string());
    }
}

/// Lo que se le pidió a la ventana y todavía no contesta, por su número.
static ASKED: LazyLock<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<OpResult>>>> = LazyLock::new(Default::default);
static TICKETS: AtomicU64 = AtomicU64::new(1);
/// Un poco más que la espera de `link.rs` por la otra app, que contesta con su motivo.
const ASK_WAIT: Duration = Duration::from_secs(25);

/// Le pide a la ventana de Atic Code (`code/phone_ops/`) la operación `op`. `open`: si está
/// cerrada, se abre detrás (para un chat nuevo o retomar uno); si no, contesta `closed`.
pub(super) async fn ask_code(device: &str, op: &str, input: Value, open: bool) -> OpResult {
    let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = tokio::sync::oneshot::channel();
    ASKED.lock_or_recover().insert(ticket, tx);
    super::code_command(device.to_string(), CodeRequest::Op { ticket, op: op.to_string(), input: input.to_string(), open });
    let answered = tokio::time::timeout(ASK_WAIT, rx).await;
    ASKED.lock_or_recover().remove(&ticket);
    match answered {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(OpError::failed(crate::i18n::t("pill.phone.code.timeout"))),
        Err(_) => Err(OpError::timeout()),
    }
}

/// La ventana contestó lo que se le pidió con `ticket`.
pub fn answered(ticket: u64, result: OpResult) {
    if let Some(tx) = ASKED.lock_or_recover().remove(&ticket) {
        let _ = tx.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_operacion_se_anuncia_una_vez_y_con_su_permiso() {
        let names: Vec<&str> = all().map(|(op, _)| *op).collect();
        let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
        assert_eq!(names.len(), unique.len(), "una operación está en dos módulos: {names:?}");
        assert!(names.iter().all(|op| atic_sync::op_name_ok(op)));
        let mut devices = Devices::default();
        // La terminal viene apagada de fábrica.
        assert!(!devices.terminal);
        let announced = |devices: &Devices, needs: Needs| {
            let features = features(devices);
            all().filter(|(_, n)| *n == needs).filter(|(op, _)| features.contains(&atic_sync::op_feature(op))).count()
        };
        let total = |needs: Needs| all().filter(|(_, n)| *n == needs).count();
        for (prompt, terminal) in [(false, false), (true, false), (false, true), (true, true)] {
            (devices.prompt, devices.terminal) = (prompt, terminal);
            assert_eq!(announced(&devices, Needs::Nothing), total(Needs::Nothing));
            assert_eq!(announced(&devices, Needs::Prompt), if prompt { total(Needs::Prompt) } else { 0 });
            assert_eq!(announced(&devices, Needs::Terminal), if terminal { total(Needs::Terminal) } else { 0 });
        }
        assert_eq!(features(&devices).len(), names.len());
        assert_eq!(total(Needs::Terminal), terminal::OPS.len());
    }
}
