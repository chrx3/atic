//! Las conversaciones de Atic Code vistas desde la bandeja del notch (`agents.rs`).
//!
//! El notch lee las sesiones de los JSONL de Claude (y los rollouts de Codex),
//! y las de Atic Code también salen ahí: el `claude` que lanza el sidecar escribe
//! en el mismo `~/.claude/projects`. Una sesión cuyo id es el de una conversación
//! de Atic Code no tiene terminal que traer al frente: «Ver» abre esa
//! conversación, «Aceptar» la da por leída y el mensaje rápido se le manda ahí.
//!
//! La ventana se registra al abrirse (`register`); cerrada, no hay conversaciones
//! que alcanzar y el notch hace lo de siempre.
//!
//! En macOS Atic Code es su propia app (`Atic Code.app`), otro proceso: ahí publica sus
//! conversaciones en `code-links.json` y la pill las lee de ese archivo; lo que la pill
//! o el celular le piden (un mensaje, contestar un permiso, detener…) le llega por
//! `code-requests/`, un archivo por pedido, que Atic Code revisa cada medio segundo. Lo
//! que el celular espera saber (la clave del chat nuevo, por qué no se pudo) vuelve por
//! `code-replies/`, un archivo por respuesta.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{App, Context, Global, Window, WindowHandle};

use crate::kit::workspaces::same;
use crate::phone::ops::{OpError, OpResult};

use super::phone_ops::OpDone;

use super::chat::Chat;
use super::CodeView;

/// La ventana de Atic Code mientras está abierta.
struct OpenCode(WindowHandle<CodeView>);

impl Global for OpenCode {}

pub(super) fn register(handle: WindowHandle<CodeView>, cx: &mut App) {
    cx.set_global(OpenCode(handle));
}

pub(super) fn handle(cx: &App) -> Option<WindowHandle<CodeView>> {
    cx.try_global::<OpenCode>().map(|open| open.0)
}

/// Una sesión de agente que vive en una conversación de Atic Code.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChatLink {
    /// El id de la sesión: el nombre del JSONL de Claude o la sesión del agente ACP.
    pub session: String,
    /// La conversación en Atic Code (su clave en el sidecar).
    pub key: String,
    /// Se está mirando: la ventana al frente con esa conversación activa.
    pub in_view: bool,
    /// Lo que el celular muestra de ella (`phone::set_agents`).
    pub title: String,
    pub cwd: PathBuf,
    /// Terminó un turno mientras no se miraba.
    pub unread: bool,
    pub busy: bool,
    /// Terminó su turno pero espera a sus subagentes o a algo en segundo plano: lo que se
    /// muestra en vez de «Listo» («Esperando a 2 subagentes»).
    pub waiting: Option<String>,
    pub model: Option<String>,
    /// El agente ACP (`opencode`, `agy`…); `None` es Claude.
    pub acp: Option<String>,
    /// La delegó otra conversación (`atic_delegate`): solo ella le escribe.
    pub subagent: bool,
    /// La sesión de la conversación que la delegó, si está abierta y ya tiene una.
    pub parent: Option<String>,
    /// El rol con que se le delegó.
    pub role: Option<String>,
    /// Su modo de permisos (el de Claude, o el del agente ACP), si se sabe.
    pub mode: Option<String>,
    /// El esfuerzo elegido; `None`: el predeterminado.
    pub effort: Option<String>,
    /// Su proyecto (el id del espacio); `None` en un chat suelto.
    pub workspace: Option<u64>,
    /// La primera solicitud que espera respuesta (permiso, pregunta o plan), para el celular.
    pub permission: Option<PhoneAsk>,
    /// Qué hace con un turno en curso («Editando main.rs»), como la actividad del notch.
    /// Un `code-links.json` de una versión anterior no la trae.
    #[serde(default)]
    pub activity: Option<String>,
    /// Los comandos con «/» (nombre, descripción) que la sesión dijo tener: los de un
    /// agente ACP, y los de Claude solo en la primera de sus conversaciones (son los mismos
    /// para todas; así el archivo de otro proceso no se infla). Un `code-links.json` de una
    /// versión anterior no los trae.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<(String, String)>,
}

/// Una solicitud de la conversación como la contesta el celular (`atic_sync::PermissionAsk`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PhoneAsk {
    /// El `requestId` del sidecar.
    pub id: String,
    /// El nombre de la herramienta (`Bash`, `AskUserQuestion`, `ExitPlanMode`…).
    pub tool: String,
    /// Sobre qué es (el comando, la ruta) o, en un plan, el plan en Markdown.
    pub detail: Option<String>,
    /// En un plan: aprobar puede además aceptar las ediciones solas («Permitir siempre»).
    pub can_always: bool,
    pub questions: Vec<atic_sync::AgentQuestion>,
}

/// La primera sesión de una conversación: la que el celular usa como su tarjeta.
fn first_session(chat: &Chat) -> Option<&str> {
    [chat.session_id.as_deref(), chat.acp_session.as_deref()].into_iter().flatten().find(|session| !session.is_empty())
}

/// Las sesiones de las conversaciones, con su clave. Una conversación sin sesión
/// todavía (no ha respondido nada) no aparece en el notch y no se enlaza.
fn links_of(chats: &[Chat], active: Option<&str>, window_active: bool) -> Vec<ChatLink> {
    chats
        .iter()
        // La sesión de sondeo (`PROBE`) es interna: no es una conversación que mostrar.
        .filter(|chat| chat.key != super::PROBE)
        .flat_map(|chat| {
            let in_view = window_active && active == Some(chat.key.as_str());
            let delegation = chat.delegation.as_ref();
            let parent = delegation.and_then(|d| chats.iter().find(|c| c.key == d.parent)).and_then(first_session).map(str::to_string);
            let role = delegation.and_then(|d| d.role.clone()).filter(|r| !r.trim().is_empty());
            let pending = chat.pending(chats);
            let waiting = (!chat.busy && pending.any()).then(|| pending.label());
            let activity = chat.busy.then(|| crate::agents::chat_activity(&chat.items));
            [chat.session_id.as_deref(), chat.acp_session.as_deref()]
                .into_iter()
                .flatten()
                .filter(|session| !session.is_empty())
                .map(move |session| ChatLink {
                    session: session.to_string(),
                    key: chat.key.clone(),
                    in_view,
                    title: chat.title.clone(),
                    cwd: chat.cwd.clone(),
                    unread: chat.unread,
                    busy: chat.busy,
                    waiting: waiting.clone(),
                    model: chat.model.clone(),
                    acp: chat.acp.map(str::to_string),
                    subagent: delegation.is_some(),
                    parent: parent.clone(),
                    role: role.clone(),
                    mode: None,
                    effort: None,
                    workspace: (chat.workspace != super::LOOSE).then_some(chat.workspace),
                    permission: chat.permissions.first().map(super::permissions::phone_ask),
                    activity: activity.clone(),
                    commands: if chat.acp.is_some() { chat.acp_cfg.commands.clone() } else { Vec::new() },
                })
        })
        .collect()
}

/// Lo que la pill le pide a `Atic Code.app` (otro proceso): abrir la
/// conversación de una sesión. Va por un archivo en la carpeta de datos
/// (`code-open.json`), que Atic Code lee cada medio segundo y borra: sirve
/// igual con la app cerrada (la lee al arrancar) o abierta, sin sockets.
#[derive(serde::Serialize, serde::Deserialize)]
struct OpenRequest {
    session: String,
    cwd: PathBuf,
    title: String,
}

fn request_file() -> Option<PathBuf> {
    crate::paths::file("code-open.json")
}

/// La pill pide abrir esa sesión en Atic Code.
pub fn request_open(session: &str, cwd: &std::path::Path, title: &str) {
    let Some(path) = request_file() else {
        return;
    };
    let request = OpenRequest { session: session.to_string(), cwd: cwd.to_path_buf(), title: title.to_string() };
    if let Ok(bytes) = serde_json::to_vec(&request) {
        // Escribe aparte y renombra: quien lee nunca ve el archivo a medias.
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Atic Code atiende el pedido de la pill, si hay uno y su ventana ya existe.
pub fn take_open_request(cx: &mut App) {
    let Some(path) = request_file().filter(|path| path.is_file()) else {
        return;
    };
    let Some(handle) = handle(cx) else {
        return;
    };
    let request = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<OpenRequest>(&bytes).ok());
    let _ = std::fs::remove_file(&path);
    if let Some(OpenRequest { session, cwd, title }) = request {
        let _ = handle.update(cx, |view, window, cx| {
            crate::win::bring_to_front(window);
            view.resume_session(session, cwd, title, window, cx);
        });
    }
}

/// Los comandos con «/» y las skills de un agente, como se los lista al celular
/// ([`atic_sync::feature::COMMANDS`]): los que la sesión dijo tener y las skills del disco
/// (`~/.claude/skills` y las del proyecto), sin repetir y por orden alfabético.
pub fn slash_commands(session: &[(String, String)], project: Option<&Path>) -> Vec<atic_sync::SlashCommand> {
    merge_commands(session, super::agent_menu::local_skills(project))
}

/// Une los comandos de la sesión con las skills: gana el de la sesión (a su descripción
/// vacía se le presta la de la skill del mismo nombre) y el resultado queda ordenado.
fn merge_commands(session: &[(String, String)], skills: Vec<(String, String)>) -> Vec<atic_sync::SlashCommand> {
    let described: std::collections::HashMap<String, &str> =
        skills.iter().filter(|(_, d)| !d.is_empty()).map(|(n, d)| (n.trim_start_matches('/').to_lowercase(), d.as_str())).collect();
    let from_session = session.iter().map(|(name, description)| {
        let description = if description.trim().is_empty() { described.get(&name.trim_start_matches('/').to_lowercase()).copied().unwrap_or_default() } else { description.as_str() };
        atic_sync::SlashCommand { name: name.clone(), description: description.to_string() }
    });
    let from_disk = skills.iter().map(|(name, description)| atic_sync::SlashCommand { name: name.clone(), description: description.clone() });
    let mut commands = atic_sync::clean_commands(from_session.chain(from_disk).collect());
    commands.sort_by_key(|c| c.name.to_lowercase());
    commands
}

/// La conversación de Atic Code de esa sesión, si la hay.
pub fn link_for<'a>(links: &'a [ChatLink], session: &str) -> Option<&'a ChatLink> {
    if session.is_empty() {
        return None;
    }
    links.iter().find(|link| link.session == session)
}

/// P1: si el fin de turno de un hijo delegado avisa al usuario (tarjeta y sonido).
///
/// Un hijo con su padre vivo no avisa: el orquestador ya recibe su resultado solo
/// (`delegate_finished` se lo entrega). Sí avisa si falló o pide permiso/atención, o
/// si ya no hay padre que lo reciba (se cerró). Sin delegación, avisa como siempre.
/// Es pura para poder testearla y, más adelante, leer una política (P5).
pub fn should_notify_child(subagent: bool, parent_alive: bool, failed: bool, needs_attention: bool) -> bool {
    if !subagent {
        return true;
    }
    if failed || needs_attention {
        return true;
    }
    !parent_alive
}

/// P1: «mirando» se evalúa contra la conversación raíz, no por hijo: ver al
/// orquestador (o a la raíz de la cadena, en un nieto) cuenta como ver al hijo
/// (su resultado ya lo tienes delante).
pub fn viewing_root(link: &ChatLink, links: &[ChatLink]) -> bool {
    if link.in_view {
        return true;
    }
    // Se sube por la cadena (hijo → padre → … → raíz): ver cualquiera cuenta.
    // Acotado por si acaso: la cadena real no cicla (el padre es anterior).
    let mut parent = link.parent.as_deref();
    for _ in 0..8 {
        let Some(session) = parent else {
            return false;
        };
        let Some(up) = links.iter().find(|l| l.session == session) else {
            return false;
        };
        if up.in_view {
            return true;
        }
        parent = up.parent.as_deref();
    }
    false
}

/// P1/P3: ver el turno de una conversación es verla a ella, a quien la delegó o
/// a la raíz de la cadena (el resultado del hijo ya está delante).
pub fn turn_seen(chat: &Chat, active: Option<&str>) -> bool {
    let Some(active) = active else {
        return false;
    };
    if active == chat.key {
        return true;
    }
    chat.delegation.as_ref().is_some_and(|d| d.parent == active || d.root == active)
}

