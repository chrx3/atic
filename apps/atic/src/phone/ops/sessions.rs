//! Organizar conversaciones, crearlas con sus opciones y volver atrás (`sessions.*`, `chat.options`, `chat.new`, `chat.rewind*`).
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.
//!
//! Aquí, en la pill, se revisa la entrada y los permisos; lo que necesita la ventana de Atic
//! Code se hace en `code/phone_ops/sessions.rs`. Las marcas y la lista de conversaciones
//! también salen con ella cerrada, de sus archivos.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use atic_core::MutexExt;
use atic_sync::ProjectSession;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::super::{agent_root, bypass_allowed, full_image, Saved, CLIPBOARD_ON, SAVED};
use super::{ask_code, attachments, parse, Needs, OpError, OpResult, OpSpec};
use crate::code::link::is_bypass_mode;
use crate::code::marks::{self, MarkChange};
use crate::i18n::t;

/// Lo que atiende este módulo. Una operación entra aquí recién cuando funciona: con estar
/// en la lista ya se anuncia al celular.
pub const OPS: &[OpSpec] = &[
    ("sessions.marks", Needs::Nothing),
    ("sessions.update", Needs::Prompt),
    ("sessions.list", Needs::Nothing),
    ("chat.options", Needs::Nothing),
    ("chat.new", Needs::Prompt),
    ("chat.rewind.list", Needs::Nothing),
    ("chat.rewind", Needs::Prompt),
];

/// Cuántas conversaciones van por página si el celular no dice, y como mucho.
const PAGE: u32 = 40;
const PAGE_MAX: u32 = 200;
/// Los nombres se cortan aquí, como un título largo de la barra.
const TITLE_CHARS: usize = 200;

pub async fn run(device: &str, op: &str, input: Value) -> OpResult {
    match op {
        "sessions.marks" => blocking(marks_payload).await,
        "sessions.update" => update(device, parse(input)?).await,
        "sessions.list" => list(device, parse(input)?).await,
        "chat.options" => options(device, input).await,
        "chat.new" => new_chat(device, parse(input)?).await,
        "chat.rewind.list" => {
            agent_id(&parse::<Agent>(input.clone())?.agent_id)?;
            ask_code(device, op, input, true).await
        }
        "chat.rewind" => {
            let asked = parse::<RewindTo>(input.clone())?;
            agent_id(&asked.agent_id)?;
            agent_id(&asked.point_id)?;
            if !matches!(asked.what.as_str(), "conversation" | "files" | "both") {
                return Err(OpError::bad_request());
            }
            ask_code(device, op, input, true).await
        }
        _ => Err(OpError::bad_request()),
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, OpError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| OpError::failed(error.to_string()))
}

