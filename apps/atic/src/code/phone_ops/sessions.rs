//! Las marcas de las conversaciones, sus opciones, los chats nuevos y volver atrás, para el
//! celular. La pill (`phone/ops/sessions.rs`) revisa la entrada y los permisos; aquí se hace
//! en la ventana, con las mismas funciones que usan la barra y los menús del PC.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use atic_core::MutexExt;
use atic_sync::ProjectSession;
use gpui::{Context, Window};
use serde::Deserialize;
use serde_json::{json, Value};

use super::OpDone;
use crate::code::chat::{AcpConfig, Chat};
use crate::code::link::{self, NewChatSpec};
use crate::code::marks::{self, Listed, MarkChange};
use crate::code::rewind::{rewind_refusal, Rewind};
use crate::code::{accounts, acp, acp_sessions, config, handoff, permissions, sidebar, transfer, CodeView, SessionInfo};
use crate::i18n::{t, tf};
use crate::phone::ops::{parse, OpError, OpResult};

/// Lo que atiende este módulo. `sessions.marks` no está: la pill lo lee del archivo.
pub(super) const OPS: &[&str] = &["sessions.update", "sessions.list", "chat.options", "chat.new", "chat.rewind.list", "chat.rewind"];

/// Cuánto se espera a que un agente diga qué deja elegir (en pasos de `PROBE_STEP`): algo
/// menos de lo que la pill espera la respuesta.
const PROBE_STEPS: u32 = 60;
const PROBE_STEP: Duration = Duration::from_millis(200);

pub(super) fn run(view: &mut CodeView, op: &str, input: Value, done: OpDone, window: &mut Window, cx: &mut Context<CodeView>) {
    match op {
        "sessions.update" => with_input(input, done, |input, done| update(view, input, done, cx)),
        "sessions.list" => with_input(input, done, |input, done| list(view, input, done, cx)),
        "chat.options" => with_input(input, done, |input, done| options(view, input, done, cx)),
        "chat.new" => with_input(input, done, |input, done| new_chat(view, input, done, cx)),
        "chat.rewind.list" => with_input(input, done, |input, done| rewind_points(view, input, done, cx)),
        "chat.rewind" => with_input(input, done, |input, done| rewind(view, input, done, window, cx)),
        _ => done(Err(OpError::bad_request())),
    }
}