/// P1: si el fin de turno de este enlace deja fila en la bandeja, con lo que el
/// enlace ya sabe (padre vivo = su sesión sigue enlazada; atención = un permiso
/// esperando). El fallo no viaja en la sesión: lo cubre el aviso (`notify.rs`).
pub fn notifies(link: &ChatLink, links: &[ChatLink]) -> bool {
    let parent_alive = link.parent.as_deref().is_some_and(|parent| links.iter().any(|l| l.session == parent));
    should_notify_child(link.subagent, parent_alive, false, link.permission.is_some())
}

/// Las sesiones de Atic Code ahora mismo: las de su ventana o, si Atic Code corre en otro
/// proceso, las que publicó (`code-links.json`); vacío si está cerrada.
pub fn chat_links(cx: &App) -> Vec<ChatLink> {
    let Some(handle) = handle(cx) else {
        return remote_links();
    };
    handle
        .read_with(cx, |view, _| {
            let mut links = links_of(&view.chats, view.active.as_deref(), view.window_active);
            // Los comandos de Claude son los mismos en todas sus conversaciones: van en una.
            if let Some(link) = links.iter_mut().find(|link| link.acp.is_none()) {
                link.commands = view.commands.clone();
            }
            for link in &mut links {
                if let Some(chat) = view.chats.iter().find(|c| c.key == link.key) {
                    let (mode, effort) = view.mode_and_effort(chat);
                    link.mode = mode;
                    link.effort = effort;
                }
            }
            links
        })
        .unwrap_or_default()
}

/// La sesión en la que sigue `session`: si se traspasó en el mismo chat, la nueva.
pub fn followed_session(session: &str) -> String {
    super::transfer::continued_as(session).filter(|next| next != session).unwrap_or_else(|| session.to_string())
}

/// De qué agente es una conversación guardada (`None`: de Claude). Una que no está en el
/// historial de la barra (salió en `sessions.list`) lo necesita: sin eso se retomaba como si
/// fuera de Claude.
pub(super) fn saved_agent(session: &str) -> Option<&'static str> {
    super::marks::listed(session)
        .and_then(|listed| listed.agent)
        .or_else(|| super::acp_sessions::entries().iter().find(|e| e.session_id == session).and_then(|e| super::acp::agent(&e.cli)).map(|a| a.cli))
}

/// Las conversaciones que el celular mira (`phone::watched_chats`):
/// sus últimas partes, desde lo que la ventana tiene en memoria. Con la ventana cerrada
/// no hay ninguna. Lo llama el sondeo del notch (`agents.rs`), cada segundo.
/// Si la sesión se traspasó en el mismo chat, se sigue a la nueva (`continued_as`).
pub fn publish_watched(cx: &App) {
    let wanted = crate::phone::watched_chats();
    // En macOS la ventana vive en otro proceso (`Atic Code.app`): se le dice qué se mira y
    // ella deja sus partes junto a sus conversaciones (`code-links.json`).
    if handle(cx).is_none() {
        ask_watched(&wanted);
        if wanted.is_empty() {
            return;
        }
        let Some(published) = remote_published() else {
            // Cerrada: no hay de dónde sacarlas.
            for session in wanted {
                crate::phone::publish_chat(&session, None);
            }
            return;
        };
        for session in wanted {
            // Lo que todavía no contestó se deja esperar (`phone::CHAT_WAIT`).
            if let Some((_, entries)) = published.chats.iter().find(|(asked, _)| *asked == session) {
                crate::phone::publish_chat(&session, entries.clone());
            }
        }
        return;
    }
    if wanted.is_empty() {
        return;
    }
    let found = watched_entries(cx, &wanted).unwrap_or_else(|| wanted.iter().map(|session| (session.clone(), None)).collect());
    for (session, entries) in found {
        crate::phone::publish_chat(&session, entries);
    }
}

/// Las últimas partes de cada sesión de `wanted` según la ventana de este proceso (`None`
/// por sesión si no es suya). `None` si la ventana no está abierta aquí.
fn watched_entries(cx: &App, wanted: &[String]) -> Option<Vec<(String, Option<crate::agents::ChatEntries>)>> {
    handle(cx).and_then(|handle| {
            handle
                .read_with(cx, |view, _| {
                    wanted
                        .iter()
                        .map(|session| (session.clone(), view.chat_of_session(session).map(|chat| watched(chat, crate::agents::chat_entries(&chat.items, crate::phone::CODE_WATCH_ENTRIES)))))
                        .collect::<Vec<_>>()
                })
                .ok()
        })
}

/// Las partes de `chat` con lo que necesitan los parches: su cola y su sesión.
pub(super) fn watched(chat: &Chat, mut found: crate::agents::ChatEntries) -> crate::agents::ChatEntries {
    // Claude y Codex dejan registro en disco, con lo que la ventana no carga.
    found.session = match chat.acp {
        None => chat.session_id.clone(),
        Some("codex") => chat.acp_session.clone(),
        Some(_) => None,
    };
    found.queued = chat
        .queued
        .iter()
        .map(|message| {
            let text = super::delegate::without_guide(&message.text);
            let (text, files) = super::split_attached_files(text);
            atic_sync::QueuedPrompt { id: message.id.to_string(), text: text.to_string(), attachments: (files.len() + message.images.len()) as u32 }
        })
        .collect();
    found
}

/// Una conversación de un proyecto, como la ve el celular (`phone::reply_projects`).
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneSession {
    pub id: String,
    pub title: String,
    /// La última actividad, en milisegundos desde 1970.
    pub updated_ms: Option<i64>,
    pub branch: Option<String>,
    pub open: bool,
    pub busy: bool,
    pub unread: bool,
    pub agent: Option<String>,
}

/// Un proyecto de Atic Code para el celular.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneProject {
    pub id: u64,
    pub name: String,
    pub root: Option<PathBuf>,
    pub sessions: Vec<PhoneSession>,
    /// La ventana no tiene su historial (cerrada o todavía cargándolo): las guardadas
    /// se leen del disco (`saved_on_disk`) fuera del hilo de la ventana.
    pub from_disk: bool,
}

/// Lo que el celular necesita para su lista de proyectos y el menú de un chat nuevo.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhoneProjects {
    pub projects: Vec<PhoneProject>,
    /// Los agentes con que se puede crear un chat (CLI y nombre), Claude primero.
    pub agents: Vec<(String, String)>,
    /// Los modelos de Claude (id y nombre; el id vacío es el predeterminado).
    pub models: Vec<(String, String)>,
}

/// Segundos o milisegundos (los dos llegan del sidecar) a milisegundos.
fn to_ms(modified: f64) -> i64 {
    if modified < 1e12 {
        (modified * 1000.0) as i64
    } else {
        modified as i64
    }
}

/// Las conversaciones de un espacio para el celular: las abiertas (con sesión) y las
/// guardadas, sin repetir y lo más nuevo primero.
fn sessions_of(chats: &[Chat], saved: &[super::SessionInfo], workspace: u64) -> Vec<PhoneSession> {
    sessions_of_filtered(chats, saved, workspace, &std::collections::HashSet::new())
}

pub(super) fn sessions_of_filtered(
    chats: &[Chat],
    saved: &[super::SessionInfo],
    workspace: u64,
    superseded: &std::collections::HashSet<String>,
) -> Vec<PhoneSession> {
    let mut out: Vec<PhoneSession> = chats
        .iter()
        .filter(|c| c.workspace == workspace)
        .filter_map(|chat| {
            let id = first_session(chat)?.to_string();
            let saved = saved.iter().find(|s| s.session_id == id);
            Some(PhoneSession {
                id,
                title: chat.title.clone(),
                updated_ms: saved.and_then(|s| s.modified).map(to_ms),
                branch: saved.and_then(|s| s.branch.clone()),
                open: true,
                busy: chat.busy,
                unread: chat.unread,
                agent: Some(chat.acp.unwrap_or("claude").to_string()),
            })
        })
        .collect();
    for info in saved {
        if out.iter().any(|s| s.id == info.session_id) || superseded.contains(&info.session_id) {
            continue;
        }
        out.push(PhoneSession {
            id: info.session_id.clone(),
            title: info.title.clone(),
            updated_ms: info.modified.map(to_ms),
            branch: info.branch.clone(),
            open: false,
            busy: false,
            unread: false,
            agent: Some("claude".into()),
        });
    }
    // Las abiertas sin fecha van arriba: se están usando.
    out.sort_by_key(|s| std::cmp::Reverse(if s.open && s.updated_ms.is_none() { i64::MAX } else { s.updated_ms.unwrap_or(0) }));
    out
}

/// Los proyectos de Atic Code con sus conversaciones. Con la ventana cerrada, los
/// espacios guardados sin conversaciones (el historial lo lee el sidecar de la
/// ventana); con ella abierta, pide el historial que falte para la próxima vez.
pub fn projects_for_phone(cx: &mut App) -> PhoneProjects {
    let claude = ("claude".to_string(), crate::agents::AGENTS.iter().find(|a| a.cli == "claude").map_or("Claude", |a| a.name).to_string());
    let Some(handle) = handle(cx) else {
        let workspaces = crate::kit::workspaces::Workspaces::load();
        return PhoneProjects {
            projects: workspaces
                .list()
                .iter()
                .map(|w| PhoneProject { id: w.id, name: w.name.clone(), root: w.main().cloned(), sessions: Vec::new(), from_disk: true })
                .collect(),
            agents: vec![claude],
            models: super::config::MODELS.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect(),
        };
    };
    handle
        .update(cx, |view, _, cx| {
            let missing: Vec<u64> = view
                .workspaces
                .list()
                .iter()
                .filter(|w| !view.history.contains_key(&w.id) && !view.history_loading.contains(&w.id))
                .map(|w| w.id)
                .collect();
            for workspace in missing {
                view.load_history_for(workspace, cx);
            }
            let projects = view
                .workspaces
                .list()
                .iter()
                .map(|w| {
                    let saved = view.history.get(&w.id).map(Vec::as_slice).unwrap_or_default();
                    let superseded = super::transfer::superseded_with(|next| {
                        view.chats.iter().any(|c| c.workspace == w.id && first_session(c) == Some(next))
                            || saved.iter().any(|s| s.session_id == next)
                    });
                    PhoneProject {
                        id: w.id,
                        name: w.name.clone(),
                        root: w.main().cloned(),
                        sessions: sessions_of_filtered(&view.chats, saved, w.id, &superseded),
                        from_disk: !view.history.contains_key(&w.id),
                    }
                })
                .collect();
            let mut agents = vec![claude];
            for cli in view.visible_acp() {
                let name = crate::agents::AGENTS.iter().find(|a| a.cli == cli).map_or(cli, |a| a.name);
                agents.push((cli.to_string(), name.to_string()));
            }
            let models = if view.models.is_empty() {
                super::config::MODELS.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect()
            } else {
                view.models.clone()
            };
            PhoneProjects { projects, agents, models }
        })
        .unwrap_or_default()
}

/// Un chat nuevo desde el celular en el proyecto `workspace`, con su primer mensaje:
/// queda en la barra de Atic Code sin quitarle la vista a lo que se está mirando.
/// `done` recibe su clave (la que vuelve en la tarjeta como `chat_key`) o por qué no se
/// creó: enseguida si la ventana está en este proceso; si Atic Code es otra app
/// (`Atic Code.app`), cuando ella conteste y desde otro hilo. La ventana tiene que estar
/// abierta o abriéndose (`main.rs` la abre).
pub fn new_chat_from_phone(
    cx: &mut App,
    workspace: u64,
    agent: Option<&str>,
    model: Option<String>,
    text: &str,
    images: Vec<(String, Vec<u8>)>,
    done: impl FnOnce(Result<String, String>) + Send + 'static,
) {
    if handle(cx).is_none() {
        let (agent, text, images) = (agent.map(str::to_string), text.to_string(), images_base64(images));
        return ask_remote_reply(remote_expected(), |req_id| Remote::NewChat { req_id, workspace, agent, model, text, images }, done);
    }
    done(new_chat_here(cx, workspace, agent, model, text, images))
}