/// Los ids terminan en nombres de archivo: letras, números y `-_.:`.
fn agent_id(id: &str) -> Result<(), OpError> {
    let ok = !id.is_empty() && id.len() <= 200 && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c));
    ok.then_some(()).ok_or_else(OpError::bad_request)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Agent {
    agent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RewindTo {
    agent_id: String,
    point_id: String,
    what: String,
}

// --- Marcas ---------------------------------------------------------------------------

fn marks_payload() -> Value {
    json!({ "sessions": marks::phone_marks_now().0 })
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    agent_id: String,
    #[serde(flatten)]
    change: MarkChange,
}

fn checked_update(mut update: Update) -> Result<Update, OpError> {
    agent_id(&update.agent_id)?;
    if update.change.is_empty() {
        return Err(OpError::bad_request());
    }
    // Un nombre es una sola línea.
    update.change.title = update.change.title.map(|title| title.trim().lines().next().unwrap_or_default().chars().take(TITLE_CHARS).collect());
    Ok(update)
}

async fn update(device: &str, input: Update) -> OpResult {
    let input = checked_update(input)?;
    let body = serde_json::to_value(&input).map_err(|error| OpError::failed(error.to_string()))?;
    match ask_code(device, "sessions.update", body, false).await {
        // Cerrada: va directo a los archivos.
        Err(error) if error.code == "closed" => {
            let dir = agent_root(&input.agent_id);
            let mark = blocking(move || marks::update_without_window(&input.agent_id, &input.change, dir.as_deref())).await?;
            let mark = mark.map_err(|()| OpError::not_found(t("pill.phone.op.sessions.noConversation")))?;
            serde_json::to_value(mark).map_err(|error| OpError::failed(error.to_string()))
        }
        answered => answered,
    }
}

/// Lo último que se avisó, para mirar los archivos sin releerlos en cada barrido.
struct Seen {
    stamp: [Option<std::time::SystemTime>; 2],
    /// Cuándo vence el próximo pospuesto: ahí cambia lo que hay que mandar sin que cambie
    /// el archivo.
    wake: Option<u64>,
    sent: String,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// Avisa `sessions.marks` si las marcas cambiaron en el PC (en macOS las escribe otro
/// proceso). Va en el barrido del notch (`phone::set_agents`): normalmente son dos `stat`.
pub fn marks_tick() {
    let stamp = marks::phone_marks_stamp();
    let now = crate::agents::now_secs().max(0) as u64;
    let mut seen = SEEN.lock_or_recover();
    if seen.as_ref().is_some_and(|s| s.stamp == stamp && s.wake.is_none_or(|wake| now < wake)) {
        return;
    }
    let (marked, wake) = marks::phone_marks_now();
    let payload = json!({ "sessions": marked });
    let sent = payload.to_string();
    // La primera vez no se avisa: el celular las pide al conectarse.
    let changed = seen.as_ref().is_some_and(|s| s.sent != sent);
    *seen = Some(Seen { stamp, wake, sent });
    if changed {
        super::push("sessions.marks", &payload);
    }
}

// --- La lista -------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAsk {
    project_id: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

async fn list(device: &str, input: ListAsk) -> OpResult {
    let no_project = || OpError::not_found(t("pill.phone.code.noProject"));
    let workspace: u64 = input.project_id.parse().map_err(|_| no_project())?;
    let root: PathBuf = blocking(move || crate::kit::workspaces::Workspaces::load().get(workspace).and_then(|w| w.main().cloned()))
        .await?
        .ok_or_else(no_project)?;
    let rows: Vec<ProjectSession> = match ask_code(device, "sessions.list", json!({ "projectId": input.project_id }), false).await {
        Ok(rows) => serde_json::from_value(rows).map_err(|error| OpError::failed(error.to_string()))?,
        Err(error) if error.code == "closed" => {
            let root = root.clone();
            blocking(move || marks::saved_without_window(workspace, &root))
                .await?
                .into_iter()
                .map(|s| ProjectSession { id: s.id, title: s.title, updated_ms: s.updated_ms, branch: s.branch, open: s.open, busy: s.busy, unread: s.unread, agent: s.agent })
                .collect()
        }
        Err(error) => return Err(error),
    };
    let (sessions, next) = page(rows, input.query.as_deref(), input.before.as_deref(), input.limit).ok_or_else(OpError::bad_request)?;
    // Con esto se ven sus cambios y archivos y, si se le escribe, se retoma.
    SAVED.lock_or_recover().extend(
        sessions.iter().filter(|s| !s.open).map(|s| (s.id.clone(), Saved { workspace, root: root.clone(), title: s.title.clone() })),
    );
    Ok(json!({ "sessions": sessions, "next": next }))
}

/// El lugar de una conversación en la lista: las abiertas sin fecha van arriba (se están
/// usando) y, a la misma hora, por id, para que el corte entre páginas no se mueva.
fn place(session: &ProjectSession) -> (i64, &str) {
    let at = match session.updated_ms {
        None if session.open => i64::MAX,
        at => at.unwrap_or(0),
    };
    (at, session.id.as_str())
}

/// Busca en el título y la rama (sin mayúsculas ni acentos), ordena de lo más nuevo a lo
/// más viejo y corta la página que sigue a `before`. `None`: el cursor no se entiende.
fn page(mut rows: Vec<ProjectSession>, query: Option<&str>, before: Option<&str>, limit: Option<u32>) -> Option<(Vec<ProjectSession>, Option<String>)> {
    let query = query.map(|q| crate::emoji::fold(q.trim())).unwrap_or_default();
    if !query.is_empty() {
        rows.retain(|s| crate::emoji::fold(&s.title).contains(&query) || s.branch.as_deref().is_some_and(|b| crate::emoji::fold(b).contains(&query)));
    }
    rows.sort_by(|a, b| place(b).cmp(&place(a)));
    rows.dedup_by(|a, b| a.id == b.id);
    if let Some(before) = before.filter(|b| !b.is_empty()) {
        let (at, id) = before.split_once('/')?;
        let cursor = (at.parse::<i64>().ok()?, id);
        rows.retain(|s| place(s) < cursor);
    }
    let limit = limit.unwrap_or(PAGE).clamp(1, PAGE_MAX) as usize;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = rows.last().filter(|_| more).map(|s| format!("{}/{}", place(s).0, s.id));
    Some((rows, next))
}

// --- Opciones y chat nuevo ------------------------------------------------------------

/// `chat.options`: lo arma la ventana; aquí se saca lo que este PC no permite.
async fn options(device: &str, input: Value) -> OpResult {
    let has = |name: &str| input.get(name).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
    if !has("agentId") && !has("projectId") {
        return Err(OpError::bad_request());
    }
    let mut found = ask_code(device, "chat.options", input, true).await?;
    if !blocking(bypass_allowed).await? {
        strip_bypass(&mut found);
    }
    Ok(found)
}

/// Quita los modos que no preguntan nada, se llamen como se llamen en cada agente.
fn strip_bypass(options: &mut Value) {
    let agent = options.get("agent").and_then(Value::as_str).map(str::to_string);
    if let Some(modes) = options.get_mut("modes").and_then(Value::as_array_mut) {
        modes.retain(|mode| !mode.get("id").and_then(Value::as_str).is_some_and(|id| is_bypass_mode(agent.as_deref(), id)));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewChatAsk {
    project_id: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default)]
    clip_ids: Vec<String>,
    client_id: String,
}

fn check_new_chat(input: &NewChatAsk) -> Result<(), OpError> {
    if input.client_id.is_empty() || input.client_id.len() > 200 || input.project_id.parse::<u64>().is_err() {
        return Err(OpError::bad_request());
    }
    if input.text.trim().is_empty() && input.attachments.is_empty() && input.clip_ids.is_empty() {
        return Err(OpError::new("bad_request", t("pill.phone.code.empty")));
    }
    Ok(())
}

/// Lo creado por (celular, clientId). El cerrojo de cada uno hace esperar a un reintento
/// que llega mientras el primero todavía se está creando.
type Attempt = Arc<tokio::sync::Mutex<Option<Value>>>;
static ATTEMPTS: LazyLock<Mutex<HashMap<(String, String), Attempt>>> = LazyLock::new(Default::default);

fn attempt(device: &str, client_id: &str) -> Attempt {
    let mut attempts = ATTEMPTS.lock_or_recover();
    // Solo importa para reintentos recientes.
    if attempts.len() >= 500 {
        attempts.clear();
    }
    attempts.entry((device.to_string(), client_id.to_string())).or_default().clone()
}

async fn new_chat(device: &str, input: NewChatAsk) -> OpResult {
    check_new_chat(&input)?;
    let attempt = attempt(device, &input.client_id);
    let mut made = attempt.lock().await;
    if let Some(made) = made.as_ref() {
        return Ok(made.clone());
    }
    let allow_bypass = blocking(bypass_allowed).await?;
    if !allow_bypass && input.mode.as_deref().is_some_and(|mode| is_bypass_mode(input.agent.as_deref(), mode)) {
        return Err(OpError::not_allowed(t("pill.phone.code.bypassOff")));
    }
    let files = attachments::take(device, &input.attachments).await?;
    let images = clip_images(input.clip_ids).await?;
    let body = json!({
        "projectId": input.project_id,
        "agent": input.agent,
        "model": input.model,
        "effort": input.effort,
        "mode": input.mode,
        "text": input.text,
        "files": files,
        "images": images,
        "clientId": input.client_id,
        "device": device,
        "allowBypass": allow_bypass,
    });
    let answered = ask_code(device, "chat.new", body, true).await?;
    *made = Some(answered.clone());
    Ok(answered)
}

/// Las imágenes del historial del PC que van con el mensaje, en base64. Si falta una (o no
/// se comparte el portapapeles), no se manda nada a medias.
async fn clip_images(ids: Vec<String>) -> Result<Vec<(String, String)>, OpError> {
    use base64::Engine;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let gone = || OpError::not_found(t("pill.phone.op.sessions.clipGone"));
    if !CLIPBOARD_ON.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(gone());
    }
    blocking(move || {
        ids.iter()
            .map(|id| full_image(id).map(|(mime, data)| (mime, base64::engine::general_purpose::STANDARD.encode(data))))
            .collect::<Option<Vec<_>>>()
    })
    .await?
    .ok_or_else(gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, at: Option<i64>, title: &str, open: bool) -> ProjectSession {
        ProjectSession { id: id.into(), title: title.into(), updated_ms: at, branch: None, open, busy: false, unread: false, agent: None }
    }

    #[test]
    fn las_paginas_no_repiten_ni_saltan_conversaciones() {
        let rows = vec![
            row("a", Some(10), "uno", false),
            row("b", Some(30), "dos", false),
            row("c", Some(30), "tres", false),
            row("nueva", None, "recién", true),
            row("d", None, "sin fecha", false),
        ];
        let mut seen = Vec::new();
        let mut before: Option<String> = None;
        loop {
            let (part, next) = page(rows.clone(), None, before.as_deref(), Some(2)).unwrap();
            seen.extend(part.into_iter().map(|s| s.id));
            match next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, ["nueva", "c", "b", "a", "d"]);
        assert!(page(rows, None, Some("cualquiera"), None).is_none());
    }

    #[test]
    fn la_busqueda_no_mira_mayusculas_ni_acentos() {
        let mut branch = row("b", Some(1), "otra", false);
        branch.branch = Some("arreglo/revision".into());
        let rows = vec![row("a", Some(2), "Revisión del parser", false), branch, row("c", Some(3), "nada", false)];
        let (found, next) = page(rows, Some(" REVISION "), None, None).unwrap();
        assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(next, None);
    }

    #[test]
    fn las_entradas_se_revisan_antes_de_pedirle_nada_a_la_ventana() {
        assert!(agent_id("0199aaaa-bbbb").is_ok() && agent_id("ses_1:2").is_ok());
        for bad in ["", "../x", "a/b", ".oculto", "con espacio"] {
            assert!(agent_id(bad).is_err(), "{bad}");
        }
        let update = |value| parse::<Update>(value).and_then(checked_update);
        assert!(update(json!({ "agentId": "s" })).is_err());
        let renamed = update(json!({ "agentId": "s", "title": "  Uno\ndos " })).unwrap();
        assert_eq!(renamed.change.title.as_deref(), Some("Uno"));
        // Vacío es «el automático», no «sin cambios».
        assert_eq!(update(json!({ "agentId": "s", "title": "" })).unwrap().change.title.as_deref(), Some(""));
        let ask = |value| parse::<NewChatAsk>(value).and_then(|input| check_new_chat(&input));
        assert!(ask(json!({ "projectId": "1", "clientId": "c", "text": "hola" })).is_ok());
        assert!(ask(json!({ "projectId": "1", "clientId": "c", "attachments": ["f"] })).is_ok());
        assert!(ask(json!({ "projectId": "1", "clientId": "c", "text": "  " })).is_err());
        assert!(ask(json!({ "projectId": "uno", "clientId": "c", "text": "hola" })).is_err());
        assert!(ask(json!({ "projectId": "1", "clientId": "", "text": "hola" })).is_err());
    }

    #[test]
    fn sin_permiso_no_se_ofrece_ningun_modo_que_no_pregunte() {
        let mut options = json!({ "agent": "codex", "modes": [{ "id": "read-only" }, { "id": "workspace-write" }, { "id": "full-access" }] });
        strip_bypass(&mut options);
        assert_eq!(options["modes"].as_array().unwrap().len(), 2);
        let mut claude = json!({ "agent": "claude", "modes": [{ "id": "default" }, { "id": "bypassPermissions" }] });
        strip_bypass(&mut claude);
        assert_eq!(claude["modes"], json!([{ "id": "default" }]));
        // En Antigravity el que no pregunta se llama `auto`; en otros, `auto` sí pregunta.
        assert!(is_bypass_mode(Some("agy"), "auto") && !is_bypass_mode(Some("opencode"), "auto"));
    }
}
