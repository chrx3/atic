//! La terminal del celular (`terminal.*`): consolas propias en el proceso de la pill, sin ventana
//! de Atic Code. Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.
//!
//! Con una consola se puede leer y borrar cualquier cosa de este PC: por eso piden
//! `devices.terminal`, apagado de fábrica y aparte de escribirle a los agentes. Cada celular ve
//! solo las suyas. De lo que se teclea y de lo que sale, nada va al log.

mod input;
mod process;
mod registry;
mod screen;

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use serde::Deserialize;
use serde_json::{json, Value};

use self::input::{Input, Key};
use self::registry::{Open, Registry};
use super::{Needs, OpError, OpResult, OpSpec};
use crate::i18n::{t, tf};
use crate::kit::console::{GridSize, Launch};

/// Lo que atiende este módulo. Una operación entra aquí recién cuando funciona: con estar
/// en la lista ya se anuncia al celular.
pub const OPS: &[OpSpec] = &[
    ("terminal.list", Needs::Terminal),
    ("terminal.open", Needs::Terminal),
    ("terminal.watch", Needs::Terminal),
    ("terminal.ack", Needs::Terminal),
    ("terminal.input", Needs::Terminal),
    ("terminal.resize", Needs::Terminal),
    ("terminal.scroll", Needs::Terminal),
    ("terminal.close", Needs::Terminal),
];

/// El aviso con la pantalla (`PhoneEvent::CodePush`).
const TOPIC: &str = "terminal";