/// El chat nuevo en la ventana de este proceso.
fn new_chat_here(
    cx: &mut App,
    workspace: u64,
    agent: Option<&str>,
    model: Option<String>,
    text: &str,
    images: Vec<(String, Vec<u8>)>,
) -> Result<String, String> {
    let handle = handle(cx).ok_or_else(|| crate::i18n::t("pill.phone.code.closed").to_string())?;
    let spec = NewChatSpec {
        workspace,
        agent: agent.map(str::to_string),
        model: model.filter(|m| !m.is_empty()),
        text: text.to_string(),
        images,
        ..Default::default()
    };
    handle
        .update(cx, |view, _, cx| create_chat(view, spec, cx))
        .unwrap_or_else(|_| Err(crate::i18n::t("pill.phone.code.closed").into()))
}

/// Con qué parte un chat nuevo del celular. Lo que no viene queda como en el PC.
#[derive(Default)]
pub(super) struct NewChatSpec {
    pub workspace: u64,
    pub agent: Option<String>,
    /// En Claude, vacío es «Predeterminado» elegido a propósito.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub text: String,
    /// (tipo, bytes) de las imágenes, que van como imagen.
    pub images: Vec<(String, Vec<u8>)>,
    /// Los demás adjuntos, que van como `@ruta`.
    pub files: Vec<PathBuf>,
    /// El PC permite «Omitir permisos» desde el celular.
    pub allow_bypass: bool,
}

/// El agente ACP que se llama `cli`, si está instalado. Recién abierta la ventana la
/// detección todavía no termina: ahí se mira el PATH.
pub(super) fn installed_agent(view: &CodeView, cli: &str) -> Option<&'static str> {
    view.acp_installed
        .iter()
        .copied()
        .find(|c| *c == cli)
        .or_else(|| super::acp::AGENTS.iter().find(|a| a.cli == cli && crate::agents::on_path(a.cli)).map(|a| a.cli))
}

/// Un chat nuevo en la ventana, con su primer mensaje; devuelve su clave. Queda en la
/// barra sin quitarle la vista a lo que se está mirando.
pub(super) fn create_chat(view: &mut CodeView, spec: NewChatSpec, cx: &mut Context<CodeView>) -> Result<String, String> {
    let t = |key: &'static str| crate::i18n::t(key).to_string();
    let workspace = spec.workspace;
    if view.workspaces.get(workspace).is_none() {
        return Err(t("pill.phone.code.noProject"));
    }
    let cwd = view.workspace_dir(workspace).ok_or_else(|| t("pill.phone.code.noProject"))?;
    let acp = match spec.agent.as_deref().filter(|a| !a.is_empty() && *a != "claude") {
        None => None,
        Some(cli) => Some(installed_agent(view, cli).ok_or_else(|| t("pill.phone.code.noAgent"))?),
    };
    let mut images = Vec::new();
    let mut files = spec.files;
    // Las imágenes adjuntas van como imagen; las que pasan el tope de un mensaje, como archivo.
    let mut count = spec.images.len();
    files.retain(|path| {
        let Some(mime) = super::image_type(path).filter(|_| count < super::MAX_IMAGES) else {
            return true;
        };
        match std::fs::read(path) {
            Ok(bytes) => {
                images.push((mime.to_string(), bytes));
                count += 1;
                false
            }
            Err(_) => true,
        }
    });
    let mut all = spec.images;
    all.append(&mut images);
    let (blocks, thumbs) = image_blocks(all);
    let files: Vec<String> = files.iter().map(|path| super::relative_to(path, std::slice::from_ref(&cwd))).collect();
    if blocks.is_empty() && files.is_empty() && spec.text.trim().is_empty() {
        return Err(t("pill.phone.code.empty"));
    }
    let text = super::compose_message(&spec.text, None, &files, !blocks.is_empty());
    let key = view.new_key();
    let mut chat = Chat::new(key.clone(), workspace, cwd);
    chat.acp = acp;
    let mut claude_mode = None;
    match acp {
        Some(cli) => {
            if let Some(draft) = view.acp_drafts.get(cli) {
                chat.acp_cfg = draft.clone();
            }
            apply_acp_choices(cli, &mut chat.acp_cfg, spec.model.as_deref(), spec.effort.as_deref(), spec.mode.as_deref(), spec.allow_bypass)?;
        }
        None => {
            chat.want_model = spec.model;
            if let Some(effort) = spec.effort.filter(|e| !e.is_empty()) {
                if !super::config::EFFORTS.iter().any(|(id, _)| *id == effort) {
                    return Err(crate::i18n::tf("pill.phone.code.badEffort", &[("effort", &effort)]));
                }
                chat.want_effort = Some(effort);
            }
            if let Some(mode) = spec.mode.filter(|m| !m.is_empty()) {
                if !super::config::MODES.iter().any(|(id, _)| *id == mode) {
                    return Err(t("pill.phone.code.noMode"));
                }
                if mode == "bypassPermissions" && !spec.allow_bypass {
                    return Err(t("pill.phone.code.bypassOff"));
                }
                claude_mode = Some(mode);
            }
        }
    }
    view.chats.push(chat);
    // El modo de Claude es uno para todos los proyectos, como al cambiarlo en el PC.
    if let Some(mode) = claude_mode {
        view.apply_permission_mode(workspace, &mode, cx);
    }
    view.dispatch_message(key.clone(), text, blocks, thumbs, cx);
    cx.notify();
    Ok(key)
}

/// ¿Este modo no pregunta nada? Cada agente le pone su nombre.
pub fn is_bypass_mode(agent: Option<&str>, mode: &str) -> bool {
    const ANY: [&str; 5] = ["bypasspermissions", "full-access", "danger-full-access", "yolo", "bypass"];
    ANY.iter().any(|known| mode.eq_ignore_ascii_case(known)) || agent.is_some_and(|cli| super::config::acp_bypass_mode(cli, &[mode]).is_some())
}

/// Deja en `cfg` el modelo, el razonamiento y el modo que se piden, con las opciones que
/// el agente ofrece de verdad. Devuelve lo cambiado (opción, o `None` para el modo, y su
/// valor) para avisarle a una sesión abierta.
pub(super) fn apply_acp_choices(
    cli: &str,
    cfg: &mut super::chat::AcpConfig,
    model: Option<&str>,
    effort: Option<&str>,
    mode: Option<&str>,
    allow_bypass: bool,
) -> Result<Vec<(Option<String>, String)>, String> {
    let t = |key: &'static str| crate::i18n::t(key).to_string();
    let mut changes: Vec<(Option<String>, String)> = Vec::new();
    let mut new_model = false;
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        let option = cfg
            .options
            .iter()
            .find(|o| o.category == "model" && o.choices.iter().any(|c| c.value == model))
            .ok_or_else(|| t("pill.phone.code.noModel"))?;
        new_model = option.current != model;
        changes.push((Some(option.id.clone()), model.to_string()));
    }
    if let Some(effort) = effort {
        // Vacío: el predeterminado, si el agente tiene ese valor; si no, no se toca.
        let wanted = if effort.is_empty() { "default" } else { effort };
        let option = cfg.options.iter().find(|o| o.category == "thought_level");
        let offered = option.is_some_and(|o| o.choices.iter().any(|c| c.value == wanted));
        match option {
            // Con otro modelo sus niveles pueden ser otros: decide el agente al abrir.
            Some(option) if offered || (new_model && !effort.is_empty()) => changes.push((Some(option.id.clone()), wanted.to_string())),
            _ if effort.is_empty() => {}
            _ => return Err(crate::i18n::tf("pill.phone.code.badEffort", &[("effort", &effort)])),
        }
    }
    if let Some(mode) = mode.filter(|m| !m.is_empty()) {
        // El celular viejo ofrece los modos de Claude: se traducen al del agente que se parece.
        let mode = acp_mode_for(mode, &cfg.modes).ok_or_else(|| t("pill.phone.code.noMode"))?;
        if !allow_bypass && is_bypass_mode(Some(cli), &mode) {
            return Err(t("pill.phone.code.bypassOff"));
        }
        changes.push((cfg.mode_config.clone(), mode));
    }
    for (option, value) in &changes {
        match option {
            Some(id) => cfg.set(id, value),
            None => cfg.mode = Some(value.clone()),
        }
    }
    Ok(changes)
}

/// Lo que se deja en una conversación que todavía no abre su sesión para cambiarle algo:
/// solo lo cambiado. Con el borrador entero, al retomarla le pisaría lo que traía.
fn only_changed(cfg: super::chat::AcpConfig, changes: &[(Option<String>, String)]) -> super::chat::AcpConfig {
    let changed = |id: &str| changes.iter().any(|(option, _)| option.as_deref() == Some(id));
    let mode_changed = changes.iter().any(|(option, _)| option.is_none() || option.as_deref() == cfg.mode_config.as_deref());
    super::chat::AcpConfig {
        options: cfg.options.into_iter().filter(|o| changed(&o.id)).collect(),
        mode: cfg.mode.filter(|_| mode_changed),
        mode_config: cfg.mode_config,
        modes: cfg.modes,
        commands: cfg.commands,
    }
}

/// Todo lo que se puede elegir en `cfg`, y lo que ya se había cambiado. Una conversación
/// guardada que todavía no abre su sesión solo lleva eso: el resto sale del borrador.
pub(super) fn full_acp_cfg(draft: Option<&super::chat::AcpConfig>, cfg: &super::chat::AcpConfig) -> (super::chat::AcpConfig, Vec<(Option<String>, String)>) {
    let Some(draft) = draft.filter(|draft| cfg.is_empty() || cfg.options.len() < draft.options.len()) else {
        return (cfg.clone(), Vec::new());
    };
    let mut full = draft.clone();
    let mut chosen: Vec<(Option<String>, String)> = cfg.options.iter().map(|o| (Some(o.id.clone()), o.current.clone())).collect();
    for option in &cfg.options {
        full.set(&option.id, &option.current);
    }
    if let Some(mode) = &cfg.mode {
        full.mode = Some(mode.clone());
        chosen.push((full.mode_config.clone(), mode.clone()));
    }
    (full, chosen)
}

/// Cambia opciones del agente ACP de la conversación `key`, abierta o no.
fn choose_acp(
    view: &mut CodeView,
    key: &str,
    cli: &'static str,
    model: Option<&str>,
    effort: Option<&str>,
    mode: Option<&str>,
    allow_bypass: bool,
    cx: &mut Context<CodeView>,
) -> Result<(), String> {
    let gone = || crate::i18n::t("pill.phone.code.gone").to_string();
    let draft = view.acp_drafts.get(cli).cloned();
    let chat = view.chats.iter_mut().find(|c| c.key == key).ok_or_else(gone)?;
    // Guardada y sin abrir: no se sabe con qué quedó su sesión.
    let unopened = !chat.live && chat.acp_session.is_some();
    let (mut cfg, mut kept) = if unopened || chat.acp_cfg.is_empty() { full_acp_cfg(draft.as_ref(), &chat.acp_cfg) } else { (chat.acp_cfg.clone(), Vec::new()) };
    let changes = apply_acp_choices(cli, &mut cfg, model, effort, mode, allow_bypass)?;
    if unopened {
        kept.extend(changes.iter().cloned());
        chat.acp_cfg = only_changed(cfg, &kept);
        // Se abre de una vez con lo elegido: así el PC vuelve a ver todas sus opciones.
        view.ensure_live(key, cx);
        cx.notify();
        return Ok(());
    }
    // Una conversación sin sesión todavía parte con el borrador, como en el PC.
    chat.acp_cfg = cfg;
    if chat.live {
        for (option, value) in changes {
            match option {
                Some(id) => view.fire("setConfig", serde_json::json!({ "key": key, "configId": id, "value": value }), cx),
                None => view.fire("setMode", serde_json::json!({ "key": key, "modeId": value }), cx),
            }
        }
    }
    cx.notify();
    Ok(())
}

/// El modelo (vacío: el predeterminado) y el esfuerzo de una conversación, desde el
/// celular. En un agente ACP son sus opciones de modelo y de razonamiento. `done` recibe
/// si se pudo, como en `new_chat_from_phone`.
pub fn set_model_from_phone(cx: &mut App, key: &str, model: &str, effort: Option<&str>, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    if handle(cx).is_none() {
        let (key, model, effort) = (key.to_string(), model.to_string(), effort.map(str::to_string));
        return ask_remote_reply(remote_published().is_some(), |req_id| Remote::SetModel { key, model, effort, req_id: Some(req_id) }, move |reply| done(reply.map(drop)));
    }
    done(set_model_here(cx, key, model, effort))
}