/// Lee la entrada y sigue con ella; si no se entiende, lo contesta.
fn with_input<T: serde::de::DeserializeOwned>(input: Value, done: OpDone, then: impl FnOnce(T, OpDone)) {
    match parse(input) {
        Ok(input) => then(input, done),
        Err(error) => done(Err(error)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Agent {
    agent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InProject {
    project_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    agent_id: String,
    #[serde(flatten)]
    change: MarkChange,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct OptionsFor {
    agent_id: Option<String>,
    project_id: Option<String>,
    agent: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct NewChat {
    project_id: String,
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    text: String,
    /// Rutas en este PC de los adjuntos ya llegados.
    files: Vec<PathBuf>,
    /// (tipo, base64) de las imágenes del portapapeles del PC.
    images: Vec<(String, String)>,
    client_id: String,
    device: String,
    allow_bypass: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RewindTo {
    agent_id: String,
    point_id: String,
    what: String,
}

fn gone() -> OpError {
    OpError::not_found(t("pill.phone.op.sessions.noConversation"))
}

/// La conversación abierta con la sesión `id` (la de Claude o la de un agente ACP).
fn chat_of<'a>(chats: &'a [Chat], id: &str) -> Option<&'a Chat> {
    chats.iter().filter(|c| c.key != crate::code::PROBE).find(|c| [c.session_id.as_deref(), c.acp_session.as_deref()].contains(&Some(id)))
}

/// El id que manda el celular (el de la tarjeta o el de una guardada) traducido al de la
/// barra: el de su conversación abierta, siguiendo un traspaso en el mismo chat, o el
/// mismo si no está abierta.
fn listed_id(chats: &[Chat], id: &str, continued: impl Fn(&str) -> Option<String>) -> String {
    if let Some(found) = chat_of(chats, id).and_then(Chat::listed_session) {
        return found.to_string();
    }
    let Some(next) = continued(id).filter(|next| next != id) else {
        return id.to_string();
    };
    chat_of(chats, &next).and_then(Chat::listed_session).map(str::to_string).unwrap_or(next)
}

fn resolve(view: &CodeView, id: &str) -> String {
    listed_id(&view.chats, id, transfer::continued_as)
}

/// De qué espacio y agente es una conversación que no está abierta.
fn saved_of(view: &CodeView, id: &str) -> Option<Listed> {
    let from_history = view.history.iter().find_map(|(workspace, list)| {
        list.iter().find(|i| i.session_id == id).map(|i| Listed { workspace: *workspace, agent: i.agent, title: i.title.clone() })
    });
    from_history.or_else(|| marks::listed(id)).or_else(|| {
        // Recién abierta la ventana puede no estar en ninguna lista: su archivo dice dónde.
        let entries = acp_sessions::entries();
        view.workspaces.list().iter().find_map(|w| {
            let dir = w.main()?;
            if marks::claude_session_file(dir, id).is_some() {
                return Some(Listed { workspace: w.id, agent: None, title: String::new() });
            }
            let entry = entries.iter().find(|e| e.session_id == id && crate::kit::workspaces::same(std::path::Path::new(&e.cwd), dir))?;
            Some(Listed { workspace: w.id, agent: acp::agent(&entry.cli).map(|a| a.cli), title: entry.title.clone() })
        })
    })
}

fn claude_config_dir(view: &CodeView, session: &str) -> Option<PathBuf> {
    view.configs.account_for_session(session).and_then(|id| view.account_dir_for(accounts::AccountProvider::Claude, id))
}

// --- sessions.update ------------------------------------------------------------------

/// Fijar, hecha, posponer y renombrar, con los mismos efectos que desde la barra.
fn update(view: &mut CodeView, input: Update, done: OpDone, cx: &mut Context<CodeView>) {
    let session = resolve(view, &input.agent_id);
    let change = input.change;
    if let Some(settled) = change.settled.filter(|settled| *settled != view.is_settled(&session)) {
        if settled {
            view.settle_session(&session, cx);
        } else {
            view.unsettle_session(&session, cx);
        }
    }
    if change.pinned.is_some_and(|pinned| pinned != view.is_bookmarked(&session)) {
        view.toggle_bookmark(&session, cx);
    }
    let now = marks::now_secs();
    match change.snooze_until(now) {
        Some(Some(until)) => view.snooze_session(&session, until - now, cx),
        Some(None) if view.marks.snoozed_until(&session).is_some() => view.unsnooze_session(&session, cx),
        _ => {}
    }
    cx.notify();
    match change.title {
        Some(title) => rename(view, session, title, done, cx),
        None => done(mark_reply(view, &session, None)),
    }
}

fn mark_reply(view: &CodeView, session: &str, title: Option<String>) -> OpResult {
    let mut mark = view.marks.phone_mark(session, marks::now_secs());
    mark.title = title.or_else(|| marks::custom_title(session)).filter(|t| !t.is_empty());
    serde_json::to_value(mark).map_err(|error| OpError::failed(error.to_string()))
}

/// Como `commit_rename` de la barra; además, vacío vuelve al nombre automático.
fn rename(view: &mut CodeView, session: String, title: String, done: OpDone, cx: &mut Context<CodeView>) {
    let open = chat_of(&view.chats, &session).map(|c| (c.workspace, c.acp, c.key.clone(), first_prompt_of(c)));
    let saved = saved_of(view, &session);
    let Some(workspace) = open.as_ref().map(|o| o.0).or_else(|| saved.as_ref().map(|s| s.workspace)) else {
        return done(Err(gone()));
    };
    let Some(dir) = view.workspace_dir(workspace) else {
        return done(Err(gone()));
    };
    let agent = open.as_ref().and_then(|o| o.1).or_else(|| view.session_agent(&session)).or_else(|| saved.and_then(|s| s.agent));
    let set_title = |view: &mut CodeView, session: &str, title: &str| {
        for chat in view.chats.iter_mut().filter(|c| c.listed_session() == Some(session) && !title.is_empty()) {
            chat.title = title.to_string();
        }
    };
    set_title(view, &session, &title);
    if let Some(cli) = agent {
        let shown = if title.is_empty() {
            // El automático de estos agentes es el primer mensaje.
            let auto = open.map(|o| o.3).unwrap_or_default();
            acp_sessions::unrename(&session, &auto);
            set_title(view, &session, &auto);
            auto
        } else {
            acp_sessions::rename(&session, cli, &dir, &title);
            title
        };
        view.load_history_for(workspace, cx);
        cx.notify();
        return done(mark_reply(view, &session, Some(shown)));
    }
    let config_dir = open.and_then(|o| view.config_dir_for_key(&o.2)).or_else(|| claude_config_dir(view, &session));
    let params = json!({ "sessionId": session, "title": title, "dir": dir, "configDir": config_dir });
    let failed = |error: String| OpError::failed(tf("pill.phone.op.sessions.renameFailed", &[("error", &error)]));
    if !title.is_empty() {
        view.request("renameSession", params, cx, move |view, reply, cx| {
            view.load_history_for(workspace, cx);
            done(match reply {
                Ok(_) => mark_reply(view, &session, Some(title)),
                Err(error) => Err(failed(error)),
            });
        });
        return;
    }
    if !marks::reset_claude_title(&dir, &session) {
        return done(Err(gone()));
    }
    view.request("sessionInfo", params, cx, move |view, reply, cx| {
        let auto = reply.ok().and_then(|info| automatic_title(&info));
        if let Some(auto) = &auto {
            for chat in view.chats.iter_mut().filter(|c| c.listed_session() == Some(session.as_str())) {
                chat.title = auto.clone();
            }
        }
        view.load_history_for(workspace, cx);
        cx.notify();
        done(mark_reply(view, &session, auto));
    });
}

/// La primera línea del primer mensaje de la persona.
fn first_prompt_of(chat: &Chat) -> String {
    let first = chat.user_turns().pop().map(|(_, text)| crate::code::typed_prompt(&text)).unwrap_or_default();
    first.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().chars().take(120).collect()
}

fn automatic_title(info: &Value) -> Option<String> {
    ["summary", "aiTitle", "firstPrompt"]
        .iter()
        .filter_map(|name| info.get(*name).and_then(Value::as_str))
        .find(|title| !title.trim().is_empty() && handoff::listable_title(title))
        .map(|title| title.lines().next().unwrap_or_default().to_string())
}

// --- sessions.list --------------------------------------------------------------------

/// Todas las del espacio (sin el tope de la barra); la pill busca y pagina.
fn list(view: &mut CodeView, input: InProject, done: OpDone, cx: &mut Context<CodeView>) {
    let Some((workspace, dir)) = input.project_id.parse::<u64>().ok().and_then(|id| Some((id, view.workspace_dir(id)?))) else {
        return done(Err(OpError::not_found(t("pill.phone.code.noProject"))));
    };
    let paths = |dirs: Vec<PathBuf>| dirs.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
    let params = json!({
        "dir": dir,
        "configDirs": paths(accounts::claude_config_dirs(&view.configs.accounts)),
        "codexHomes": paths(accounts::codex_home_dirs(&view.configs.accounts)),
    });
    view.request("listSessions", params, cx, move |view, reply, _| {
        let listed = match reply {
            Ok(listed) => listed,
            Err(error) => return done(Err(OpError::failed(error))),
        };
        let mut saved = session_infos(&listed);
        acp_sessions::merge(&mut saved, &dir, usize::MAX);
        let superseded = transfer::superseded_with(|next| {
            chat_of(&view.chats, next).is_some_and(|c| c.workspace == workspace) || saved.iter().any(|s| s.session_id == next)
        });
        let sessions = link::sessions_of_filtered(&view.chats, &saved, workspace, &superseded);
        marks::remember_listed(sessions.iter().map(|s| {
            let agent = s.agent.as_deref().and_then(acp::agent).map(|a| a.cli);
            (s.id.clone(), Listed { workspace, agent, title: s.title.clone() })
        }));
        let rows: Vec<ProjectSession> = sessions
            .into_iter()
            .map(|s| ProjectSession { id: s.id, title: s.title, updated_ms: s.updated_ms, branch: s.branch, open: s.open, busy: s.busy, unread: s.unread, agent: s.agent })
            .collect();
        done(serde_json::to_value(rows).map_err(|error| OpError::failed(error.to_string())));
    });
}

/// Lo que contesta `listSessions` del sidecar, con los mismos títulos que la barra
/// (`load_history_for`).
fn session_infos(listed: &Value) -> Vec<SessionInfo> {
    listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let text = |name: &str| s.get(name).and_then(Value::as_str).filter(|t| !t.trim().is_empty());
            Some(SessionInfo {
                session_id: text("sessionId")?.to_string(),
                title: text("customTitle")
                    .or_else(|| text("summary").filter(|t| handoff::listable_title(t)))
                    .or_else(|| text("firstPrompt").filter(|t| handoff::listable_title(t)))
                    .unwrap_or(t("pill.code.chat.fallbackTitle"))
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                modified: sidebar::modified_of(s),
                branch: text("gitBranch").map(str::to_string),
                agent: text("agent").and_then(acp::agent).map(|a| a.cli),
            })
        })
        .collect()
}

// --- chat.options ---------------------------------------------------------------------

/// Corre `then` cuando se sepa qué deja elegir el agente, preguntándole si hace falta.
fn with_draft(view: &mut CodeView, cli: &'static str, cx: &mut Context<CodeView>, then: impl FnOnce(&mut CodeView, &mut Context<CodeView>) + 'static) {
    if view.acp_drafts.contains_key(cli) {
        return then(view, cx);
    }
    view.probe_agent(cli, cx);
    cx.spawn(async move |this, cx| {
        for _ in 0..PROBE_STEPS {
            let asking = this.read_with(cx, |view, _| view.acp_probing.contains(cli) && !view.acp_drafts.contains_key(cli));
            if !matches!(asking, Ok(true)) {
                break;
            }
            cx.background_executor().timer(PROBE_STEP).await;
        }
        let _ = this.update(cx, then);
    })
    .detach();
}

fn options(view: &mut CodeView, input: OptionsFor, done: OpDone, cx: &mut Context<CodeView>) {
    if let Some(id) = input.agent_id.filter(|id| !id.is_empty()) {
        let session = resolve(view, &id);
        if let Some(chat) = chat_of(&view.chats, &session) {
            let (key, workspace) = (chat.key.clone(), chat.workspace);
            let Some(cli) = chat.acp else {
                return done(Ok(claude_options(view, Some(&key), workspace, None)));
            };
            let cfg = chat.acp_cfg.clone();
            if chat.live && !cfg.is_empty() {
                return done(Ok(acp_options(cli, &cfg, &cfg)));
            }
            // Todavía sin sesión abierta: las listas son las del agente. Lo vigente solo se
            // sabe si es una conversación nueva o si ya se le eligió algo.
            let new = chat.acp_session.is_none();
            return with_draft(view, cli, cx, move |view, _| {
                let (full, _) = link::full_acp_cfg(view.acp_drafts.get(cli), &cfg);
                done(Ok(acp_options(cli, &full, if new { &full } else { &cfg })));
            });
        }
        let Some(saved) = saved_of(view, &session) else {
            return done(Err(gone()));
        };
        if let Some(cli) = saved.agent {
            return with_draft(view, cli, cx, move |view, _| done(Ok(draft_options(view, cli, false))));
        }
        let Some(dir) = view.workspace_dir(saved.workspace) else {
            return done(Err(gone()));
        };
        // El modelo y el esfuerzo con los que quedó, que son los que se retoman.
        let params = json!({ "sessionId": session, "dir": dir, "configDir": claude_config_dir(view, &session) });
        view.request("sessionSettings", params, cx, move |view, reply, _| {
            done(Ok(claude_options(view, None, saved.workspace, reply.ok())));
        });
        return;
    }
    let Some(workspace) = input.project_id.and_then(|id| id.parse::<u64>().ok()).filter(|id| view.workspaces.get(*id).is_some()) else {
        return done(Err(OpError::not_found(t("pill.phone.code.noProject"))));
    };
    match input.agent.filter(|a| !a.is_empty() && a != "claude") {
        None => done(Ok(claude_options(view, None, workspace, None))),
        Some(cli) => match link::installed_agent(view, &cli) {
            Some(cli) => with_draft(view, cli, cx, move |view, _| done(Ok(draft_options(view, cli, true)))),
            None => done(Err(OpError::not_found(t("pill.phone.code.noAgent")))),
        },
    }
}

/// Las de Claude. `key`: la conversación abierta; `saved`: lo que dejó una guardada.
fn claude_options(view: &CodeView, key: Option<&str>, workspace: u64, saved: Option<Value>) -> Value {
    let list: Vec<(String, String)> = if view.models.is_empty() {
        config::MODELS.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect()
    } else {
        view.models.clone()
    };
    let settings = view.configs.get(workspace);
    let chat = key.and_then(|key| view.chats.iter().find(|c| c.key == key));
    let last = |name: &str| saved.as_ref().and_then(|s| s.get(name)).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
    let model = chat.map(|c| c.chosen_model(&settings)).or_else(|| last("model")).unwrap_or_else(|| settings.model.clone());
    let effort = chat.map(|c| c.chosen_effort(&settings)).or_else(|| last("effort")).unwrap_or_else(|| settings.effort.clone());
    let delegated = chat.and_then(|c| c.delegation.as_ref());
    let mode = if key.is_some_and(permissions::allows_all) {
        "bypassPermissions".to_string()
    } else {
        delegated.and_then(|d| d.permission_mode.clone()).unwrap_or_else(|| settings.permission_mode.clone())
    };
    // El modo de un subagente lo pone quien lo delegó.
    let modes: Vec<Value> = config::MODES
        .iter()
        .filter(|_| delegated.is_none())
        .map(|(id, _)| json!({ "id": id, "label": config::mode_name(id), "description": config::mode_hint(id) }))
        .collect();
    json!({
        "agent": "claude",
        "models": list.iter().map(|(id, _)| json!({ "id": id, "label": config::model_name(&list, id) })).collect::<Vec<_>>(),
        "efforts": config::EFFORTS.iter().map(|(id, _)| json!({ "id": id, "label": config::effort_name(id) })).collect::<Vec<_>>(),
        "modes": modes,
        "current": { "model": config::current_model(&list, &model).map(str::to_string).unwrap_or(model), "effort": effort, "mode": mode },
    })
}

fn draft_options(view: &CodeView, cli: &str, current: bool) -> Value {
    let cfg = view.acp_drafts.get(cli).cloned().unwrap_or_default();
    let unknown = AcpConfig::default();
    acp_options(cli, &cfg, if current { &cfg } else { &unknown })
}

/// Lo que el agente ACP deja elegir (`cfg`) y lo vigente en la conversación (`current`;
/// vacío lo que no se sabe).
fn acp_options(cli: &str, cfg: &AcpConfig, current: &AcpConfig) -> Value {
    let option = |category: &str| cfg.options.iter().find(|o| o.category == category);
    let models: Vec<Value> = option("model")
        .map(|o| o.choices.iter().map(|c| json!({ "id": c.value, "label": acp::model_entry(&c.value, &c.name).0 })).collect())
        .unwrap_or_default();
    let mut efforts: Vec<&str> = option("thought_level").map(|o| o.choices.iter().map(|c| c.value.as_str()).filter(|v| *v != "default").collect()).unwrap_or_default();
    efforts.sort_by_key(|id| acp::effort_rank(id));
    let modes: Vec<Value> = cfg
        .modes
        .iter()
        .map(|(id, name, description)| {
            let mut mode = json!({ "id": id, "label": if name.is_empty() { id } else { name } });
            if !description.is_empty() {
                mode["description"] = json!(description);
            }
            mode
        })
        .collect();
    let now = |value: Option<&str>| value.filter(|v| *v != "default").unwrap_or_default().to_string();
    json!({
        "agent": cli,
        "models": models,
        "efforts": efforts.iter().map(|id| json!({ "id": id, "label": acp::effort_name(id) })).collect::<Vec<_>>(),
        "modes": modes,
        "current": { "model": now(current.model_id()), "effort": now(current.effort_id()), "mode": now(current.mode.as_deref()) },
    })
}

// --- chat.new -------------------------------------------------------------------------

/// (celular, clientId) → la clave del chat que ya se creó: un reintento no crea otro,
/// aunque la primera respuesta no le haya llegado a la pill.
static CREATED: LazyLock<Mutex<HashMap<(String, String), String>>> = LazyLock::new(Default::default);
/// Los que se están creando (esperando a que el agente diga qué deja elegir).
static CREATING: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);

/// Uno en `CREATING`: sale al soltarlo, también si la ventana se cerró esperando.
struct Creating((String, String));

impl Creating {
    fn start(id: (String, String)) -> Option<Self> {
        CREATING.lock_or_recover().insert(id.clone()).then(|| Self(id))
    }
}

impl Drop for Creating {
    fn drop(&mut self) {
        CREATING.lock_or_recover().remove(&self.0);
    }
}

fn new_chat(view: &mut CodeView, input: NewChat, done: OpDone, cx: &mut Context<CodeView>) {
    let id = (input.device.clone(), input.client_id.clone());
    if let Some(key) = CREATED.lock_or_recover().get(&id) {
        return done(Ok(json!({ "chatKey": key })));
    }
    let Some(creating) = Creating::start(id) else {
        return done(Err(OpError::new("conflict", t("pill.phone.op.sessions.creating"))));
    };
    let chosen = [&input.model, &input.effort, &input.mode].iter().any(|v| v.as_deref().is_some_and(|v| !v.is_empty()));
    let cli = input.agent.as_deref().filter(|a| chosen && !a.is_empty() && *a != "claude").and_then(|a| link::installed_agent(view, a));
    // Para elegirle algo a otro agente hay que saber qué deja elegir.
    match cli {
        Some(cli) => with_draft(view, cli, cx, move |view, cx| create(view, input, creating, done, cx)),
        None => create(view, input, creating, done, cx),
    }
}

fn create(view: &mut CodeView, input: NewChat, creating: Creating, done: OpDone, cx: &mut Context<CodeView>) {
    use base64::Engine;
    let Ok(workspace) = input.project_id.parse::<u64>() else {
        return done(Err(OpError::not_found(t("pill.phone.code.noProject"))));
    };
    let images = input.images.into_iter().filter_map(|(mime, data)| base64::engine::general_purpose::STANDARD.decode(data).ok().map(|bytes| (mime, bytes))).collect();
    let spec = NewChatSpec {
        workspace,
        agent: input.agent,
        model: input.model,
        effort: input.effort,
        mode: input.mode,
        text: input.text,
        images,
        files: input.files,
        allow_bypass: input.allow_bypass,
    };
    match link::create_chat(view, spec, cx) {
        Ok(key) => {
            let mut created = CREATED.lock_or_recover();
            // Solo importa para reintentos recientes.
            if created.len() >= 500 {
                created.clear();
            }
            created.insert(creating.0.clone(), key.clone());
            done(Ok(json!({ "chatKey": key })));
        }
        Err(message) => done(Err(OpError::failed(message))),
    }
}

// --- chat.rewind ----------------------------------------------------------------------

/// Lo que se ve de cada mensaje en la lista; entero vuelve recién con `chat.rewind`.
const POINT_CHARS: usize = 500;

fn points_reply(turns: Vec<(String, String)>) -> Value {
    let points: Vec<Value> = turns.into_iter().map(|(id, text)| json!({ "id": id, "text": text.chars().take(POINT_CHARS).collect::<String>() })).collect();
    json!({ "points": points, "files": true })
}

/// Los mensajes a los que se puede volver, del más nuevo al más viejo. Una guardada se lee
/// sin abrirla en la barra.
fn rewind_points(view: &mut CodeView, input: Agent, done: OpDone, cx: &mut Context<CodeView>) {
    let session = resolve(view, &input.agent_id);
    if let Some(chat) = chat_of(&view.chats, &session) {
        return done(match rewind_refusal(chat.acp, chat.delegation.is_some()) {
            Some(reason) => Err(OpError::not_allowed(reason)),
            None => Ok(points_reply(chat.user_turns())),
        });
    }
    let Some(saved) = saved_of(view, &session) else {
        return done(Err(gone()));
    };
    if let Some(reason) = rewind_refusal(saved.agent, view.marks.subagent_parent(&session).is_some()) {
        return done(Err(OpError::not_allowed(reason)));
    }
    let Some(dir) = view.workspace_dir(saved.workspace) else {
        return done(Err(gone()));
    };
    let params = json!({ "sessionId": session, "dir": dir, "configDir": claude_config_dir(view, &session) });
    view.request("sessionMessages", params, cx, move |view, reply, _| {
        done(match reply {
            Ok(messages) => {
                let mut peek = Chat::new("rewind-peek".into(), saved.workspace, dir);
                peek.load_history(&view.models, messages.as_array().map(Vec::as_slice).unwrap_or_default(), None);
                Ok(points_reply(peek.user_turns()))
            }
            Err(error) => Err(OpError::failed(tf("pill.code.rewind.readFailed", &[("error", &error)]))),
        });
    });
}

fn rewind_what(what: &str) -> Option<Rewind> {
    match what {
        "conversation" => Some(Rewind::Conversation),
        "files" => Some(Rewind::Code),
        "both" => Some(Rewind::Both),
        _ => None,
    }
}

fn rewind(view: &mut CodeView, input: RewindTo, done: OpDone, _window: &mut Window, cx: &mut Context<CodeView>) {
    let Some(what) = rewind_what(&input.what) else {
        return done(Err(OpError::bad_request()));
    };
    let session = resolve(view, &input.agent_id);
    if let Some(chat) = chat_of(&view.chats, &session) {
        let key = chat.key.clone();
        return view.rewind_for_phone(key, input.point_id, what, done, cx);
    }
    let Some(saved) = saved_of(view, &session) else {
        return done(Err(gone()));
    };
    if let Some(reason) = rewind_refusal(saved.agent, view.marks.subagent_parent(&session).is_some()) {
        return done(Err(OpError::not_allowed(reason)));
    }
    // Se retoma en la barra, como al escribirle, y se vuelve atrás con su historial cargado.
    let title = if saved.title.is_empty() { t("pill.code.chat.fallbackTitle").to_string() } else { saved.title };
    let info = SessionInfo { session_id: session.clone(), title, modified: None, branch: None, agent: None };
    let slot = std::rc::Rc::new(std::cell::Cell::new(Some(done)));
    let after_slot = slot.clone();
    let after: Box<dyn FnOnce(&mut CodeView, &mut Context<CodeView>)> = Box::new(move |view, cx| {
        let Some(done) = after_slot.take() else {
            return;
        };
        let Some(key) = chat_of(&view.chats, &session).map(|c| c.key.clone()) else {
            return done(Err(gone()));
        };
        view.rewind_for_phone(key, input.point_id, what, done, cx);
    });
    if view.attach_session(saved.workspace, info, Some(after), cx).is_none() {
        if let Some(done) = slot.take() {
            done(Err(gone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(key: &str, session: Option<&str>, acp_session: Option<&str>) -> Chat {
        let mut chat = Chat::new(key.into(), 1, PathBuf::from("."));
        chat.session_id = session.map(str::to_string);
        chat.acp_session = acp_session.map(str::to_string);
        chat
    }

    #[test]
    fn el_id_del_celular_se_traduce_al_de_la_barra() {
        let chats = [chat("a", Some("claude-1"), Some("ses-1")), chat("b", None, Some("ses-2")), chat("c", Some("nueva"), None)];
        let continued = |id: &str| (id == "vieja").then(|| "nueva".to_string()).or_else(|| (id == "cerrada").then(|| "guardada".to_string()));
        // La tarjeta puede venir por cualquiera de sus sesiones; en la barra es una.
        assert_eq!(listed_id(&chats, "ses-1", continued), "claude-1");
        assert_eq!(listed_id(&chats, "ses-2", continued), "ses-2");
        // Traspasada en el mismo chat: sigue a la continuada, abierta o no.
        assert_eq!(listed_id(&chats, "vieja", continued), "nueva");
        assert_eq!(listed_id(&chats, "cerrada", continued), "guardada");
        // Una guardada cualquiera queda igual.
        assert_eq!(listed_id(&chats, "otra", continued), "otra");
    }

    #[test]
    fn una_guardada_sin_abrir_conserva_todas_las_opciones_y_lo_elegido() {
        let option = |id: &str, category: &str, current: &str| crate::code::chat::AcpOption {
            id: id.into(),
            name: id.into(),
            category: category.into(),
            current: current.into(),
            choices: ["a", "b"].iter().map(|v| crate::code::chat::AcpChoice { value: v.to_string(), name: v.to_string(), description: String::new() }).collect(),
        };
        let draft = AcpConfig { options: vec![option("model", "model", "a"), option("effort", "thought_level", "a")], ..Default::default() };
        let chosen = AcpConfig { options: vec![option("model", "model", "b")], ..Default::default() };
        let (full, kept) = link::full_acp_cfg(Some(&draft), &chosen);
        assert_eq!(full.options.len(), 2);
        assert_eq!(full.model_id(), Some("b"));
        assert_eq!(kept, vec![(Some("model".to_string()), "b".to_string())]);
        // Lo vigente es solo lo que se eligió: del resto no se sabe.
        let reply = acp_options("codex", &full, &chosen);
        assert_eq!(reply["current"], json!({ "model": "b", "effort": "", "mode": "" }));
        assert_eq!(reply["models"].as_array().unwrap().len(), 2);
        // Un modelo que no se ofrece, o un modo sin permiso, no pasan.
        let mut cfg = draft.clone();
        cfg.modes = vec![("full-access".into(), "Todo".into(), String::new())];
        assert!(link::apply_acp_choices("codex", &mut cfg, Some("z"), None, None, false).is_err());
        assert!(link::apply_acp_choices("codex", &mut cfg, None, None, Some("bypassPermissions"), false).is_err());
        assert_eq!(link::apply_acp_choices("codex", &mut cfg, None, Some("b"), Some("bypassPermissions"), true).unwrap().len(), 2);
        assert_eq!(cfg.mode.as_deref(), Some("full-access"));
    }

    #[test]
    fn el_volver_atras_del_celular_entiende_los_tres_alcances() {
        assert_eq!(rewind_what("conversation"), Some(Rewind::Conversation));
        assert_eq!(rewind_what("files"), Some(Rewind::Code));
        assert_eq!(rewind_what("both"), Some(Rewind::Both));
        assert_eq!(rewind_what("code"), None);
        assert!(rewind_refusal(None, false).is_none());
        assert!(rewind_refusal(Some("codex"), false).is_some());
        assert!(rewind_refusal(None, true).is_some());
    }
}