static TERMINALS: LazyLock<Arc<Registry>> = LazyLock::new(|| {
    Arc::new(Registry::new(Arc::new(|device: &str, body: &str| {
        crate::phone::desktop_handle().is_some_and(|desktop| desktop.push_code_to(device, TOPIC, body))
    })))
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenAsk {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    cols: u32,
    rows: u32,
    client_id: String,
}

#[derive(Deserialize)]
struct WatchAsk {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    cols: Option<u32>,
    #[serde(default)]
    rows: Option<u32>,
}

#[derive(Deserialize)]
struct Target {
    id: String,
}

#[derive(Deserialize)]
struct AckAsk {
    id: String,
    rev: u64,
}

#[derive(Deserialize)]
struct SizeAsk {
    id: String,
    cols: u32,
    rows: u32,
}

#[derive(Deserialize)]
struct ScrollAsk {
    id: String,
    /// Número o texto: el contrato no dice cuál y los dos valen.
    epoch: Value,
    before: usize,
    limit: usize,
}

#[derive(Deserialize)]
struct KeyAsk {
    name: String,
    #[serde(default)]
    ctrl: bool,
    #[serde(default)]
    alt: bool,
    #[serde(default)]
    shift: bool,
}

#[derive(Deserialize)]
struct InputAsk {
    id: String,
    seq: u64,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    paste: Option<String>,
    #[serde(default)]
    key: Option<KeyAsk>,
}

/// Como `ops::parse`, pero sin anotar por qué no se entendió: el motivo puede citar lo tecleado.
fn quiet<T: serde::de::DeserializeOwned>(input: Value) -> Result<T, OpError> {
    serde_json::from_value(input).map_err(|_| OpError::bad_request())
}

/// El contrato: de 20×5 a 400×200; fuera de eso se ajusta.
fn grid(cols: u32, rows: u32) -> GridSize {
    GridSize { cols: cols.clamp(20, 400) as usize, rows: rows.clamp(5, 200) as usize }
}

fn checked_input(ask: InputAsk) -> Result<(String, u64, Input), OpError> {
    let input = match (ask.text, ask.paste, ask.key) {
        (Some(text), None, None) => Input::Text(text),
        (None, Some(text), None) => Input::Paste(text),
        (None, None, Some(k)) => {
            let key = Key { name: k.name, ctrl: k.ctrl, alt: k.alt, shift: k.shift };
            if input::key_input(&key, false).is_none() {
                return Err(OpError::bad_request());
            }
            Input::Key(key)
        }
        _ => return Err(OpError::bad_request()),
    };
    if ask.seq == 0 {
        return Err(OpError::bad_request());
    }
    Ok((ask.id, ask.seq, input))
}

/// La carpeta sale de lo que este PC ya sabe de ese agente o proyecto, nunca de una ruta que
/// mande el celular.
fn folder_of(agent_id: Option<&str>, project_id: Option<&str>) -> Result<PathBuf, OpError> {
    let folder = match (agent_id, project_id) {
        (Some(agent), None) => super::super::agent_root(agent),
        (None, Some(project)) => project
            .parse::<u64>()
            .ok()
            .and_then(|id| crate::kit::workspaces::Workspaces::load().get(id).and_then(|w| w.main().cloned())),
        _ => return Err(OpError::bad_request()),
    };
    folder.filter(|dir| dir.is_dir()).ok_or_else(|| OpError::not_found(t("pill.phone.code.noFolder")))
}

pub async fn run(device: &str, op: &str, input: Value) -> OpResult {
    // Antes de mirar el permiso: si se apaga entremedio, lo que se abra no queda vivo.
    let generation = TERMINALS.generation();
    if !super::super::load_devices().terminal {
        return Err(OpError::not_allowed(t("pill.phone.op.terminal.off")));
    }
    match op {
        "terminal.list" => Ok(TERMINALS.list(device)),
        "terminal.open" => open(device, quiet(input)?, generation).await,
        "terminal.watch" => {
            let ask: WatchAsk = quiet(input)?;
            let size = ask.cols.zip(ask.rows).map(|(cols, rows)| grid(cols, rows));
            TERMINALS.watch(device, ask.id.as_deref(), size)
        }
        "terminal.ack" => {
            let ask: AckAsk = quiet(input)?;
            TERMINALS.ack(device, &ask.id, ask.rev).map(|()| json!({}))
        }
        "terminal.input" => {
            let (id, seq, input) = checked_input(quiet(input)?)?;
            TERMINALS.input(device, &id, seq, input).map(|()| json!({}))
        }
        "terminal.resize" => {
            let ask: SizeAsk = quiet(input)?;
            TERMINALS.resize(device, &ask.id, grid(ask.cols, ask.rows)).map(|()| json!({}))
        }
        "terminal.scroll" => {
            let ask: ScrollAsk = quiet(input)?;
            let epoch = ask.epoch.as_u64().or_else(|| ask.epoch.as_str()?.parse().ok()).ok_or_else(OpError::bad_request)?;
            TERMINALS.scroll(device, &ask.id, epoch, ask.before, ask.limit)
        }
        "terminal.close" => {
            let ask: Target = quiet(input)?;
            TERMINALS.close(device, &ask.id).map(|_| json!({}))
        }
        _ => Err(OpError::bad_request()),
    }
}

async fn open(device: &str, ask: OpenAsk, generation: u64) -> OpResult {
    if ask.client_id.is_empty() || ask.client_id.len() > 200 {
        return Err(OpError::bad_request());
    }
    let (agent, project) = (ask.agent_id.clone(), ask.project_id.clone());
    let folder = tokio::task::spawn_blocking(move || folder_of(agent.as_deref(), project.as_deref()))
        .await
        .map_err(|error| OpError::failed(error.to_string()))??;
    // El mismo shell que la terminal de Atic Code, con su PATH y su entorno.
    let (program, args) = crate::kit::shell();
    let launch = Launch { program, args, cwd: Some(folder.clone()), env: Vec::new() };
    let shown = folder.display().to_string();
    let open = Open {
        device: device.to_string(),
        client_id: ask.client_id,
        folder,
        agent_id: ask.agent_id,
        project_id: ask.project_id,
        launch,
        size: grid(ask.cols, ask.rows),
        generation,
    };
    let (id, new) = TERMINALS.open(open).await?;
    if new {
        announce(device, &shown);
    }
    Ok(json!({ "id": id }))
}

/// Que en el PC se sepa: un celular abrió una consola.
fn announce(device: &str, folder: &str) {
    let name = crate::phone::device_name(device).unwrap_or_else(|| t("pill.phone.terminalSomePhone").to_string());
    let body = tf("pill.phone.terminalOpenedBody", &[("name", &name), ("folder", &folder)]);
    tracing::info!(equipo = %device, "celular: abrió una consola");
    #[cfg(any(windows, target_os = "macos"))]
    crate::platform::tray_icon::notify(t("pill.phone.terminalOpened"), &body, false, None);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = body;
}

/// Ya se contestó `op`: los avisos de la consola que se empezó a mirar pueden salir.
pub(super) fn replied(device: &str, op: &str) {
    if op == "terminal.watch" {
        TERMINALS.arm(device);
    }
}

/// Se cortó la conexión con ese celular. Sus consolas siguen.
pub fn disconnected(device: &str) {
    TERMINALS.disconnected(device);
}

/// Se desvinculó: sus consolas se cierran.
pub fn close_device(device: &str) {
    TERMINALS.close_device(device);
}

/// Cierra todas sin esperar (desde Ajustes).
pub fn close_all() {
    TERMINALS.close_all();
}

/// Cierra todas y espera a que terminen (al salir de la pill).
pub fn close_all_now() {
    let _ = TERMINALS.close_all().join();
}

/// Cuántas hay abiertas.
pub fn count() -> usize {
    TERMINALS.count()
}

#[cfg(all(test, unix))]
mod tests;