fn set_model_here(cx: &mut App, key: &str, model: &str, effort: Option<&str>) -> Result<(), String> {
    let handle = handle(cx).ok_or_else(|| crate::i18n::t("pill.phone.code.closed").to_string())?;
    handle
        .update(cx, |view, _, cx| {
            let chat = view.chats.iter_mut().find(|c| c.key == key).ok_or_else(|| crate::i18n::t("pill.phone.code.gone").to_string())?;
            if let Some(cli) = chat.acp {
                if model.is_empty() && effort.is_none_or(str::is_empty) {
                    return Err(crate::i18n::t("pill.phone.code.noModel").to_string());
                }
                return choose_acp(view, key, cli, Some(model), effort, None, false, cx);
            }
            if let Some(effort) = effort.filter(|e| !e.is_empty() && !super::config::EFFORTS.iter().any(|(id, _)| id == e)) {
                return Err(crate::i18n::tf("pill.phone.code.badEffort", &[("effort", &effort)]));
            }
            chat.want_model = Some(model.to_string());
            if let Some(effort) = effort {
                chat.want_effort = Some(effort.to_string());
            }
            view.sync_chat_settings(key, cx);
            cx.notify();
            Ok(())
        })
        .unwrap_or_else(|_| Err(crate::i18n::t("pill.phone.code.closed").into()))
}

/// El modo de una conversación, desde el celular. En Claude el modo de permisos es uno
/// para todos los proyectos (como al cambiarlo en el PC); en un agente ACP, el suyo.
/// Quien llama ya decidió si `bypassPermissions` se permite (`phone.rs`). `done` recibe
/// si se pudo, como en `new_chat_from_phone`.
pub fn set_mode_from_phone(cx: &mut App, key: &str, mode: &str, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    if handle(cx).is_none() {
        let (key, mode) = (key.to_string(), mode.to_string());
        return ask_remote_reply(remote_published().is_some(), |req_id| Remote::SetMode { key, mode, req_id: Some(req_id) }, move |reply| done(reply.map(drop)));
    }
    done(set_mode_here(cx, key, mode))
}

fn set_mode_here(cx: &mut App, key: &str, mode: &str) -> Result<(), String> {
    let handle = handle(cx).ok_or_else(|| crate::i18n::t("pill.phone.code.closed").to_string())?;
    handle
        .update(cx, |view, _, cx| {
            let chat = view.chats.iter().find(|c| c.key == key).ok_or_else(|| crate::i18n::t("pill.phone.code.gone").to_string())?;
            if let Some(cli) = chat.acp {
                // Los modos propios del agente que no preguntan (`full-access`, `yolo`…) piden
                // el mismo permiso que «Omitir permisos».
                let allow_bypass = bypass_allowed_here(view);
                return choose_acp(view, key, cli, None, None, Some(mode), allow_bypass, cx);
            }
            if chat.delegation.is_some() {
                return Err(crate::i18n::t("pill.phone.code.subagentMode").into());
            }
            if !super::config::MODES.iter().any(|(id, _)| *id == mode) {
                return Err(crate::i18n::t("pill.phone.code.noMode").into());
            }
            let workspace = chat.workspace;
            view.apply_permission_mode(workspace, mode, cx);
            Ok(())
        })
        .unwrap_or_else(|_| Err(crate::i18n::t("pill.phone.code.closed").into()))
}

/// Lo mismo que decide la pill (`phone::bypass_allowed`), visto desde la ventana: se prendió
/// en Ajustes → Celular o alguna conversación ya está en ese modo.
fn bypass_allowed_here(view: &CodeView) -> bool {
    crate::phone::bypass_allowed() || view.chats.iter().any(|c| c.delegation.is_none() && c.acp.is_none() && view.mode_and_effort(c).0.as_deref() == Some("bypassPermissions"))
}

/// El modo de un agente ACP que corresponde a `requested`. El celular recibe una sola lista
/// de modos, la de Claude (`default`, `acceptEdits`, `plan`, `bypassPermissions`), así que
/// uno de esos se traduce al del agente que hace lo mismo (`plan` en OpenCode, `read-only`
/// en Codex, `yolo` en Gemini…). Un id que el agente tenga tal cual vale directo. `None`:
/// el agente no tiene uno parecido.
fn acp_mode_for(requested: &str, modes: &[(String, String, String)]) -> Option<String> {
    if let Some((id, _, _)) = modes.iter().find(|(id, _, _)| id == requested) {
        return Some(id.clone());
    }
    let similar: &[&str] = match requested {
        "default" => &["default", "auto", "build", "agent", "code"],
        "acceptEdits" => &["acceptedits", "autoedit", "auto_edit", "auto-edit"],
        "plan" => &["plan", "read-only", "readonly"],
        "bypassPermissions" => &["bypasspermissions", "full-access", "yolo", "bypass"],
        _ => &[],
    };
    similar.iter().find_map(|want| modes.iter().find(|(id, _, _)| id.eq_ignore_ascii_case(want)).map(|(id, _, _)| id.clone()))
}

/// Una conversación guardada que se le escribe desde el celular: se retoma en Atic
/// Code sin quitarle la vista a lo que se mira (queda en la barra con su historial) y,
/// cuando el historial ya está, sale el mensaje. La ventana tiene que estar abierta o
/// abriéndose. Si la sesión se traspasó en el mismo chat, el mensaje va a la continuada.
/// `done` recibe si se pudo, como en `new_chat_from_phone`.
pub fn resume_from_phone(
    cx: &mut App,
    workspace: u64,
    session: String,
    title: String,
    text: String,
    images: Vec<(String, Vec<u8>)>,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    if handle(cx).is_none() {
        let images = images_base64(images);
        return ask_remote_reply(remote_expected(), |req_id| Remote::Resume { req_id, workspace, session, title, text, images }, move |reply| done(reply.map(drop)));
    }
    done(resume_here(cx, workspace, session, title, text, images))
}

fn resume_here(cx: &mut App, workspace: u64, session: String, title: String, text: String, images: Vec<(String, Vec<u8>)>) -> Result<(), String> {
    let handle = handle(cx).ok_or_else(|| crate::i18n::t("pill.phone.code.closed").to_string())?;
    let (blocks, thumbs) = image_blocks(images);
    if blocks.is_empty() && text.trim().is_empty() {
        return Err(crate::i18n::t("pill.phone.code.empty").into());
    }
    handle
        .update(cx, |view, _, cx| {
            if view.workspaces.get(workspace).is_none() {
                return Err(crate::i18n::t("pill.phone.code.noProject").to_string());
            }
            let followed = super::transfer::continued_as(&session).filter(|next| next != &session).unwrap_or_else(|| session.clone());
            let wanted = followed.clone();
            let send: Box<dyn FnOnce(&mut CodeView, &mut Context<CodeView>)> = Box::new(move |view, cx| {
                let key = view.chats.iter().find(|c| c.session_id.as_deref() == Some(wanted.as_str())).map(|c| c.key.clone());
                if let Some(key) = key {
                    view.send_from_outside(&key, text, blocks, thumbs, false, cx);
                }
            });
            let agent = saved_agent(&followed);
            let info = super::SessionInfo { session_id: followed, title, modified: None, branch: None, agent };
            view.attach_session(workspace, info, Some(send), cx).map(|_| ()).ok_or_else(|| crate::i18n::t("pill.phone.code.noProject").to_string())
        })
        .unwrap_or_else(|_| Err(crate::i18n::t("pill.phone.code.closed").into()))
}

/// Las conversaciones de Claude guardadas en `dir`, leídas directo de
/// `~/.claude/projects` (como `listSessions` del sidecar, más simple): para el
/// celular cuando la ventana está cerrada o todavía no carga el historial. Lo más
/// nuevo primero; como mucho `limit`. Lee el disco: fuera del hilo de la ventana.
pub fn saved_on_disk(dir: &std::path::Path, limit: usize) -> Vec<PhoneSession> {
    let mut files: Vec<(std::path::PathBuf, i64)> = Vec::new();
    for root in crate::agents::claude_roots() {
        let folder = root.join(claude_folder(dir));
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        files.extend(read
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .filter_map(|p| {
                let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
                let ms = modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64;
                Some((p, ms))
            }));
    }
    files.sort_by_key(|(_, ms)| std::cmp::Reverse(*ms));
    files
        .into_iter()
        .filter_map(|(path, ms)| {
            let id = path.file_stem()?.to_str()?.to_string();
            let (title, branch) = saved_title(&path)?;
            Some(PhoneSession { id, title, updated_ms: Some(ms), branch, open: false, busy: false, unread: false, agent: Some("claude".into()) })
        })
        .take(limit)
        .collect()
}

/// La carpeta de `~/.claude/projects` de un directorio: Claude Code cambia todo lo
/// que no es letra o número ASCII por `-` (`C:\a\b` → `C--a-b`).
pub(super) fn claude_folder(dir: &std::path::Path) -> String {
    dir.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// El título de una conversación guardada (el puesto a mano, el resumen o el primer
/// mensaje) y su rama. `None` si no tiene ningún mensaje de la persona (se abrió y
/// no se usó).
fn saved_title(path: &std::path::Path) -> Option<(String, Option<String>)> {
    use std::io::{Read, Seek, SeekFrom};
    const HEAD: u64 = 512 * 1024;
    const TAIL: u64 = 64 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = Vec::new();
    (&mut file).take(HEAD).read_to_end(&mut head).ok()?;
    let mut tail = Vec::new();
    if len > HEAD {
        file.seek(SeekFrom::Start(len.saturating_sub(TAIL).max(HEAD))).ok()?;
        file.read_to_end(&mut tail).ok()?;
    }
    let mut custom = None;
    let mut summary = None;
    let mut first = None;
    let mut branch = None;
    for line in head.split(|b| *b == b'\n').chain(tail.split(|b| *b == b'\n')) {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        let text = |name: &str| v.get(name).and_then(serde_json::Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        if branch.is_none() {
            branch = text("gitBranch");
        }
        match v.get("type").and_then(serde_json::Value::as_str) {
            // Una vacía devuelve el nombre automático (`marks::reset_claude_title`).
            Some("custom-title") => custom = v.get("customTitle").and_then(serde_json::Value::as_str).map(|_| text("customTitle")).unwrap_or(custom),
            Some("summary") => summary = summary.or_else(|| text("summary")),
            Some("user") if first.is_none() && !v.get("isMeta").and_then(serde_json::Value::as_bool).unwrap_or(false) => {
                first = first_prompt(v.pointer("/message/content"));
            }
            _ => {}
        }
    }
    let title = custom.or(summary).or_else(|| first.clone())?;
    let title = title.lines().next().unwrap_or_default().chars().take(120).collect();
    Some((title, branch))
}

/// El texto de un mensaje de la persona, sin los envoltorios de comandos y avisos
/// (`<command-name>`, `<local-command-stdout>`, «Caveat: …»).
fn first_prompt(content: Option<&serde_json::Value>) -> Option<String> {
    let text = match content? {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(blocks) => blocks.iter().find_map(|b| {
            (b.get("type").and_then(serde_json::Value::as_str) == Some("text")).then(|| b.get("text").and_then(serde_json::Value::as_str)).flatten().map(str::to_string)
        })?,
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty() && !text.starts_with('<') && !text.starts_with("Caveat:") && !text.starts_with("[Request interrupted")).then(|| text.to_string())
}

/// Las imágenes de un mensaje como bloques para el agente y miniaturas para la burbuja.
pub(super) fn image_blocks(images: Vec<(String, Vec<u8>)>) -> (Vec<serde_json::Value>, Vec<std::sync::Arc<gpui::Image>>) {
    use base64::Engine;
    let mut blocks = Vec::new();
    let mut thumbs = Vec::new();
    for (mime, data) in images {
        // La burbuja muestra una miniatura con la proporción de la imagen, no la
        // imagen entera (`image_from`).
        let Some(thumb) = super::chat::image_from(&mime, data.clone()) else {
            continue;
        };
        blocks.push(serde_json::json!({ "mediaType": mime, "data": base64::engine::general_purpose::STANDARD.encode(&data) }));
        thumbs.push(thumb);
    }
    (blocks, thumbs)
}

/// Las imágenes de un mensaje en base64, para un pedido a la Atic Code de al lado.
fn images_base64(images: Vec<(String, Vec<u8>)>) -> Vec<(String, String)> {
    use base64::Engine;
    images.into_iter().map(|(mime, data)| (mime, base64::engine::general_purpose::STANDARD.encode(data))).collect()
}

/// Las de un pedido, de vuelta en bytes; la que no se puede leer se salta.
fn images_bytes(images: Vec<(String, String)>) -> Vec<(String, Vec<u8>)> {
    use base64::Engine;
    images
        .into_iter()
        .filter_map(|(mime, data)| base64::engine::general_purpose::STANDARD.decode(data).ok().map(|bytes| (mime, bytes)))
        .collect()
}

/// Qué pasó con un mensaje que no salió de la caja (`send_from_outside`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outside {
    Sent,
    /// Entró en el turno en curso.
    Steered,
    /// Espera a que termine el turno, con este id en la cola.
    Queued(u64),
}

/// «Aceptar» en la bandeja: la conversación queda leída.
pub fn mark_read(cx: &mut App, key: &str) {
    let Some(handle) = handle(cx) else {
        ask_remote(&Remote::MarkRead { key: key.to_string() });
        return;
    };
    let _ = handle.update(cx, |view, _, cx| {
        if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
            chat.unread = false;
            cx.notify();
        }
    });
}

/// El mensaje rápido del notch en una conversación: sale ya o, con un turno en
/// curso, queda en su cola como si se hubiera escrito ahí. Dice si llegó.
pub fn send_to_chat(cx: &mut App, key: &str, text: &str) -> bool {
    send_with_images(cx, key, text, Vec::new(), false)
}

/// Lo mismo con imágenes (`mime` y bytes), como si se hubieran pegado en la
/// conversación: van al agente como imágenes y se ven en la burbuja.
pub fn send_with_images(cx: &mut App, key: &str, text: &str, images: Vec<(String, Vec<u8>)>, steer: bool) -> bool {
    let Some(handle) = handle(cx) else {
        if images.is_empty() && text.trim().is_empty() {
            return false;
        }
        return ask_remote(&Remote::Send { key: key.to_string(), text: text.to_string(), images: images_base64(images), steer, req_id: None });
    };
    let (blocks, thumbs) = image_blocks(images);
    // Ninguna imagen se pudo leer y no hay texto: no sale un mensaje vacío.
    if blocks.is_empty() && text.trim().is_empty() {
        return false;
    }
    handle
        .update(cx, |view, _, cx| view.send_from_outside(key, text.to_string(), blocks, thumbs, steer, cx).is_some())
        .unwrap_or(false)
}

/// Un mensaje del celular para una conversación, como `send_with_images`. `done` recibe
/// si llegó, como en `new_chat_from_phone`.
pub fn send_from_phone(cx: &mut App, key: &str, text: &str, images: Vec<(String, Vec<u8>)>, steer: bool, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    if handle(cx).is_none() {
        let (key, text, images) = (key.to_string(), text.to_string(), images_base64(images));
        return ask_remote_reply(remote_published().is_some(), |req_id| Remote::Send { key, text, images, steer, req_id: Some(req_id) }, move |reply| done(reply.map(drop)));
    }
    done(sent(send_with_images(cx, key, text, images, steer)))
}

/// Lo que dice `send_with_images`, como resultado para el celular.
fn sent(arrived: bool) -> Result<(), String> {
    if arrived {
        Ok(())
    } else {
        Err(crate::i18n::t("pill.phone.code.notSent").to_string())
    }
}

/// Lo que el celular contestó a una solicitud de la conversación `key`: una decisión
/// (permitir, rechazar, aprobar un plan) o las respuestas de una pregunta.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PhoneReply {
    Decision(atic_sync::Decision),
    Answers(Vec<String>),
}

/// Contesta desde el celular la solicitud `request` de la conversación `key`, como la
/// tarjeta del PC. Error si ya no está (se contestó aquí o se cerró). `done` recibe si se
/// pudo, como en `new_chat_from_phone`.
pub fn reply_from_phone(cx: &mut App, key: &str, request: &str, reply: PhoneReply, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    if handle(cx).is_none() {
        let (key, request) = (key.to_string(), request.to_string());
        return ask_remote_reply(remote_published().is_some(), |req_id| Remote::Reply { key, request, reply, req_id: Some(req_id) }, move |answer| done(answer.map(drop)));
    }
    done(reply_here(cx, key, request, reply))
}

fn reply_here(cx: &mut App, key: &str, request: &str, reply: PhoneReply) -> Result<(), String> {
    let handle = handle(cx).ok_or_else(|| crate::i18n::t("pill.phone.code.closed").to_string())?;
    handle
        .update(cx, |view, _, cx| {
            let chat = view.chats.iter().find(|c| c.key == key).ok_or_else(|| crate::i18n::t("pill.phone.code.gone").to_string())?;
            let permission = chat.permissions.iter().find(|p| p.request_id == request).ok_or_else(|| crate::i18n::t("pill.phone.code.answered").to_string())?;
            let (result, mode) = match reply {
                PhoneReply::Answers(answers) if permission.tool == "AskUserQuestion" => (super::permissions::phone_answers(permission, &answers), None),
                PhoneReply::Answers(_) => return Err(crate::i18n::t("pill.phone.code.answered").into()),
                PhoneReply::Decision(decision) => {
                    super::permissions::phone_decision(permission, decision).ok_or_else(|| crate::i18n::t("pill.phone.code.answered").to_string())?
                }
            };
            let (workspace, own_mode) = (chat.workspace, chat.acp.is_none() && chat.delegation.is_none());
            view.reply_permission(key, request, |_| result, cx);
            // Aprobar un plan lo saca del modo plan, como los botones de su tarjeta.
            if let Some(mode) = mode {
                if own_mode {
                    view.apply_permission_mode(workspace, mode, cx);
                } else {
                    view.fire("setPermissionMode", serde_json::json!({ "key": key, "mode": mode }), cx);
                }
            }
            Ok(())
        })
        .unwrap_or_else(|_| Err(crate::i18n::t("pill.phone.code.closed").into()))
}

/// «Detener» desde el celular: corta el turno en curso de esa conversación.
pub fn interrupt(cx: &mut App, key: &str) -> bool {
    let Some(handle) = handle(cx) else {
        return ask_remote(&Remote::Interrupt { key: key.to_string() });
    };
    handle.update(cx, |view, _, cx| view.interrupt_chat(key, cx)).unwrap_or(false)
}

// --- Atic Code en otro proceso -------------------------------------------------------

/// Lo que publica Atic Code cuando corre en su propio proceso (`Atic Code.app`).
const LINKS_FILE: &str = "code-links.json";
/// Los pedidos para ella: un archivo por pedido.
const REQUESTS_DIR: &str = "code-requests";
/// Sin publicar en este rato, la otra Atic Code se da por cerrada (o colgada).
const LINKS_STALE: Duration = Duration::from_secs(5);
/// Cada cuánto se vuelve a escribir aunque nada cambie: es lo que dice que sigue abierta.
const LINKS_BEAT: Duration = Duration::from_secs(2);
/// Un pedido más viejo que esto ya no se atiende: quedó de una Atic Code que se cerró y
/// no debe salir horas después en la que se abra.
const REQUEST_MAX_AGE: Duration = Duration::from_secs(30);
/// Lo que Atic Code contesta a los pedidos con `req_id`: un archivo por respuesta.
const REPLIES_DIR: &str = "code-replies";
/// Cuánto espera la pill una respuesta. El celular espera 20 s por su chat nuevo.
const REPLY_WAIT: Duration = Duration::from_secs(15);
/// Lo que se espera de más si, vencido el plazo, Atic Code ya había tomado el pedido.
const REPLY_GRACE: Duration = Duration::from_secs(2);
/// Cada cuánto se mira si ya llegó.
const REPLY_POLL: Duration = Duration::from_millis(150);

#[derive(serde::Serialize, serde::Deserialize)]
struct Published {
    pid: u32,
    links: Vec<ChatLink>,
    /// Las partes de las sesiones que la pill pidió en `WATCHED_FILE` (`None` si no es
    /// de esta ventana): lo que escribe un agente ACP no queda en disco.
    #[serde(default)]
    chats: Vec<(String, Option<crate::agents::ChatEntries>)>,
}

/// Las sesiones que el celular mira y la pill le pide a la Atic Code de al lado.
const WATCHED_FILE: &str = "code-watched.json";

/// La pill deja (o quita, sin ninguna) la lista de sesiones que el celular mira.
fn ask_watched(wanted: &[String]) {
    static LAST: Mutex<Option<Vec<String>>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return;
    };
    if last.as_deref() == Some(wanted) {
        return;
    }
    let Some(path) = crate::paths::file(WATCHED_FILE) else {
        return;
    };
    let done = if wanted.is_empty() {
        std::fs::remove_file(&path).is_ok() || !path.exists()
    } else {
        serde_json::to_vec(wanted).is_ok_and(|body| atic_core::write_atomic(&path, &body).is_ok())
    };
    if done {
        *last = Some(wanted.to_vec());
    }
}

/// Lo que la pill pidió mirar (`ask_watched`), para la Atic Code de su propio proceso.
fn asked_watched() -> Vec<String> {
    crate::paths::file(WATCHED_FILE)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Lo que la pill (o el celular, por ella) le pide a la Atic Code de al lado.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Remote {
    /// Imágenes en base64, con su tipo. Con `req_id`, alguien espera saber si se pudo
    /// (el celular): Atic Code lo contesta en `code-replies/<req_id>.json`.
    Send {
        key: String,
        text: String,
        images: Vec<(String, String)>,
        steer: bool,
        #[serde(default)]
        req_id: Option<String>,
    },
    MarkRead { key: String },
    Interrupt { key: String },
    Reply {
        key: String,
        request: String,
        reply: PhoneReply,
        #[serde(default)]
        req_id: Option<String>,
    },
    SetModel {
        key: String,
        model: String,
        effort: Option<String>,
        #[serde(default)]
        req_id: Option<String>,
    },
    SetMode {
        key: String,
        mode: String,
        #[serde(default)]
        req_id: Option<String>,
    },
    Select { key: String },
    /// Un chat nuevo desde el celular (`new_chat_from_phone`): se contesta su clave.
    NewChat { req_id: String, workspace: u64, agent: Option<String>, model: Option<String>, text: String, images: Vec<(String, String)> },
    /// Una conversación guardada que se retoma con un mensaje (`resume_from_phone`).
    Resume { req_id: String, workspace: u64, session: String, title: String, text: String, images: Vec<(String, String)> },
    /// Una operación con nombre (`phone_ops`), con su entrada en JSON. Se contesta el
    /// `OpResult` en JSON, cuando esté: puede tardar más que este pedido.
    Op { req_id: String, op: String, input: String },
}

static LAST_PUBLISHED: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Atic Code en su propio proceso deja sus conversaciones para la pill: si cambiaron, o
/// cada `LINKS_BEAT` para decir que sigue abierta.
pub fn publish_links(cx: &App) {
    if handle(cx).is_none() {
        return;
    }
    let Some(path) = crate::paths::file(LINKS_FILE) else {
        return;
    };
    let asked = asked_watched();
    let chats = if asked.is_empty() { Vec::new() } else { watched_entries(cx, &asked).unwrap_or_default() };
    let published = Published { pid: std::process::id(), links: chat_links(cx), chats };
    let Ok(body) = serde_json::to_string(&published) else {
        return;
    };
    let Ok(mut last) = LAST_PUBLISHED.lock() else {
        return;
    };
    if last.as_ref().is_some_and(|(previous, at)| *previous == body && at.elapsed() < LINKS_BEAT) {
        return;
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        *last = Some((body, Instant::now()));
    }
}

/// Al cerrar Atic Code: sin conversaciones que ofrecer (solo si el archivo es suyo).
pub fn unpublish_links() {
    let Some(path) = crate::paths::file(LINKS_FILE) else {
        return;
    };
    let ours = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Published>(&bytes).ok())
        .is_some_and(|published| published.pid == std::process::id());
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

/// Lo publicado por la otra Atic Code, si está al día.
fn remote_published() -> Option<Published> {
    let path = crate::paths::file(LINKS_FILE)?;
    let age = std::fs::metadata(&path).ok()?.modified().ok()?.elapsed().unwrap_or_default();
    if age > LINKS_STALE {
        return None;
    }
    let published: Published = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    (published.pid != std::process::id()).then_some(published)
}

fn remote_links() -> Vec<ChatLink> {
    remote_published().map(|published| published.links).unwrap_or_default()
}

/// Hay, o está por haber, una Atic Code en otro proceso a quien dejarle un pedido: ya
/// publica sus conversaciones o es su propia app (`Atic Code.app`), que `main.rs` acaba
/// de mandar a abrir y todavía no publica nada.
fn remote_expected() -> bool {
    #[cfg(target_os = "macos")]
    if crate::platform::code_app().is_some() {
        return true;
    }
    remote_published().is_some()
}

/// El nombre de un pedido: los ordena por hora y es su `req_id` (solo números y guiones).
fn request_name() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    format!("{nanos:024}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed))
}

/// Escribe un pedido en `code-requests/` y devuelve su archivo.
fn write_request(name: &str, request: &Remote) -> Option<PathBuf> {
    let dir = crate::paths::file(REQUESTS_DIR)?;
    let body = serde_json::to_vec(request).ok()?;
    let _ = std::fs::create_dir_all(&dir);
    // Se escribe aparte y se renombra: quien lee nunca ve un pedido a medias.
    let tmp = dir.join(format!("{name}.tmp"));
    let path = dir.join(format!("{name}.json"));
    (std::fs::write(&tmp, body).is_ok() && std::fs::rename(&tmp, &path).is_ok()).then_some(path)
}

/// Una operación con nombre del celular, en la ventana de este proceso o en la Atic Code de
/// al lado. `open`: `main.rs` la acaba de mandar a abrir, así que se la espera.
pub fn op_from_phone(cx: &mut App, op: &str, input: String, open: bool, done: OpDone) {
    if handle(cx).is_some() {
        return super::phone_ops::run(cx, op, input, done);
    }
    let expected = if open { remote_expected() } else { remote_published().is_some() };
    if !expected {
        return done(Err(OpError::closed()));
    }
    let op = op.to_string();
    ask_remote_reply(true, |req_id| Remote::Op { req_id, op, input }, move |reply| {
        done(match reply {
            Ok(body) => serde_json::from_str(&body).unwrap_or_else(|error| Err(OpError::failed(error.to_string()))),
            Err(message) => Err(OpError::new("timeout", message)),
        })
    });
}

/// Le deja un pedido a la Atic Code de al lado. `false` si no hay una abierta.
fn ask_remote(request: &Remote) -> bool {
    remote_published().is_some() && write_request(&request_name(), request).is_some()
}

/// Le deja un pedido que se contesta (`build` lo arma con su `req_id`) y espera la
/// respuesta en otro hilo, sin detener la ventana: `done` corre ahí con lo que contestó
/// Atic Code, o enseguida con el error de «Atic Code está cerrada» si no hay a quién
/// pedirle (`open`).
fn ask_remote_reply(open: bool, build: impl FnOnce(String) -> Remote, done: impl FnOnce(Result<String, String>) + Send + 'static) {
    let req_id = request_name();
    let replies = crate::paths::file(REPLIES_DIR).filter(|_| open);
    let request = replies.as_ref().and_then(|_| write_request(&req_id, &build(req_id.clone())));
    let (Some(replies), Some(request)) = (replies, request) else {
        return done(Err(crate::i18n::t("pill.phone.code.closed").to_string()));
    };
    std::thread::spawn(move || done(wait_reply(&replies, &req_id, &request)));
}

/// Espera la respuesta al pedido `req_id` (su archivo es `request`) hasta `REPLY_WAIT`.
fn wait_reply(replies: &Path, req_id: &str, request: &Path) -> Result<String, String> {
    wait_reply_for(replies, req_id, request, REPLY_WAIT, REPLY_GRACE, REPLY_POLL)
}

/// Lo mismo con plazos a medida, para probarlo sin esperar de verdad.
fn wait_reply_for(replies: &Path, req_id: &str, request: &Path, wait: Duration, grace: Duration, poll: Duration) -> Result<String, String> {
    let started = Instant::now();
    loop {
        if let Some(reply) = take_reply(replies, req_id) {
            return reply;
        }
        let waited = started.elapsed();
        if waited >= wait {
            // El pedido se retira: no debe salir después de decirle al celular que falló.
            // Si sigue ahí, nadie lo tomó (Atic Code no abrió); si no, lo están
            // atendiendo y se espera un momento más.
            if std::fs::remove_file(request).is_ok() {
                return Err(crate::i18n::t("pill.phone.code.closed").to_string());
            }
            if waited >= wait + grace {
                return Err(crate::i18n::t("pill.phone.code.timeout").to_string());
            }
        }
        std::thread::sleep(poll);
    }
}

/// El archivo de la respuesta a `req_id`. `None` si el id no sirve de nombre de archivo:
/// lo pone la pill, pero llega en un pedido que cualquiera pudo dejar en la carpeta.
fn reply_path(dir: &Path, req_id: &str) -> Option<PathBuf> {
    let safe = !req_id.is_empty() && req_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    safe.then(|| dir.join(format!("{req_id}.json")))
}

/// Atic Code deja lo que contestó al pedido `req_id` y bota las respuestas que ya nadie
/// espera.
fn write_reply(dir: &Path, req_id: &str, reply: &Result<String, String>) {
    prune_replies(dir, REQUEST_MAX_AGE);
    let Some(path) = reply_path(dir, req_id) else {
        tracing::warn!(%req_id, "atic code: pedido de la pill con un id que no sirve; queda sin respuesta");
        return;
    };
    let written = serde_json::to_vec(reply).map_err(|error| error.to_string()).and_then(|body| atic_core::write_atomic(&path, &body).map_err(|error| error.to_string()));
    if let Err(error) = written {
        tracing::warn!(%error, "atic code: no se pudo dejar la respuesta para la pill");
    }
}

/// La pill toma (lee y borra) la respuesta al pedido `req_id`, si ya está.
fn take_reply(dir: &Path, req_id: &str) -> Option<Result<String, String>> {
    let path = reply_path(dir, req_id)?;
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_slice(&bytes).ok()
}

/// Bota las respuestas más viejas que `max_age`: la pill ya no las espera.
fn prune_replies(dir: &Path, max_age: Duration) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for path in read.flatten().map(|entry| entry.path()) {
        let old = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok()).and_then(|at| at.elapsed().ok()).is_some_and(|age| age > max_age);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// La pill pide abrir una conversación en la Atic Code de al lado (`Atic Code.app`).
pub fn select_remote(key: &str) -> bool {
    ask_remote(&Remote::Select { key: key.to_string() })
}

/// Atic Code atiende, en orden, lo que le pidió la pill.
pub fn take_remote_requests(cx: &mut App) {
    if handle(cx).is_none() {
        return;
    }
    let Some(dir) = crate::paths::file(REQUESTS_DIR) else {
        return;
    };
    let Ok(read) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = read.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == "json")).collect();
    files.sort();
    for path in files {
        let fresh = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok()).and_then(|at| at.elapsed().ok()).is_some_and(|age| age <= REQUEST_MAX_AGE);
        let request = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Remote>(&bytes).ok());
        // Lo atiende solo quien logra retirarlo: la pill retira el suyo cuando deja de
        // esperar la respuesta (`wait_reply`).
        if std::fs::remove_file(&path).is_err() {
            continue;
        }
        match request {
            Some(request) if fresh => run_remote(request, cx),
            Some(request) => tracing::info!(?request, "atic code: pedido de la pill demasiado viejo, se descarta"),
            None => tracing::warn!(path = %path.display(), "atic code: pedido de la pill ilegible"),
        }
    }
}

fn run_remote(request: Remote, cx: &mut App) {
    if let Remote::Op { req_id, op, input } = request {
        let done = move |result: OpResult| {
            if let Some(dir) = crate::paths::file(REPLIES_DIR) {
                write_reply(&dir, &req_id, &serde_json::to_string(&result).map_err(|error| error.to_string()));
            }
        };
        return super::phone_ops::run(cx, &op, input, Box::new(done));
    }
    // Lo que no vuelve con nada es `Ok` con un texto vacío.
    let plain = |result: Result<(), String>| result.map(|_| String::new());
    let (what, req_id, result) = match request {
        Remote::Send { key, text, images, steer, req_id } => ("mandar el mensaje", req_id, plain(sent(send_with_images(cx, &key, &text, images_bytes(images), steer)))),
        Remote::MarkRead { key } => return mark_read(cx, &key),
        Remote::Interrupt { key } => {
            interrupt(cx, &key);
            return;
        }
        Remote::Reply { key, request, reply, req_id } => ("contestar la solicitud", req_id, plain(reply_here(cx, &key, &request, reply))),
        Remote::SetModel { key, model, effort, req_id } => ("cambiar el modelo", req_id, plain(set_model_here(cx, &key, &model, effort.as_deref()))),
        Remote::SetMode { key, mode, req_id } => ("cambiar el modo", req_id, plain(set_mode_here(cx, &key, &mode))),
        Remote::Select { key } => {
            if let Some(handle) = handle(cx) {
                let _ = handle.update(cx, |view, window, cx| {
                    crate::win::bring_to_front(window);
                    view.select_chat(key, window, cx);
                });
            }
            return;
        }
        Remote::NewChat { req_id, workspace, agent, model, text, images } => {
            ("crear el chat", Some(req_id), new_chat_here(cx, workspace, agent.as_deref(), model, &text, images_bytes(images)))
        }
        Remote::Resume { req_id, workspace, session, title, text, images } => {
            ("retomar la conversación", Some(req_id), plain(resume_here(cx, workspace, session, title, text, images_bytes(images))))
        }
        // Se atiende arriba: contesta después.
        Remote::Op { .. } => return,
    };
    if let Err(error) = &result {
        tracing::warn!(pedido = what, %error, "atic code: no se pudo hacer lo que pidió la pill");
    }
    // Quien pidió con `req_id` espera saber qué pasó (`ask_remote_reply`).
    if let (Some(req_id), Some(dir)) = (req_id, crate::paths::file(REPLIES_DIR)) {
        write_reply(&dir, &req_id, &result);
    }
}
impl CodeView {
    /// La conversación que tiene la sesión `session` (o la que la sigue tras un traspaso).
    pub(super) fn chat_of_session(&self, session: &str) -> Option<&Chat> {
        let followed = followed_session(session);
        self.chats
            .iter()
            .find(|chat| [chat.session_id.as_deref(), chat.acp_session.as_deref()].into_iter().flatten().any(|s| s == followed.as_str()))
    }

    /// La ↗ de una sesión de Claude en el notch: se retoma aquí y no en una consola.
    /// Va al espacio que arranca en esa carpeta (la sesión se busca por la carpeta
    /// donde corrió) o crea uno con ella.
    pub(crate) fn resume_session(&mut self, session: String, cwd: PathBuf, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let found = self
            .workspaces
            .list()
            .iter()
            .find(|w| w.main().is_some_and(|main| same(main, &cwd)))
            .map(|w| w.id);
        let workspace = found.unwrap_or_else(|| self.workspaces.create(vec![cwd]));
        self.select_workspace(workspace, cx);
        let info = super::SessionInfo { session_id: session, title, modified: None, branch: None, agent: None };
        self.open_session(workspace, info, window, cx);
    }

    /// Una sesión nueva lista para escribir (desde el lanzador): en ese
    /// espacio, en el activo o, sin ninguno, un chat suelto.
    pub(crate) fn start_session(&mut self, workspace: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = workspace
            .filter(|id| self.workspaces.get(*id).is_some())
            .or_else(|| self.workspaces.active().map(|w| w.id));
        match workspace {
            Some(id) => {
                self.page = super::Page::Chat;
                self.new_chat(id, window, cx);
            }
            None => self.new_loose_chat(window, cx),
        }
    }

    /// El modo y el esfuerzo de una conversación, para el celular: el modo de permisos de
    /// Claude (el de su delegación, si es un subagente) o el del agente ACP.
    fn mode_and_effort(&self, chat: &Chat) -> (Option<String>, Option<String>) {
        let config = self.configs.get(chat.workspace);
        let mode = match chat.acp {
            Some(_) => chat.acp_cfg.mode.clone(),
            None => Some(chat.delegation.as_ref().and_then(|d| d.permission_mode.clone()).unwrap_or_else(|| config.permission_mode.clone())),
        };
        let effort = chat.acp.is_none().then(|| chat.chosen_effort(&config)).filter(|e| !e.is_empty());
        (mode.filter(|m| !m.is_empty()), effort)
    }

    /// Cambia el modo de permisos de Claude (uno para todos los proyectos) y lo aplica a
    /// las conversaciones abiertas, como `update_config` al cambiarlo en el PC.
    fn apply_permission_mode(&mut self, workspace: u64, mode: &str, cx: &mut Context<Self>) {
        // Elegir un modo termina el «Permitir todo» que tenga alguna conversación.
        self.end_allow_all(None, cx);
        let before = self.configs.get(workspace);
        if before.permission_mode == mode {
            return;
        }
        let mut after = before;
        after.permission_mode = mode.to_string();
        self.configs.set(workspace, after);
        let live: Vec<String> = self.chats.iter().filter(|c| c.live && c.acp.is_none() && c.delegation.is_none()).map(|c| c.key.clone()).collect();
        for key in live {
            self.fire("setPermissionMode", serde_json::json!({ "key": key, "mode": mode }), cx);
        }
        // A los subagentes el cambio solo les baja el modo, como en `update_config`.
        self.cap_children(mode, cx);
        cx.notify();
    }

    /// Un mensaje que no viene de la caja. `None`: esa conversación no está.
    pub(super) fn send_from_outside(
        &mut self,
        key: &str,
        text: String,
        images: Vec<serde_json::Value>,
        thumbs: Vec<std::sync::Arc<gpui::Image>>,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> Option<Outside> {
        let turn_known = self.acp.codex_turn(key).is_some();
        let chat = self.chats.iter_mut().find(|c| c.key == key)?;
        chat.unread = false;
        // «Dirigir» desde el celular entra en el turno en curso, como Alt+Enter; un agente ACP
        // sin entrada a mitad de turno lo detiene y manda el mensaje al llegar el resultado,
        // y donde no se puede (Codex sin turno dirigible), queda en la cola.
        let mode = if chat.busy && steer { chat.steer_mode(turn_known) } else { super::chat::SteerMode::None };
        let outcome = if !chat.busy {
            self.dispatch_message(key.to_string(), text, images, thumbs, cx);
            Outside::Sent
        } else {
            match mode {
                super::chat::SteerMode::Native if chat.acp == Some("codex") => {
                    self.dispatch_steer(key.to_string(), text, images, thumbs, cx);
                    Outside::Steered
                }
                super::chat::SteerMode::Native => {
                    self.dispatch_message(key.to_string(), text, images, thumbs, cx);
                    Outside::Steered
                }
                super::chat::SteerMode::CancelResend => {
                    chat.cancel_and_resend(text, images, thumbs);
                    self.fire("interrupt", serde_json::json!({ "key": key }), cx);
                    Outside::Steered
                }
                super::chat::SteerMode::None => Outside::Queued(chat.enqueue(text, images, thumbs)),
            }
        };
        cx.notify();
        Some(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn chat(key: &str, session: Option<&str>, acp: Option<&str>) -> Chat {
        let mut chat = Chat::new(key.into(), 1, PathBuf::from("."));
        chat.session_id = session.map(str::to_string);
        chat.acp_session = acp.map(str::to_string);
        chat
    }

    #[test]
    fn la_sesion_lleva_a_su_conversacion() {
        let chats = [
            chat("c1", Some("aaa"), None),
            chat("c2", None, None),
            chat("c3", Some(""), Some("thread-9")),
        ];
        let links = links_of(&chats, Some("c1"), true);
        assert_eq!(links.len(), 2);
        let found = link_for(&links, "aaa").unwrap();
        assert_eq!((found.key.as_str(), found.in_view), ("c1", true));
        // La sesión del agente ACP también enlaza; la vacía, no.
        assert_eq!(link_for(&links, "thread-9").map(|l| l.key.as_str()), Some("c3"));
        assert!(link_for(&links, "").is_none());
        // Una sesión de una terminal cualquiera no es de Atic Code.
        assert!(link_for(&links, "bbb").is_none());
    }

    #[test]
    fn la_sesion_de_sondeo_no_se_publica() {
        let chats = [chat(super::super::PROBE, Some("probe-1"), None), chat("c1", Some("aaa"), None)];
        let links = links_of(&chats, Some("c1"), true);
        assert_eq!(links.iter().map(|l| l.key.as_str()).collect::<Vec<_>>(), vec!["c1"]);
        assert!(link_for(&links, "probe-1").is_none());
    }

    #[test]
    fn la_actividad_va_solo_con_un_turno_en_curso() {
        let mut busy = chat("c1", Some("aaa"), None);
        busy.busy = true;
        let links = links_of(&[busy, chat("c2", Some("bbb"), None)], None, false);
        assert_eq!(link_for(&links, "aaa").and_then(|l| l.activity.as_deref()), Some(crate::i18n::t("pill.activity.thinking")));
        assert!(link_for(&links, "bbb").unwrap().activity.is_none());
        // Un `code-links.json` de antes, sin `activity`, se sigue leyendo.
        let mut old = serde_json::to_value(&links[0]).unwrap();
        old.as_object_mut().unwrap().remove("activity");
        let read: ChatLink = serde_json::from_value(old).unwrap();
        assert!(read.activity.is_none());
    }

    #[test]
    fn los_comandos_del_celular_unen_sesion_y_skills_sin_repetir() {
        let pair = |name: &str, description: &str| (name.to_string(), description.to_string());
        let session = [pair("review", ""), pair("/compact", "Compacta el contexto"), pair("zeta", "")];
        let skills = vec![pair("impeccable", "Diseña interfaces"), pair("Review", "Revisa el diff"), pair("compact", "otra descripción")];
        let commands = merge_commands(&session, skills);
        let shown: Vec<(&str, &str)> = commands.iter().map(|c| (c.name.as_str(), c.description.as_str())).collect();
        // Sin repetidos ni barra, por orden alfabético; gana la sesión y su descripción
        // vacía toma la de la skill.
        assert_eq!(shown, vec![("compact", "Compacta el contexto"), ("impeccable", "Diseña interfaces"), ("review", "Revisa el diff"), ("zeta", "")]);
        assert!(merge_commands(&[], Vec::new()).is_empty());
    }

    #[test]
    fn los_comandos_de_la_sesion_se_publican_y_un_archivo_viejo_se_lee() {
        let mut acp = chat("c1", None, Some("thread-1"));
        acp.acp = Some("opencode");
        acp.acp_cfg.commands = vec![("init".into(), "Crea AGENTS.md".into())];
        let claude = chat("c2", Some("aaa"), None);
        let links = links_of(&[acp, claude], None, false);
        // Los de un agente ACP van en su conversación; los de Claude los pone `chat_links`.
        assert_eq!(link_for(&links, "thread-1").unwrap().commands, vec![("init".to_string(), "Crea AGENTS.md".to_string())]);
        assert!(link_for(&links, "aaa").unwrap().commands.is_empty());
        // Vacíos no se escriben, y un `code-links.json` de antes (sin `commands`) se lee.
        let mut old = serde_json::to_value(link_for(&links, "aaa").unwrap()).unwrap();
        assert!(old.get("commands").is_none());
        old.as_object_mut().unwrap().remove("activity");
        let read: ChatLink = serde_json::from_value(old).unwrap();
        assert!(read.commands.is_empty());
    }

    #[test]
    fn los_modos_de_claude_se_traducen_a_los_del_agente() {
        let modes = |ids: &[&str]| ids.iter().map(|id| (id.to_string(), id.to_string(), String::new())).collect::<Vec<_>>();
        let opencode = modes(&["build", "plan"]);
        let codex = modes(&["read-only", "auto", "full-access"]);
        let gemini = modes(&["default", "autoEdit", "yolo"]);
        // El id tal cual, si el agente lo tiene.
        assert_eq!(acp_mode_for("build", &opencode).as_deref(), Some("build"));
        assert_eq!(acp_mode_for("plan", &opencode).as_deref(), Some("plan"));
        assert_eq!(acp_mode_for("default", &opencode).as_deref(), Some("build"));
        assert_eq!(acp_mode_for("plan", &codex).as_deref(), Some("read-only"));
        assert_eq!(acp_mode_for("default", &codex).as_deref(), Some("auto"));
        assert_eq!(acp_mode_for("bypassPermissions", &codex).as_deref(), Some("full-access"));
        assert_eq!(acp_mode_for("acceptEdits", &gemini).as_deref(), Some("autoEdit"));
        assert_eq!(acp_mode_for("bypassPermissions", &gemini).as_deref(), Some("yolo"));
        // Sin uno parecido (o sin modos), no se inventa.
        assert_eq!(acp_mode_for("acceptEdits", &opencode), None);
        assert_eq!(acp_mode_for("plan", &[]), None);
        assert_eq!(acp_mode_for("otro", &codex), None);
    }

    #[test]
    fn a_la_vista_solo_con_la_ventana_al_frente() {
        let chats = [chat("c1", Some("aaa"), None), chat("c2", Some("bbb"), None)];
        let behind = links_of(&chats, Some("c1"), false);
        assert!(behind.iter().all(|l| !l.in_view));
        let front = links_of(&chats, Some("c1"), true);
        assert!(link_for(&front, "aaa").unwrap().in_view);
        assert!(!link_for(&front, "bbb").unwrap().in_view);
    }

    fn hijo(key: &str, session: &str, parent: &str, root: &str) -> Chat {
        let mut chat = Chat::new(key.into(), 1, PathBuf::from("."));
        chat.session_id = Some(session.into());
        chat.delegation = Some(crate::code::delegate::Delegation {
            parent: parent.into(),
            parent_session: None,
            root: root.into(),
            depth: 1,
            role: Some("review".into()),
            backend: "claude".into(),
            account: None,
            permission_mode: None,
            external: false,
            started: std::time::Instant::now(),
            wake: true,
            waiters: Vec::new(),
            last: None,
            owns: Vec::new(),
            worktree: None,
            hold: None,
            turn: 0,
            gate: Default::default(),
        });
        chat
    }

    #[test]
    fn el_hijo_solo_avisa_sin_padre_con_fallo_o_con_permiso() {
        // Sin delegación, como siempre.
        assert!(should_notify_child(false, true, false, false));
        assert!(should_notify_child(false, false, false, false));
        // Con el padre vivo, el orquestador ya recibe el resultado: nada.
        assert!(!should_notify_child(true, true, false, false));
        // Falló o pide atención: sí, aunque el padre viva.
        assert!(should_notify_child(true, true, true, false));
        assert!(should_notify_child(true, true, false, true));
        // Sin padre que lo reciba (se cerró), sí avisa.
        assert!(should_notify_child(true, false, false, false));
    }

    #[test]
    fn la_bandeja_salta_al_hijo_con_padre_vivo() {
        let chats = [chat("p", Some("sp"), None), hijo("h", "sh", "p", "p")];
        let links = links_of(&chats, Some("otra"), true);
        let link = link_for(&links, "sh").unwrap();
        assert!(link.subagent);
        assert!(!notifies(link, &links));
        // El padre se cerró: su sesión ya no enlaza y el hijo sí avisa.
        let links = links_of(&[hijo("h", "sh", "p", "p")], Some("otra"), true);
        let link = link_for(&links, "sh").unwrap();
        assert!(notifies(link, &links));
        // Con un permiso esperando, avisa aunque el padre viva.
        let mut links = links_of(&[chat("p", Some("sp"), None), hijo("h", "sh", "p", "p")], Some("otra"), true);
        let link = link_for(&links, "sh").unwrap().clone();
        assert!(!notifies(&link, &links));
        links.iter_mut().find(|l| l.session == "sh").unwrap().permission = Some(PhoneAsk {
            id: "r1".into(),
            tool: "Bash".into(),
            detail: None,
            can_always: false,
            questions: Vec::new(),
        });
        assert!(notifies(link_for(&links, "sh").unwrap(), &links));
    }

    #[test]
    fn ver_al_padre_cuenta_como_ver_al_hijo() {
        let chats = [chat("p", Some("sp"), None), hijo("h", "sh", "p", "r")];
        // Mirando al padre: el hijo se da por visto (su resultado está delante).
        let links = links_of(&chats, Some("p"), true);
        let link = link_for(&links, "sh").unwrap();
        assert!(!link.in_view);
        assert!(viewing_root(link, &links));
        assert!(turn_seen(&chats[1], Some("p")));
        // En otra conversación no se mira ni se da por visto.
        let links = links_of(&chats, Some("otra"), true);
        let link = link_for(&links, "sh").unwrap();
        assert!(!viewing_root(link, &links));
        assert!(!turn_seen(&chats[1], Some("otra")));
        assert!(!turn_seen(&chats[1], None));
        // La raíz de la cadena también cuenta (el nieto ve a la abuela).
        assert!(turn_seen(&chats[1], Some("r")));
        // Sin delegación, solo la conversación misma.
        assert!(turn_seen(&chats[0], Some("p")));
        assert!(!turn_seen(&chats[0], Some("h")));
    }

    #[test]
    fn ver_a_la_raiz_cuenta_para_el_nieto() {
        let chats = [chat("r", Some("sr"), None), hijo("m", "sm", "r", "r"), hijo("g", "sg", "m", "r")];
        // Mirando a la raíz: el nieto se da por visto aunque el medio no se mire.
        let links = links_of(&chats, Some("r"), true);
        let nieto = link_for(&links, "sg").unwrap();
        assert!(!nieto.in_view);
        assert!(viewing_root(nieto, &links));
        assert!(turn_seen(&chats[2], Some("r")));
        // Mirando al medio también cuenta; en otra, no.
        let links = links_of(&chats, Some("m"), true);
        assert!(viewing_root(link_for(&links, "sg").unwrap(), &links));
        let links = links_of(&chats, Some("otra"), true);
        assert!(!viewing_root(link_for(&links, "sg").unwrap(), &links));
    }

    #[test]
    fn el_celular_ve_las_abiertas_y_las_guardadas_sin_repetir() {
        let mut open = chat("c1", Some("aaa"), None);
        open.title = "Abierta".into();
        open.busy = true;
        let other = Chat::new("c2".into(), 2, PathBuf::from("."));
        let saved = |id: &str, modified: f64| super::super::SessionInfo { session_id: id.into(), title: format!("Guardada {id}"), modified: Some(modified), branch: Some("dev".into()), agent: None };
        // `aaa` está abierta y guardada: una sola vez, con la fecha guardada (segundos a ms).
        let sessions = sessions_of(&[open, other], &[saved("aaa", 1_700_000_000.0), saved("bbb", 1_800_000_000_000.0)], 1);
        let ids: Vec<_> = sessions.iter().map(|s| (s.id.as_str(), s.open, s.updated_ms)).collect();
        assert_eq!(ids, vec![("bbb", false, Some(1_800_000_000_000)), ("aaa", true, Some(1_700_000_000_000))]);
        assert_eq!((sessions[1].title.as_str(), sessions[1].busy), ("Abierta", true));

        let superseded = std::collections::HashSet::from(["bbb".to_string()]);
        let filtered = sessions_of_filtered(&[], &[saved("aaa", 10.0), saved("bbb", 20.0)], 1, &superseded);
        assert_eq!(filtered.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["aaa"]);
    }

    #[test]
    fn la_pill_lee_lo_que_publica_atic_code_aparte() {
        let mut chats = [chat("c1", Some("aaa"), None), hijo("h", "sh", "c1", "c1")];
        chats[1].acp = Some("opencode");
        let mut links = links_of(&chats, Some("c1"), true);
        assert_eq!(links[1].acp.as_deref(), Some("opencode"));
        links[1].permission = Some(PhoneAsk {
            id: "r1".into(),
            tool: "Bash".into(),
            detail: Some("ls".into()),
            can_always: false,
            questions: Vec::new(),
        });
        let body = serde_json::to_string(&Published { pid: 7, links: links.clone(), chats: Vec::new() }).unwrap();
        let read: Published = serde_json::from_str(&body).unwrap();
        assert_eq!(read.links, links);
    }

    #[test]
    fn los_pedidos_a_atic_code_aparte_se_leen_como_se_escriben() {
        let requests = [
            Remote::Send { key: "c1".into(), text: "hola".into(), images: vec![("image/png".into(), "AAAA".into())], steer: true, req_id: None },
            Remote::Send { key: "c1".into(), text: "hola".into(), images: Vec::new(), steer: false, req_id: Some("p1".into()) },
            Remote::MarkRead { key: "c1".into() },
            Remote::Interrupt { key: "c1".into() },
            Remote::Reply { key: "c1".into(), request: "r1".into(), reply: PhoneReply::Answers(vec!["Sí".into()]), req_id: Some("p2".into()) },
            Remote::Reply { key: "c1".into(), request: "r2".into(), reply: PhoneReply::Decision(atic_sync::Decision::Allow), req_id: None },
            Remote::SetModel { key: "c1".into(), model: "opus".into(), effort: Some("high".into()), req_id: Some("p3".into()) },
            Remote::SetMode { key: "c1".into(), mode: "plan".into(), req_id: Some("p4".into()) },
            Remote::Select { key: "c1".into() },
            Remote::NewChat {
                req_id: "p5".into(),
                workspace: 7,
                agent: Some("opencode".into()),
                model: None,
                text: "Arregla el login".into(),
                images: vec![("image/png".into(), "AAAA".into())],
            },
            Remote::Resume { req_id: "p6".into(), workspace: 7, session: "aaa".into(), title: "Login".into(), text: "sigue".into(), images: Vec::new() },
        ];
        for request in requests {
            let body = serde_json::to_vec(&request).unwrap();
            assert_eq!(serde_json::from_slice::<Remote>(&body).unwrap(), request);
        }
    }

    #[test]
    fn un_pedido_sin_req_id_se_lee_como_antes() {
        let old = r#"{"kind":"setMode","key":"c1","mode":"plan"}"#;
        assert_eq!(serde_json::from_str::<Remote>(old).unwrap(), Remote::SetMode { key: "c1".into(), mode: "plan".into(), req_id: None });
        let new_chat = r#"{"kind":"newChat","req_id":"p1","workspace":3,"agent":null,"model":"opus","text":"hola","images":[]}"#;
        assert_eq!(
            serde_json::from_str::<Remote>(new_chat).unwrap(),
            Remote::NewChat { req_id: "p1".into(), workspace: 3, agent: None, model: Some("opus".into()), text: "hola".into(), images: Vec::new() }
        );
    }

    #[test]
    fn la_respuesta_de_atic_code_se_toma_una_sola_vez() {
        let dir = std::env::temp_dir().join(format!("atic-replies-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Todavía no contesta (ni existe la carpeta).
        assert_eq!(take_reply(&dir, "p1"), None);

        write_reply(&dir, "p1", &Ok("c7".to_string()));
        write_reply(&dir, "p2", &Err("Ese proyecto ya no está en Atic Code.".to_string()));
        assert_eq!(take_reply(&dir, "p1"), Some(Ok("c7".to_string())));
        assert_eq!(take_reply(&dir, "p1"), None);
        assert_eq!(take_reply(&dir, "p2"), Some(Err("Ese proyecto ya no está en Atic Code.".to_string())));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        // Un id que no sirve de nombre de archivo no escribe ni lee nada fuera de la carpeta.
        write_reply(&dir, "../fuera", &Ok(String::new()));
        assert_eq!(reply_path(&dir, "../fuera"), None);
        assert_eq!(reply_path(&dir, ""), None);
        assert!(!dir.parent().unwrap().join("fuera.json").exists());
        assert_eq!(reply_path(&dir, &request_name()).and_then(|path| path.parent().map(Path::to_path_buf)), Some(dir.clone()));

        // Una respuesta ilegible se bota: la pill sigue esperando hasta su plazo.
        std::fs::write(dir.join("p3.json"), b"{").unwrap();
        assert_eq!(take_reply(&dir, "p3"), None);
        assert!(!dir.join("p3.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn las_respuestas_que_nadie_espera_se_botan() {
        let dir = std::env::temp_dir().join(format!("atic-replies-viejas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_reply(&dir, "vieja", &Ok("c1".to_string()));
        let old = SystemTime::now() - REQUEST_MAX_AGE * 2;
        std::fs::File::options().write(true).open(dir.join("vieja.json")).unwrap().set_modified(old).unwrap();
        // Al dejar otra respuesta se va la vieja.
        write_reply(&dir, "nueva", &Ok("c2".to_string()));
        assert_eq!(take_reply(&dir, "vieja"), None);
        assert_eq!(take_reply(&dir, "nueva"), Some(Ok("c2".to_string())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn la_espera_de_la_respuesta_se_resuelve_como_corresponde() {
        let root = std::env::temp_dir().join(format!("atic-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Pedidos y respuestas viven en carpetas distintas (`code-requests/` y
        // `code-replies/`), aunque compartan el nombre del pedido.
        let dir = root.join("replies");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::create_dir_all(root.join("requests"));
        let request = root.join("requests").join("p1.json");
        let (ms, poll) = (Duration::from_millis(60), Duration::from_millis(5));

        // La respuesta ya llegó: sale al tiro con lo que contestó Atic Code.
        write_reply(&dir, "p1", &Ok("c7".to_string()));
        std::fs::write(&request, b"{}").unwrap();
        assert_eq!(wait_reply_for(&dir, "p1", &request, ms, ms, poll), Ok("c7".to_string()));

        // Nadie tomó el pedido: se retira al vencer el plazo y se dice que estaba cerrada.
        assert_eq!(wait_reply_for(&dir, "p2", &request, ms, ms, poll), Err(crate::i18n::t("pill.phone.code.closed").to_string()));
        assert!(!request.exists(), "el pedido que no se atendió se retira");

        // Lo tomaron pero no contestan dentro de la gracia: es un plazo vencido.
        assert_eq!(
            wait_reply_for(&dir, "p3", &request, ms, Duration::from_millis(40), poll),
            Err(crate::i18n::t("pill.phone.code.timeout").to_string())
        );

        // Lo tomaron y la respuesta llega dentro de la gracia: vale.
        let (dir2, req2) = (dir.clone(), dir.join("p4.json"));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(90));
            write_reply(&dir2, "p4", &Ok("c9".to_string()));
        });
        assert_eq!(wait_reply_for(&dir, "p4", &req2, ms, Duration::from_millis(250), poll), Ok("c9".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn las_imagenes_del_pedido_vuelven_en_bytes() {
        let images = vec![("image/png".to_string(), vec![1u8, 2, 3]), ("image/jpeg".to_string(), Vec::new())];
        assert_eq!(images_bytes(images_base64(images.clone())), images);
        assert_eq!(images_bytes(vec![("image/png".into(), "no-es-base64".into())]), Vec::new());
    }

    #[test]
    fn la_carpeta_de_claude_cambia_lo_que_no_es_letra_por_guion() {
        assert_eq!(claude_folder(std::path::Path::new(r"C:\Users\Lenovo\Documents\atic")), "C--Users-Lenovo-Documents-atic");
        assert_eq!(claude_folder(std::path::Path::new("/home/a/mi_repo.v2")), "-home-a-mi-repo-v2");
    }

    #[test]
    fn el_titulo_guardado_prefiere_el_puesto_a_mano_y_salta_los_comandos() {
        let dir = std::env::temp_dir().join(format!("atic-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s1.jsonl");
        let lines = [
            r#"{"type":"user","isMeta":true,"message":{"content":"Caveat: nada"}}"#,
            r#"{"type":"user","gitBranch":"dev","message":{"content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"Arregla el login\ncon detalle"}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(saved_title(&path), Some(("Arregla el login".to_string(), Some("dev".to_string()))));
        std::fs::write(&path, format!("{}\n{}", lines.join("\n"), r#"{"type":"custom-title","customTitle":"Login"}"#)).unwrap();
        assert_eq!(saved_title(&path).map(|t| t.0), Some("Login".to_string()));
        std::fs::write(&path, lines[..2].join("\n")).unwrap();
        assert_eq!(saved_title(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
