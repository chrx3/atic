//! Agentes como notch: arriba lo que está en curso, abajo abrir uno nuevo.
//!
//! **En curso** sale de los mismos archivos que vigila Atic
//! (`agents/watch_claude.rs`, `watch_codex.rs`): el JSONL vivo de Claude Code
//! (`~/.claude/projects/*/*.jsonl`) y los rollouts de Codex
//! (`~/.codex/sessions/AAAA/MM/DD/rollout-*.jsonl`). Un prompt abre trabajo y
//! el fin de turno lo cierra con su última línea como vista previa. Las mismas
//! reglas: solo archivos tocados en los últimos 15 min, y lo listo desaparece
//! a los 30 min. OpenCode (su SQLite) y Cursor (sus procesos) salen de
//! `atic_agents`, igual que en Atic.
//!
//! Clic en una fila trae al frente la terminal del agente si se puede saber
//! cuál es sin adivinar (como `focus.rs` de Atic: el JSONL no trae pid). Con
//! varias ventanas posibles no elige: lo dice, y la flecha de la fila lo
//! reanuda en una terminal nueva. Una sesión que vive en Atic Code (su id es
//! el de una conversación, `code::link`) no tiene terminal: el clic y «Ver»
//! abren esa conversación, «Aceptar» la deja leída y el mensaje rápido le llega.
//!
//! **Nuevo** es el `AgentLauncher` de Atic: el agente y la carpeta. Se abre
//! como consola en el espacio (`space`), igual que «↗» al reanudar.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    actions, div, img, prelude::*, px, rgb, svg, AnyElement, App, ClickEvent, Context, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, Hsla, KeyBinding,
    MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, SharedString,
    StyledImage, Window,
};
use serde_json::Value;

use crate::clipboard::MarkGapExt;
use crate::hover::{pin_button, HoverExt};
use crate::theme::SmallText;
use crate::clipboard::{BAND_H, PANEL_H};
use crate::text_input::TextInput;
use crate::tray;

const SIDE_PAD: f32 = 8.0;
const HEADER_H: f32 = 24.0;
const ROW_H: f32 = 44.0;
const EMPTY_H: f32 = 44.0;
const FOOTER_H: f32 = 26.0;
/// El pie con Computadores: el aviso de escape va en dos renglones fijos.
const COMPUTERS_FOOTER_H: f32 = 38.0;
/// Filas de «En curso» antes de cortar: el notch no debe tapar media pantalla.
/// Filas de «Por revisar» antes de cortar; las demás se cuentan.
const MAX_INBOX_ROWS: usize = 4;
const MORE_H: f32 = 22.0;
/// Una miniatura de «Recibido del celular».
/// Siete fichas con su hueco de 6 px llenan el ancho del panel (440) entre los
/// 16 px de cada lado: 7 × 53 + 6 × 6 = 407. Con 56 se pasaban 20 px y la
/// última quedaba cortada en la orilla.
const RECEIVED_TILE: f32 = 53.0;
const RECEIVED_H: f32 = HEADER_H + RECEIVED_TILE + 6.0;
/// Lo que hay que mover el mouse con el botón apretado para que sea arrastre.
const DRAG_THRESHOLD: f32 = 6.0;
/// Lo más alto que llega el notch con Agentes.
const MAX_HEIGHT: f32 = PANEL_H + 60.0;
/// El mini reproductor del pie, y el aire sobre él.
const PLAYER_H: f32 = 44.0;
const PLAYER_GAP: f32 = 6.0;
/// El aire sobre la tarjeta para contestar.
const COMPOSER_GAP: f32 = 4.0;
/// La tarjeta para contestar un mensaje del celular, arriba del panel.
const REPLY_H: f32 = 132.0;
const REFRESH_EVERY: Duration = Duration::from_millis(1000);
/// Lo que suena el celular al buscarlo: después vuelve solo a «Buscar».
const RING_FOR: Duration = Duration::from_secs(60);

const LIVE_WINDOW_SECS: i64 = 15 * 60;
const DISAPPEAR_SECS: i64 = 30 * 60;
const FIRST_READ_TAIL: u64 = 256 * 1024;
/// Lo que se lee del principio de un rollout buscando `session_meta`: esa
/// línea trae las instrucciones base enteras.
const HEAD_PEEK: u64 = 1024 * 1024;
const PREVIEW_MAX: usize = 120;
const DETAIL_MAX: usize = 40;

/// Un agente de consola. Mismo catálogo y orden que `agentCatalog.ts`.
pub struct Agent {
    pub cli: &'static str,
    pub name: &'static str,
    pub(crate) logo: &'static str,
    /// El ejecutable que corre la TUI, para encontrar su ventana.
    exe: &'static str,
    /// Cómo se instala: una línea de PowerShell en Windows y de shell en
    /// macOS (las mismas de Atic, `agentCatalog.ts`).
    pub(crate) install: &'static str,
    /// Cómo se retoma una sesión por su id.
    resume: Option<&'static str>,
}

/// Lo de Windows o lo de macOS.
const fn os(windows: &'static str, macos: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        macos
    } else {
        windows
    }
}

pub const AGENTS: [Agent; 6] = [
    Agent {
        cli: "claude",
        name: "Claude Code",
        logo: "icons/agents/claude.svg",
        exe: "claude.exe",
        install: os("irm https://claude.ai/install.ps1 | iex", "curl -fsSL https://claude.ai/install.sh | bash"),
        resume: Some("claude --resume {id}"),
    },
    Agent {
        cli: "opencode",
        name: "OpenCode",
        logo: "icons/agents/opencode.svg",
        exe: "opencode.exe",
        // OpenCode 2: `opencode-ai` en npm y `opencode.ai/install` se quedaron en la 1; la 2
        // es `@opencode/cli` y `opencode.ai/v2/install`.
        install: os("npm install -g @opencode/cli", "curl -fsSL https://opencode.ai/v2/install | bash"),
        resume: None,
    },
    Agent {
        cli: "codex",
        name: "Codex",
        logo: "icons/agents/openai.svg",
        exe: "codex.exe",
        install: os("npm install -g @openai/codex", "npm install -g @openai/codex"),
        resume: Some("codex resume {id}"),
    },
    Agent {
        cli: "cursor-agent",
        name: "Cursor",
        logo: "icons/agents/cursor.svg",
        exe: "cursor-agent.exe",
        install: os("irm 'https://cursor.com/install?win32=true' | iex", "curl https://cursor.com/install -fsS | bash"),
        resume: None,
    },
    Agent {
        cli: "agy",
        name: "Antigravity",
        logo: "icons/agents/antigravity.svg",
        exe: "agy.exe",
        install: os("irm https://antigravity.google/cli/install.ps1 | iex", "curl -fsSL https://antigravity.google/cli/install.sh | bash"),
        resume: None,
    },
    Agent {
        cli: "grok",
        name: "Grok",
        logo: "icons/agents/grok.svg",
        exe: "grok.exe",
        install: os("irm https://x.ai/cli/install.ps1 | iex", "curl -fsSL https://x.ai/cli/install.sh | bash"),
        resume: None,
    },
];

const CLAUDE: usize = 0;
const OPENCODE: usize = 1;
const CODEX: usize = 2;
const CURSOR: usize = 3;

actions!(agents_panel, [Dismiss, Launch]);

const KEY_CONTEXT: &str = "AgentsPanel";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, context),
        KeyBinding::new("enter", Launch, context),
    ]);
}

pub enum AgentsEvent {
    /// Cerrar devolviendo el foco a la app de antes.
    Close,
    /// Otra ventana se llevó el foco (la terminal): cerrar sin devolverlo.
    Left,
    /// Reanudar la sesión de un agente que no es Claude en la terminal de Atic
    /// Code: `line` corre en `dir`.
    TerminalResume { line: String, dir: PathBuf, title: String },
    /// Mostrar Atic Code.
    Code,
    /// Arrastrar a otra app un archivo que llegó del celular.
    DragFile(PathBuf),
    /// Mostrar Atic Code con esa conversación (su clave): la sesión de la fila
    /// vive ahí y no en una terminal (`code::link`).
    CodeChat(String),
    /// Reanudar en Atic Code una sesión de Claude que no tiene conversación ahí:
    /// su id, la carpeta donde corrió y un título para la lista.
    CodeResume { session: String, cwd: std::path::PathBuf, title: String },
    /// No se pudo traer la terminal: abrir el notch en Agentes, que dice por qué
    /// (cuando «Ver» se tocó en el vistazo).
    Explain,
    /// Abrir Sistema en «Liberar espacio» (el aviso de poco disco).
    FreeSpace,
}

// --- Sesiones en curso --------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Working,
    Ready,
    /// Una conversación de Atic Code que terminó su turno pero espera a sus subagentes o a
    /// algo en segundo plano (`ChatLink::waiting`): no está lista ni por revisar.
    Waiting,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub agent: usize,
    pub cwd: String,
    pub status: Status,
    pub preview: Option<String>,
    pub activity: Option<String>,
    pub updated: i64,
    /// El rol con que se delegó este turno (`Delegation::role`), si es un hijo:
    /// la bandeja lo usa para el título («Revisión terminó en atic»).
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LineKind {
    Ignore,
    Prompt,
    EndTurn { preview: Option<String> },
    Activity,
}

#[derive(Debug, Default)]
struct Tail {
    offset: u64,
    carry: Vec<u8>,
    /// Al abrir a mitad de archivo, el primer fragmento es basura.
    skip_head: bool,
}

#[derive(Debug)]
struct Tracked {
    path: PathBuf,
    tail: Tail,
    cwd: String,
    status: Option<Status>,
    preview: Option<String>,
    activity: Option<String>,
    updated: i64,
    /// Codex: el rollout es de la TUI (no de Codex Desktop ni un subagente).
    /// `None` mientras no aparece `session_meta`.
    tui: Option<bool>,
}

impl Tracked {
    fn new(path: PathBuf, tui: Option<bool>) -> Self {
        let tail = open_tail(&path);
        Self {
            path,
            tail,
            cwd: String::new(),
            status: None,
            preview: None,
            activity: None,
            updated: 0,
            tui,
        }
    }

    fn apply(&mut self, kind: LineKind, activity: Option<String>, cwd: &str, now: i64) {
        if !cwd.is_empty() {
            self.cwd = cwd.to_string();
        }
        match kind {
            LineKind::Ignore => {}
            LineKind::Prompt => {
                self.status = Some(Status::Working);
                self.activity = Some(crate::i18n::t("pill.activity.thinking").into());
                self.updated = now;
            }
            LineKind::EndTurn { preview } => {
                self.status = Some(Status::Ready);
                self.activity = None;
                if preview.is_some() {
                    self.preview = preview;
                }
                self.updated = now;
            }
            LineKind::Activity => {
                if self.status != Some(Status::Ready) {
                    self.status = Some(Status::Working);
                    self.updated = now;
                    if activity.is_some() {
                        self.activity = activity;
                    }
                }
            }
        }
    }

    fn keep(&self, now: i64) -> bool {
        match self.status {
            Some(Status::Working | Status::Waiting) => true,
            Some(Status::Ready) => now - self.updated < DISAPPEAR_SECS,
            None => false,
        }
    }
}

/// Lo que se sabe de cada archivo entre un barrido y el siguiente: así solo se
/// leen las líneas nuevas.
#[derive(Default)]
pub struct Watch {
    claude: HashMap<String, Tracked>,
    codex: HashMap<String, Tracked>,
}

impl Watch {
    pub fn tick(&mut self, now: i64) -> Vec<Session> {
        for root in claude_roots() {
            self.tick_claude(&root, now);
        }
        for root in codex_roots() {
            self.tick_codex(&root, now);
        }
        let mut sessions: Vec<Session> = self
            .claude
            .iter()
            .map(|(id, t)| (CLAUDE, id, t))
            .chain(self.codex.iter().map(|(id, t)| (CODEX, id, t)))
            .filter(|(_, _, t)| t.keep(now) && t.tui != Some(false))
            .filter_map(|(agent, id, t)| {
                Some(Session {
                    id: id.clone(),
                    agent,
                    cwd: t.cwd.clone(),
                    status: t.status?,
                    preview: t.preview.clone(),
                    activity: t.activity.clone(),
                    updated: t.updated,
                    role: None,
                })
            })
            .collect();
        sessions.extend(others(now));
        sort_sessions(&mut sessions);
        sessions
    }

    fn tick_claude(&mut self, root: &Path, now: i64) {
        let cutoff = now - LIVE_WINDOW_SECS;
        let Ok(projects) = std::fs::read_dir(root) else {
            return;
        };
        for project in projects.flatten() {
            let Ok(files) = std::fs::read_dir(project.path()) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !self.claude.contains_key(id) && mtime_secs(&path) < cutoff {
                    continue;
                }
                let tracked = self
                    .claude
                    .entry(id.to_string())
                    .or_insert_with(|| Tracked::new(path.clone(), None));
                for line in read_new_lines(&tracked.path, &mut tracked.tail) {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let updated = line_time(&v).unwrap_or(now);
                    tracked.apply(claude_kind(&v), claude_activity(&v), &cwd_of(&v), updated);
                }
            }
        }
        // Se sigue lo que todavía se escribe aunque ya no se muestre: así no se
        // vuelve a leer su cola entera en cada barrido.
        self.claude.retain(|_, t| t.keep(now) || mtime_secs(&t.path) >= cutoff);
    }

    fn tick_codex(&mut self, root: &Path, now: i64) {
        let cutoff = now - LIVE_WINDOW_SECS;
        // Basta con los días de hoy y ayer: un rollout más viejo no está vivo.
        let mut days = Vec::new();
        for back in 0..2 {
            let day = chrono::Local::now() - chrono::Duration::days(back);
            days.push(root.join(day.format("%Y").to_string())
                .join(day.format("%m").to_string())
                .join(day.format("%d").to_string()));
        }
        for dir in days {
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Some(id) = codex_id(stem) else {
                    continue;
                };
                if !self.codex.contains_key(id) && mtime_secs(&path) < cutoff {
                    continue;
                }
                let tracked = self
                    .codex
                    .entry(id.to_string())
                    .or_insert_with(|| Tracked::new(path.clone(), peek_codex_origin(&path)));
                if tracked.tui.is_none() {
                    tracked.tui = peek_codex_origin(&tracked.path);
                }
                if tracked.tui == Some(false) {
                    continue;
                }
                for line in read_new_lines(&tracked.path, &mut tracked.tail) {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let updated = line_time(&v).unwrap_or(now);
                    tracked.apply(codex_kind(&v), None, &codex_cwd(&v), updated);
                }
            }
        }
        self.codex.retain(|_, t| t.keep(now) || mtime_secs(&t.path) >= cutoff);
    }
}

/// Un turno terminado cuya conversación espera a sus subagentes o a algo en segundo plano:
/// en vez de «Listo», «Esperando…» con lo que espera.
fn mark_waiting(session: &mut Session, waiting: Option<&str>) {
    if let Some(label) = waiting.filter(|_| session.status == Status::Ready) {
        session.status = Status::Waiting;
        session.activity = Some(label.to_string());
    }
}

/// Lo que trabaja primero; después, lo más reciente.
fn sort_sessions(sessions: &mut [Session]) {
    sessions.sort_by(|a, b| {
        let working = |s: &Session| matches!(s.status, Status::Working | Status::Waiting);
        working(b)
            .cmp(&working(a))
            .then(b.updated.cmp(&a.updated))
    });
}

pub(crate) fn home() -> Option<PathBuf> {
    crate::paths::home().map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub(crate) fn claude_root() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) => Some(PathBuf::from(dir).join("projects")),
        None => Some(home()?.join(".claude").join("projects")),
    }
}

/// Todas las carpetas `projects` de Claude: la de siempre más las de cada cuenta
/// extra en disco (fase A: el notch mira todas, sin UI todavía).
pub(crate) fn claude_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(root) = claude_root() {
        roots.push(root);
    }
    for (_, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Claude) {
        let projects = dir.join("projects");
        if !roots.contains(&projects) {
            roots.push(projects);
        }
    }
    roots
}

fn codex_root() -> Option<PathBuf> {
    Some(home()?.join(".codex").join("sessions"))
}

/// Todas las carpetas `sessions` de Codex: la de siempre más las de cada cuenta.
pub(crate) fn codex_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(root) = codex_root() {
        roots.push(root);
    }
    for (_, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Codex) {
        let sessions = dir.join("sessions");
        if !roots.contains(&sessions) {
            roots.push(sessions);
        }
    }
    roots
}

/// Lo que se contesta a «dale una estrella a Atic».
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StarAnswer {
    Give,
    Later,
    Never,
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn mtime_secs(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// La hora de la línea (`timestamp` en ISO 8601): al leer la cola de un
/// archivo por primera vez, «hace cuánto» debe ser de la línea y no de ahora.
fn line_time(v: &Value) -> Option<i64> {
    let stamp = v.get("timestamp")?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(stamp)
        .ok()
        .map(|t| t.timestamp())
}

fn cwd_of(v: &Value) -> String {
    v.get("cwd").and_then(Value::as_str).unwrap_or("").to_string()
}

fn codex_cwd(v: &Value) -> String {
    v.pointer("/payload/cwd")
        .or_else(|| v.get("cwd"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `rollout-AAAA-MM-DDTHH-MM-SS-<uuid>` → uuid.
fn codex_id(stem: &str) -> Option<&str> {
    let rest = stem.strip_prefix("rollout-")?;
    (rest.len() > 20 && rest.as_bytes().get(19) == Some(&b'-')).then(|| &rest[20..])
}

fn first_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(text)
        .trim();
    (!line.is_empty()).then(|| line.chars().take(PREVIEW_MAX).collect())
}

fn short(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= DETAIL_MAX {
        return text.to_string();
    }
    let mut out: String = text.chars().take(DETAIL_MAX - 1).collect();
    out.push('…');
    out
}

/// Claude Code: un `user` con `promptSource` abre trabajo; un `assistant`
/// con `stop_reason` distinto de `tool_use` lo cierra.
fn claude_kind(v: &Value) -> LineKind {
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return LineKind::Ignore;
    }
    match v.get("type").and_then(Value::as_str) {
        Some("user") if v.get("promptSource").is_some() => LineKind::Prompt,
        Some("assistant") => match v.pointer("/message/stop_reason").and_then(Value::as_str) {
            Some("tool_use") | None => LineKind::Activity,
            Some(_) => LineKind::EndTurn {
                preview: claude_preview(v),
            },
        },
        Some("user") => LineKind::Activity,
        _ => LineKind::Ignore,
    }
}

fn claude_preview(v: &Value) -> Option<String> {
    let blocks = v.pointer("/message/content")?.as_array()?;
    let text = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .filter(|t| !t.trim().is_empty())
        .last()?;
    first_line(text)
}

/// Qué está haciendo, del último bloque del mensaje: es lo que pasa ahora.
fn claude_activity(v: &Value) -> Option<String> {
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    match v.get("type").and_then(Value::as_str) {
        Some("user") if v.get("promptSource").is_none() => Some(crate::i18n::t("pill.activity.thinking").into()),
        Some("assistant") => {
            let blocks = v.pointer("/message/content")?.as_array()?;
            let block = blocks.iter().rev().find(|b| {
                matches!(
                    b.get("type").and_then(Value::as_str),
                    Some("tool_use" | "thinking" | "text")
                )
            })?;
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => Some(tool_activity(block)),
                Some("thinking") => Some(crate::i18n::t("pill.activity.thinking").into()),
                _ => Some(crate::i18n::t("pill.activity.writing").into()),
            }
        }
        _ => None,
    }
}

fn tool_activity(block: &Value) -> String {
    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
    let field = |key: &str| {
        block
            .pointer(&format!("/input/{key}"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let file = |path: &str| short(path.rsplit(['/', '\\']).next().unwrap_or(path));
    let with = |verb: &str, detail: Option<String>| match detail {
        Some(detail) => format!("{verb} {detail}"),
        None => format!("{verb}…"),
    };
    match name {
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => with(
            crate::i18n::t("pill.agentsList.verb.editing"),
            field("file_path").or_else(|| field("notebook_path")).map(file),
        ),
        "Read" => with(crate::i18n::t("pill.agentsList.verb.reading"), field("file_path").map(file)),
        "Grep" | "Glob" | "LS" => with(crate::i18n::t("pill.agentsList.verb.searching"), field("pattern").map(short)),
        "WebSearch" => with(crate::i18n::t("pill.agentsList.verb.searching"), field("query").map(short)),
        "WebFetch" => with(crate::i18n::t("pill.agentsList.verb.reading"), field("url").map(short)),
        "Bash" | "PowerShell" => with(
            crate::i18n::t("pill.agentsList.verb.running"),
            field("command").map(|command| {
                let first = command.lines().next().unwrap_or(command);
                // Si toca un archivo con claves, solo el programa: el resto puede traerlas.
                let words = if names_secret_file(command) { 1 } else { 2 };
                short(&first.split_whitespace().take(words).collect::<Vec<_>>().join(" "))
            }),
        ),
        "Task" | "Agent" => with(crate::i18n::t("pill.agentsList.verb.delegating"), field("description").map(short)),
        "TodoWrite" => crate::i18n::t("pill.activity.thinking").into(),
        other => with(crate::i18n::t("pill.agentsList.verb.using"), Some(short(other.rsplit("__").next().unwrap_or(other)))),
    }
}

/// Codex: `task_started`/`user_message` abren trabajo; `task_complete` lo
/// cierra con `last_agent_message`.
fn codex_kind(v: &Value) -> LineKind {
    match v.get("type").and_then(Value::as_str) {
        Some("event_msg") => match v.pointer("/payload/type").and_then(Value::as_str) {
            Some("task_started" | "user_message") => LineKind::Prompt,
            Some("task_complete" | "turn_aborted") => LineKind::EndTurn {
                preview: v
                    .pointer("/payload/last_agent_message")
                    .and_then(Value::as_str)
                    .and_then(first_line),
            },
            _ => LineKind::Ignore,
        },
        Some("response_item") => match v.pointer("/payload/type").and_then(Value::as_str) {
            Some("function_call" | "custom_tool_call" | "mcp_tool_call") => LineKind::Activity,
            _ => LineKind::Ignore,
        },
        _ => LineKind::Ignore,
    }
}

/// Si el rollout es de la TUI de Codex. `None` si todavía no se sabe.
fn peek_codex_origin(path: &Path) -> Option<bool> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEAD_PEEK));
    let mut raw = Vec::new();
    let mut read = 0u64;
    loop {
        raw.clear();
        let n = reader.read_until(b'\n', &mut raw).unwrap_or(0);
        if n == 0 || raw.last() != Some(&b'\n') {
            break;
        }
        read += n as u64;
        let Ok(v) = serde_json::from_slice::<Value>(raw.trim_ascii_end()) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) == Some("session_meta") {
            let payload = v.get("payload").unwrap_or(&v);
            let tui = payload.get("originator").and_then(Value::as_str) == Some("codex-tui")
                && !payload.get("source").is_some_and(Value::is_object);
            return Some(tui);
        }
    }
    (read >= HEAD_PEEK).then_some(false)
}

fn open_tail(path: &Path) -> Tail {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len > FIRST_READ_TAIL {
        Tail {
            offset: len - FIRST_READ_TAIL,
            carry: Vec::new(),
            skip_head: true,
        }
    } else {
        Tail::default()
    }
}

/// Líneas completas nuevas; la última sin salto de línea espera en `carry`.
fn consume(tail: &mut Tail, new_bytes: &[u8]) -> Vec<String> {
    let mut data = std::mem::take(&mut tail.carry);
    data.extend_from_slice(new_bytes);
    let mut skip = std::mem::take(&mut tail.skip_head);
    let mut lines = Vec::new();
    let mut start = 0;
    for i in 0..data.len() {
        if data[i] != b'\n' {
            continue;
        }
        let slice = data[start..i].strip_suffix(b"\r").unwrap_or(&data[start..i]);
        start = i + 1;
        if std::mem::take(&mut skip) {
            continue;
        }
        if !slice.is_empty() {
            lines.push(String::from_utf8_lossy(slice).into_owned());
        }
    }
    tail.carry = data[start..].to_vec();
    lines
}

fn read_new_lines(path: &Path, tail: &mut Tail) -> Vec<String> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len < tail.offset {
        *tail = Tail::default();
    }
    if len == tail.offset || file.seek(SeekFrom::Start(tail.offset)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let lines = consume(tail, &buf);
    tail.offset = len.saturating_sub(tail.carry.len() as u64);
    lines
}

// --- Mirar en vivo -----------------------------------------------------------

/// Lo que escribe una sesión, en líneas para leer: el celular la mira en vivo
/// (`phone.rs`, `PhoneRequest::Watch`). Sale de su registro (`.jsonl` de
/// Claude Code o el rollout de Codex), así sirve igual para las consolas y
/// para las conversaciones de Atic Code.
pub struct Transcript {
    path: PathBuf,
    codex: bool,
    tail: Tail,
}

/// Cuánto se lee hacia atrás al empezar a mirar: alcanza para las últimas
/// ~200 líneas aunque haya resultados de herramientas largos en medio.
const WATCH_BACK: u64 = 2 * 1024 * 1024;
/// Hasta dónde se lee hacia atrás, como mucho, para juntar las partes que se piden
/// (`Transcript::first_entries`). En las sesiones largas de Atic Code, 200 partes
/// ocupan entre 5 y 25 MB del registro.
const WATCH_BACK_MAX: u64 = 32 * 1024 * 1024;

impl Transcript {
    /// El registro de la sesión `id`, si se encuentra.
    pub fn open(id: &str) -> Option<Self> {
        let (path, codex) = find_transcript(id)?;
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let tail = if len > WATCH_BACK {
            Tail { offset: len - WATCH_BACK, carry: Vec::new(), skip_head: true }
        } else {
            Tail::default()
        };
        Some(Self { path, codex, tail })
    }

    /// Las líneas nuevas desde la última vez.
    pub fn read(&mut self) -> Vec<String> {
        read_new_lines(&self.path, &mut self.tail)
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .flat_map(|v| if self.codex { codex_lines(&v) } else { claude_lines(&v) })
            .collect()
    }
}

impl Transcript {
    /// Lo mismo que `read`, por partes y con las imágenes achicadas: para un
    /// celular que lo dibuja como chat (`atic_sync::AgentEntry`). Con `keep`,
    /// solo las últimas: las imágenes de las demás ni se miran. Lento con
    /// imágenes: llamarlo fuera del hilo de la ventana.
    pub fn read_entries(&mut self, keep: Option<usize>) -> Vec<atic_sync::AgentEntry> {
        match keep {
            Some(keep) => self.first_entries(keep, keep),
            None => {
                let values: Vec<Value> =
                    read_new_lines(&self.path, &mut self.tail).iter().filter_map(|line| serde_json::from_str::<Value>(line).ok()).collect();
                values.iter().flat_map(|v| self.entries_of(v, true)).collect()
            }
        }
    }

    fn entries_of(&self, v: &Value, images: bool) -> Vec<atic_sync::AgentEntry> {
        if self.codex { codex_entries(v) } else { claude_entries(v, images) }
    }

    /// Al empezar a mirar: las últimas `keep` partes, con imágenes solo en las últimas
    /// `images` (achicarlas cuesta). Lee hacia atrás desde el final de a tramos, hasta
    /// juntar `keep` o llegar a `WATCH_BACK_MAX`: un registro largo de Claude trae
    /// imágenes y resultados enormes, y en los últimos `WATCH_BACK` a veces no caben ni
    /// 60 partes. Después sigue leyendo desde el final, como `read`.
    pub fn first_entries(&mut self, keep: usize, images: usize) -> Vec<atic_sync::AgentEntry> {
        let len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let parse = |lines: Vec<String>| lines.iter().filter_map(|line| serde_json::from_str::<Value>(line).ok()).collect::<Vec<_>>();
        let Some(chunk) = lines_between(&self.path, len.saturating_sub(WATCH_BACK), len) else {
            return Vec::new();
        };
        // Lo que quedó a medias al final se lee entero la próxima vez.
        self.tail = Tail { offset: chunk.end, carry: Vec::new(), skip_head: false };
        let mut values = parse(chunk.lines);
        // Cuántas partes trae cada línea, sin imágenes (barato).
        let mut counts: Vec<usize> = values.iter().map(|v| self.entries_of(v, false).len()).collect();
        let mut edge = chunk.start;
        let mut back = WATCH_BACK;
        while counts.iter().sum::<usize>() < keep && edge > 0 && back < WATCH_BACK_MAX {
            back = (back * 2).min(WATCH_BACK_MAX);
            let Some(older) = lines_between(&self.path, len.saturating_sub(back), edge) else {
                break;
            };
            edge = older.start;
            let older = parse(older.lines);
            let older_counts: Vec<usize> = older.iter().map(|v| self.entries_of(v, false).len()).collect();
            values.splice(0..0, older);
            counts.splice(0..0, older_counts);
        }
        // Desde qué línea quedan las últimas `n` partes.
        let from = |n: usize| {
            let (mut at, mut count) = (values.len(), 0);
            while at > 0 && count < n {
                at -= 1;
                count += counts[at];
            }
            at
        };
        let (start, with_images) = (from(keep), from(images));
        let mut entries: Vec<_> = values[start..].iter().enumerate().flat_map(|(i, v)| self.entries_of(v, start + i >= with_images)).collect();
        entries.drain(..entries.len().saturating_sub(keep));
        entries
    }
}

// --- El registro para los parches del celular ---------------------------------

/// El registro en disco de una sesión, para los parches y el historial del celular
/// (`phone/watch.rs`): a diferencia de `Transcript`, cada línea dice dónde empieza, y ese
/// desplazamiento es la clave de sus partes. Se lee de a tramos: hay registros de cientos de MB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    path: PathBuf,
    codex: bool,
}

/// Las líneas enteras de un tramo, con dónde empieza cada una.
pub struct RecordChunk {
    pub lines: Vec<(u64, Value)>,
    /// Dónde empieza la primera línea entera (el final del tramo si no hay ninguna).
    pub start: u64,
    /// Dónde termina la última.
    pub end: u64,
}

impl Record {
    pub fn open(id: &str) -> Option<Self> {
        let (path, codex) = find_transcript(id)?;
        Some(Self { path, codex })
    }

    /// El de un archivo suelto, para las pruebas.
    #[cfg(test)]
    pub fn at(path: PathBuf, codex: bool) -> Self {
        Self { path, codex }
    }

    pub fn len(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    /// El nombre del archivo: distingue un registro de otro.
    pub fn name(&self) -> String {
        self.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Las partes de una línea, sin lo que no escribió nadie: los mensajes internos y el
    /// resumen que deja una compactación, que en su lugar va como aviso.
    pub fn entries(&self, v: &Value, images: bool) -> Vec<atic_sync::AgentEntry> {
        if self.codex {
            return codex_entries(v);
        }
        let flag = |key: &str| v.get(key).and_then(Value::as_bool) == Some(true);
        if flag("isMeta") || flag("isCompactSummary") {
            return Vec::new();
        }
        if v.get("type").and_then(Value::as_str) == Some("system") && v.get("subtype").and_then(Value::as_str) == Some("compact_boundary") {
            return vec![entry(atic_sync::EntryKind::Notice, crate::i18n::t("pill.code.view.compacted").to_string())];
        }
        claude_entries(v, images)
    }

    /// Las líneas enteras entre `from` y `to`. `from` en medio de una línea salta su resto, que
    /// se lee con el tramo de antes.
    pub fn chunk(&self, from: u64, to: u64) -> Option<RecordChunk> {
        let mut file = File::open(&self.path).ok()?;
        // Un byte antes: si es un salto, la línea que empieza en `from` está entera.
        let begin = from.saturating_sub(1);
        file.seek(SeekFrom::Start(begin)).ok()?;
        let mut buf = Vec::new();
        file.take(to.saturating_sub(begin)).read_to_end(&mut buf).ok()?;
        let start = if from == 0 {
            0
        } else {
            match buf.iter().position(|b| *b == b'\n') {
                Some(at) => at + 1,
                None => return Some(RecordChunk { lines: Vec::new(), start: to, end: to }),
            }
        };
        let end = buf.iter().rposition(|b| *b == b'\n').map_or(start, |at| at + 1).max(start);
        let mut lines = Vec::new();
        let mut at = start;
        for line in buf[start..end].split_inclusive(|b| *b == b'\n') {
            if let Ok(value) = serde_json::from_slice::<Value>(line.trim_ascii_end()) {
                lines.push((begin + at as u64, value));
            }
            at += line.len();
        }
        Some(RecordChunk { lines, start: begin + start as u64, end: begin + end as u64 })
    }

    /// La línea que empieza en `offset`.
    pub fn line_at(&self, offset: u64) -> Option<Value> {
        let mut reader = BufReader::new(File::open(&self.path).ok()?);
        reader.seek(SeekFrom::Start(offset)).ok()?;
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).ok()?;
        serde_json::from_slice(line.trim_ascii_end()).ok()
    }

    /// Recorre el registro línea por línea, con su desplazamiento, sin cargarlo entero, hasta
    /// que `found` conteste algo. Con `needle`, solo se leen como JSON las que lo nombran.
    fn scan<T>(&self, needle: Option<&str>, mut found: impl FnMut(u64, &Value) -> Option<T>) -> Option<T> {
        let mut reader = BufReader::new(File::open(&self.path).ok()?);
        let mut line = Vec::new();
        let mut offset = 0u64;
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line).ok()?;
            if read == 0 {
                return None;
            }
            let at = offset;
            offset += read as u64;
            if needle.is_some_and(|needle| !std::str::from_utf8(&line).is_ok_and(|text| text.contains(needle))) {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(line.trim_ascii_end()) else {
                continue;
            };
            if let Some(out) = found(at, &value) {
                return Some(out);
            }
        }
    }

    /// Dónde está el mensaje `id`: el `uuid` de una línea o el id de una herramienta.
    pub fn offset_of(&self, id: &str) -> Option<u64> {
        self.scan(Some(id), |at, v| {
            let blocks = v.pointer("/message/content").and_then(Value::as_array);
            let named = v.get("uuid").and_then(Value::as_str) == Some(id)
                || blocks.is_some_and(|blocks| blocks.iter().any(|b| b.get("id").and_then(Value::as_str) == Some(id)));
            named.then_some(at)
        })
    }

    /// Dónde empieza la primera línea que muestra algo.
    pub fn first_entry_offset(&self) -> Option<u64> {
        self.scan(None, |at, v| (!self.entries(v, false).is_empty()).then_some(at))
    }

    /// La herramienta `id` de Claude con su entrada, su diferencia y su salida completas. Las
    /// de Codex no traen id.
    pub fn tool(&self, id: &str) -> Option<atic_sync::ToolCall> {
        if self.codex || id.is_empty() {
            return None;
        }
        let mut call: Option<atic_sync::ToolCall> = None;
        self.scan(Some(id), |_, v| {
            let blocks = v.pointer("/message/content").and_then(Value::as_array)?;
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") if block.get("id").and_then(Value::as_str) == Some(id) => call = Some(tool_call(block)),
                    Some("tool_result") if block.get("tool_use_id").and_then(Value::as_str) == Some(id) => {
                        let result = tool_result(block).and_then(|entry| entry.tool);
                        if let (Some(call), Some(result)) = (&mut call, result) {
                            call.status = result.status;
                            if call.detail.as_deref() != Some(hidden()) {
                                call.detail = result.detail.or(call.detail.take());
                            }
                            // Con la salida ya no hay más que buscar.
                            return Some(());
                        }
                    }
                    _ => {}
                }
            }
            None
        });
        call
    }
}

/// Las líneas completas de un tramo del registro.
struct Lines {
    lines: Vec<String>,
    /// Dónde empieza la primera línea entera (`to` si no hay ninguna).
    start: u64,
    /// Dónde termina la última línea entera.
    end: u64,
}

/// Las líneas enteras de `path` entre `from` y `to`. Si `from` no es el comienzo del
/// archivo, lo que hay hasta el primer salto de línea es el final de una anterior: se salta.
fn lines_between(path: &Path, from: u64, to: u64) -> Option<Lines> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    file.take(to.saturating_sub(from)).read_to_end(&mut buf).ok()?;
    let start = if from == 0 {
        0
    } else {
        match buf.iter().position(|b| *b == b'\n') {
            Some(at) => at + 1,
            None => return Some(Lines { lines: Vec::new(), start: to, end: to }),
        }
    };
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(start, |at| at + 1).max(start);
    let lines = buf[start..end]
        .split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect();
    Some(Lines { lines, start: from + start as u64, end: from + end as u64 })
}

/// El lado mayor de las imágenes que van al celular.
const ENTRY_IMAGE_PX: u32 = 720;

/// Una imagen en base64 de un mensaje, achicada a JPEG para el celular.
fn entry_image(block: &Value) -> Option<atic_sync::EntryImage> {
    use base64::Engine;
    let data = block.pointer("/source/data").and_then(Value::as_str)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    let small = image::load_from_memory(&bytes).ok()?.thumbnail(ENTRY_IMAGE_PX, ENTRY_IMAGE_PX).to_rgb8();
    let (width, height) = small.dimensions();
    let mut out = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 75).encode_image(&small).ok()?;
    Some(atic_sync::EntryImage { mime: "image/jpeg".into(), data: out.into_inner(), width, height })
}

fn entry(kind: atic_sync::EntryKind, text: String) -> atic_sync::AgentEntry {
    atic_sync::AgentEntry { kind, text, images: Vec::new(), tool: None }
}

/// Una herramienta de Claude Code con detalle para el celular (`atic_sync::ToolCall`):
/// sobre qué trabaja, la entrada y, si edita, las líneas que cambian. El tope lo pone
/// el canal (`ToolCall::cap`).
fn tool_call(block: &Value) -> atic_sync::ToolCall {
    let name = block.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    let input = block.get("input").cloned().unwrap_or(Value::Null);
    let field = |key: &str| input.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let mut target = ["file_path", "notebook_path", "path", "command", "pattern", "query", "url", "description"]
        .iter()
        .find_map(|key| field(key))
        .map(|t| t.lines().next().unwrap_or(t).to_string())
        .unwrap_or_default();
    let lines = |prefix: char, text: &str| text.lines().map(|line| format!("{prefix}{line}")).collect::<Vec<_>>().join("\n");
    let pair = |edit: &Value| {
        let text = |key: &str| edit.get(key).and_then(Value::as_str).unwrap_or("");
        [lines('-', text("old_string")), lines('+', text("new_string"))].into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
    };
    let diff = match name.as_str() {
        "Edit" => Some(pair(&input)),
        "MultiEdit" => input.get("edits").and_then(Value::as_array).map(|edits| edits.iter().map(pair).collect::<Vec<_>>().join("\n…\n")),
        "Write" => field("content").map(|content| lines('+', content)),
        _ => None,
    }
    .filter(|d| !d.is_empty());
    // Lo que edita ya va en el diff; de lo demás, la entrada entera (el comando completo).
    let detail = match name.as_str() {
        "Edit" | "MultiEdit" | "Write" => None,
        "Bash" | "PowerShell" => field("command").map(str::to_string),
        _ => (!input.is_null()).then(|| input.to_string()),
    };
    let id = block.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let secret = hides_secret(&name, &input);
    let (mut detail, mut diff) = (detail, diff);
    if secret {
        // Ni la entrada, ni la diferencia, ni (al completarse) la salida salen del PC.
        detail = Some(hidden().to_string());
        diff = None;
        if runs_commands(&name) {
            // El comando también puede traer la clave escrita.
            target = format!("{} …", target.split_whitespace().next().unwrap_or_default());
        }
    }
    atic_sync::ToolCall { id, verb: name, target, status: atic_sync::ToolStatus::Running, detail, diff, truncated: false }
}

/// Lo que va en el detalle de una herramienta que toca un archivo con claves.
pub(crate) fn hidden() -> &'static str {
    crate::i18n::t("pill.phone.op.chat.hidden")
}

fn runs_commands(name: &str) -> bool {
    matches!(name, "Bash" | "PowerShell" | "shell" | "exec_command")
}

/// Si la herramienta toca un archivo que nunca sale del PC (`.env`, llaves, credenciales,
/// como en los proyectos: `atic_sync::project::is_blocked`).
fn hides_secret(name: &str, input: &Value) -> bool {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    if runs_commands(name) {
        return field("command").is_some_and(names_secret_file);
    }
    ["file_path", "notebook_path", "path"].iter().any(|key| field(key).is_some_and(is_secret_path))
}

fn names_secret_file(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || "\"'`=<>;|&()".contains(c)).any(is_secret_path)
}

fn is_secret_path(path: &str) -> bool {
    // Sin letras («/», «..») no nombra ningún archivo.
    if !path.chars().any(char::is_alphanumeric) {
        return false;
    }
    let slashed = path.replace('\\', "/").to_ascii_lowercase();
    // Las variables de entorno del código no son un archivo.
    if ["process.env", "meta.env"].iter().any(|code| slashed.ends_with(code)) {
        return false;
    }
    atic_sync::project::is_blocked(path) || slashed.ends_with(".env") || ["/.ssh/", "/.aws/", "/.gnupg/"].iter().any(|dir| slashed.contains(dir))
}

/// Las líneas de una búsqueda que vienen de un archivo con claves («.env:3:TOKEN=…») no salen.
fn without_secret_lines(output: &str) -> String {
    output
        .lines()
        .map(|line| match line.split_once(':') {
            // Solo lo que parece una ruta: «credentials: …» en una salida cualquiera no.
            Some((path, _)) if !path.contains(' ') && path.contains(['/', '.']) && is_secret_path(path) => hidden(),
            _ => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// El resultado de una herramienta (`tool_result`): completa la entrada de su
/// `tool_use` en el celular (mismo id, sin texto: a un celular viejo no le llega).
fn tool_result(block: &Value) -> Option<atic_sync::AgentEntry> {
    let id = block.get("tool_use_id").and_then(Value::as_str).filter(|id| !id.is_empty())?;
    let output = match block.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    let failed = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    let tool = atic_sync::ToolCall {
        id: id.to_string(),
        verb: String::new(),
        target: String::new(),
        status: if failed { atic_sync::ToolStatus::Failed } else { atic_sync::ToolStatus::Done },
        detail: Some(without_secret_lines(output.trim())).filter(|o| !o.is_empty()),
        diff: None,
        truncated: false,
    };
    Some(atic_sync::AgentEntry { kind: atic_sync::EntryKind::Tool, text: String::new(), images: Vec::new(), tool: Some(tool) })
}

/// Las partes de una línea de Claude Code. Sin `images` no se achican (las
/// partes son las mismas, sin sus imágenes): para contarlas.
fn claude_entries(v: &Value, images: bool) -> Vec<atic_sync::AgentEntry> {
    use atic_sync::EntryKind;
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    let content = v.pointer("/message/content");
    let of_type = |b: &&Value, t: &str| b.get("type").and_then(Value::as_str) == Some(t);
    let with_images = images;
    match v.get("type").and_then(Value::as_str) {
        Some("user") => {
            let has_images = content.and_then(Value::as_array).is_some_and(|blocks| blocks.iter().any(|b| of_type(&b, "image")));
            // Un comando con barra («/skill») y su salida: Claude Code los guarda con
            // etiquetas que el celular esconde; van como lo que se escribió y lo que respondió.
            let commands: Vec<_> = match content {
                Some(Value::String(text)) => command_echo(text).into_iter().collect(),
                Some(Value::Array(blocks)) => {
                    blocks.iter().filter(|b| of_type(b, "text")).filter_map(|b| b.get("text").and_then(Value::as_str)).filter_map(command_echo).collect()
                }
                _ => Vec::new(),
            };
            let (text, images) = match content {
                Some(Value::String(text)) if is_command_wrapper(text) => (String::new(), Vec::new()),
                Some(Value::String(text)) => (text.trim().to_string(), Vec::new()),
                // Los resultados de herramientas no; las marcas de imagen de Claude
                // Code tampoco: la imagen va de verdad.
                Some(Value::Array(blocks)) => (
                    blocks
                        .iter()
                        .filter(|b| of_type(b, "text"))
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .filter(|t| (!t.starts_with('<') || t.starts_with(crate::code::chat::SUBAGENT_OPEN)) && !is_image_note(t))
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                    if with_images { blocks.iter().filter(|b| of_type(b, "image")).filter_map(entry_image).collect() } else { Vec::new() },
                ),
                _ => return Vec::new(),
            };
            // El resultado de un subagente de Atic (`<atic-subagent>`) no lo escribió el
            // usuario: va como una respuesta con su encabezado («Codex terminó: …»).
            let (text, notes) = crate::code::chat::split_subagent_notes(&text);
            let mut entries = commands;
            if !text.is_empty() || (if with_images { !images.is_empty() } else { has_images }) {
                entries.push(atic_sync::AgentEntry { kind: EntryKind::User, text, images, tool: None });
            }
            entries.extend(notes.iter().map(subagent_entry));
            // Los resultados de las herramientas, para el celular que las muestra con detalle.
            if let Some(Value::Array(blocks)) = content {
                entries.extend(blocks.iter().filter(|b| of_type(b, "tool_result")).filter_map(tool_result));
            }
            entries
        }
        Some("assistant") => content
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    (!text.is_empty()).then(|| entry(EntryKind::Assistant, text.to_string()))
                }
                Some("tool_use") => Some(atic_sync::AgentEntry { tool: Some(tool_call(block)), ..entry(EntryKind::Tool, tool_activity(block)) }),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Lo que encierra `<tag>…</tag>` en `text`, sin espacios a los lados.
fn tag_inner<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some(text[start..end].trim())
}

/// Un mensaje que Claude Code arma solo alrededor de un comando con barra: el comando
/// (`<command-name>`), su salida (`<local-command-stdout>`) o el aviso que va antes
/// (`<local-command-caveat>`). No es texto que escribió la persona.
fn is_command_wrapper(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("<command-") || text.starts_with("<local-command-")
}

/// Sin los colores de terminal (`ESC[…m`) que trae la salida de un comando.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // `ESC[` sigue con parámetros hasta una letra; otro `ESC x` ocupa un carácter.
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

/// Lo que el celular muestra de un comando con barra guardado por Claude Code: el
/// comando con sus argumentos («/compact», «/skill algo») como mensaje de la persona, o
/// su salida como respuesta. `None` si no es uno o no hay nada que mostrar (el aviso
/// `<local-command-caveat>`, una salida vacía).
fn command_echo(text: &str) -> Option<atic_sync::AgentEntry> {
    use atic_sync::EntryKind;
    if !is_command_wrapper(text) {
        return None;
    }
    if let Some(name) = tag_inner(text, "command-name").filter(|n| !n.is_empty()) {
        let name = if name.starts_with('/') { name.to_string() } else { format!("/{name}") };
        let args = tag_inner(text, "command-args").unwrap_or("");
        return Some(entry(EntryKind::User, if args.is_empty() { name } else { format!("{name} {args}") }));
    }
    let output = ["local-command-stdout", "local-command-stderr"]
        .into_iter()
        .filter_map(|tag| tag_inner(text, tag))
        .map(|out| strip_ansi(out).trim().to_string())
        .filter(|out| !out.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (!output.is_empty()).then(|| entry(EntryKind::Assistant, output))
}

/// El resultado de un subagente para el celular: el encabezado y su respuesta en Markdown.
fn subagent_entry(note: &crate::code::chat::TaskNote) -> atic_sync::AgentEntry {
    let heading = format!("**{}**", note.heading());
    let text = match note.result.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(result) => format!("{heading}\n\n{result}"),
        None => heading,
    };
    entry(atic_sync::EntryKind::Assistant, text)
}

fn codex_entries(v: &Value) -> Vec<atic_sync::AgentEntry> {
    use atic_sync::EntryKind;
    let payload = |key: &str| v.pointer(&format!("/payload/{key}")).and_then(Value::as_str);
    let text = || payload("message").unwrap_or("").trim().to_string();
    match (v.get("type").and_then(Value::as_str), payload("type")) {
        (Some("event_msg"), Some("user_message")) if !text().is_empty() => {
            let (text, notes) = crate::code::chat::split_subagent_notes(&text());
            (!text.is_empty()).then(|| entry(EntryKind::User, text)).into_iter().chain(notes.iter().map(subagent_entry)).collect()
        }
        (Some("event_msg"), Some("agent_message")) if !text().is_empty() => vec![entry(EntryKind::Assistant, text())],
        // Las herramientas, con el mismo texto que las líneas, sin la viñeta.
        _ => codex_lines(v)
            .into_iter()
            .filter(|line| line.starts_with('•'))
            .map(|line| entry(EntryKind::Tool, line.trim_start_matches('•').trim().to_string()))
            .collect(),
    }
}

/// Dónde va una parte en la conversación de Atic Code: el índice del mensaje y,
/// dentro de él, el de la parte (un mensaje puede traer el resultado de un subagente).
pub type ChatKey = (usize, usize);

/// Las partes de una conversación de Atic Code sacadas de lo que la ventana tiene en
/// memoria, para la que no deja registro en disco (las de OpenCode, Cursor, Grok…).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ChatEntries {
    /// Desde qué mensaje van las últimas; antes solo puede ir el primer pedido.
    pub start: usize,
    pub entries: Vec<(ChatKey, atic_sync::AgentEntry)>,
    /// Desde aquí, lo que solo usa quien manda parches (`phone/watch.rs`); a un celular viejo
    /// le llegan las partes de arriba, como siempre. Un `code-links.json` de una versión
    /// anterior no lo trae.
    ///
    /// Las miniaturas de los mensajes del usuario, por su clave: aparte para que la
    /// conversación por partes de un celular viejo no cambie.
    #[serde(default)]
    pub images: Vec<(ChatKey, Vec<atic_sync::EntryImage>)>,
    /// Los mensajes que esperan a que termine el turno.
    #[serde(default)]
    pub queued: Vec<atic_sync::QueuedPrompt>,
    /// El primer mensaje que también se puede ubicar en el registro (su `uuid` o el id de una
    /// herramienta): con él se sigue hacia atrás en disco lo que la ventana no tiene cargado.
    #[serde(default)]
    pub anchor: Option<String>,
    /// La sesión de Claude o el hilo de Codex, cuyo registro tiene lo anterior.
    #[serde(default)]
    pub session: Option<String>,
}

/// Las últimas `keep` partes de la conversación y, si quedó fuera, el primer pedido
/// del usuario: un subagente ocupado muestra igual qué se le pidió.
pub fn chat_entries(items: &[crate::code::chat::Item], keep: usize) -> ChatEntries {
    let mut tail = Vec::new();
    let mut start = items.len();
    while start > 0 && tail.len() < keep {
        start -= 1;
        let mut parts: Vec<_> = chat_item_entries(&items[start]).into_iter().enumerate().map(|(part, entry)| ((start, part), entry)).collect();
        parts.append(&mut tail);
        tail = parts;
    }
    let extra = tail.len().saturating_sub(keep);
    tail.drain(..extra);
    // El primer mensaje quedó a medias: cuenta como anterior a las últimas.
    if extra > 0 {
        start += 1;
    }
    let first_prompt = items[..start]
        .iter()
        .enumerate()
        .filter(|(_, item)| matches!(item, crate::code::chat::Item::User { .. }))
        .find_map(|(at, item)| chat_item_entries(item).into_iter().next().filter(|e| e.kind == atic_sync::EntryKind::User).map(|e| ((at, 0), e)));
    let entries: Vec<_> = first_prompt.into_iter().chain(tail).collect();
    let images = chat_images(items, &entries);
    ChatEntries { start, entries, images, anchor: chat_anchor(items), ..Default::default() }
}

/// Las partes anteriores a `before` (con ella incluida, por si quien pide la tiene a medias) y
/// hasta unas `limit`, para el historial del celular. `start` es el primer mensaje que entró.
pub fn chat_page(items: &[crate::code::chat::Item], before: Option<ChatKey>, limit: usize) -> ChatEntries {
    let mut entries: Vec<(ChatKey, atic_sync::AgentEntry)> = Vec::new();
    let mut start = before.map_or(items.len(), |(item, _)| item.saturating_add(1).min(items.len()));
    // Una de más: la del borde no cuenta, que ya la tiene quien pide.
    while start > 0 && entries.len() <= limit {
        start -= 1;
        let mut parts: Vec<_> = chat_item_entries(&items[start])
            .into_iter()
            .enumerate()
            .map(|(part, entry)| ((start, part), entry))
            .filter(|(key, _)| before.is_none_or(|before| *key <= before))
            .collect();
        parts.append(&mut entries);
        entries = parts;
    }
    let images = chat_images(items, &entries);
    ChatEntries { start, entries, images, anchor: chat_anchor(items), ..Default::default() }
}

fn chat_anchor(items: &[crate::code::chat::Item]) -> Option<String> {
    use crate::code::chat::Item;
    items.iter().find_map(|item| match item {
        Item::User { uuid, .. } => uuid.clone().filter(|id| !id.is_empty()),
        Item::Tool(tool) => Some(tool.id.clone()).filter(|id| !id.is_empty()),
        _ => None,
    })
}

/// Las miniaturas que ya tiene la ventana de lo que pegó el usuario, para las partes `entries`.
/// No se achica nada de nuevo: son las de la burbuja.
fn chat_images(items: &[crate::code::chat::Item], entries: &[(ChatKey, atic_sync::AgentEntry)]) -> Vec<(ChatKey, Vec<atic_sync::EntryImage>)> {
    entries
        .iter()
        .filter(|(key, entry)| key.1 == 0 && entry.kind == atic_sync::EntryKind::User)
        .filter_map(|(key, _)| {
            let Some(crate::code::chat::Item::User { images, .. }) = items.get(key.0) else {
                return None;
            };
            let images: Vec<_> = images
                .iter()
                .filter_map(|image| {
                    let mime = match image.format {
                        gpui::ImageFormat::Png => "image/png",
                        gpui::ImageFormat::Jpeg => "image/jpeg",
                        gpui::ImageFormat::Gif => "image/gif",
                        gpui::ImageFormat::Webp => "image/webp",
                        _ => return None,
                    };
                    let (width, height) = crate::code::chat::image_size(image)?;
                    Some(atic_sync::EntryImage { mime: mime.into(), data: image.bytes.clone(), width: width as u32, height: height as u32 })
                })
                .collect();
            (!images.is_empty()).then_some((*key, images))
        })
        .collect()
}

/// Una herramienta de una conversación de Atic Code con todo su contenido, sin topes, para
/// pedirla por páginas (`tool.output`).
pub fn chat_tool_full(tool: &crate::code::chat::ToolCall) -> atic_sync::ToolCall {
    let block = serde_json::json!({ "id": tool.id, "name": tool.name, "input": tool.input.clone().unwrap_or(Value::Null) });
    let mut call = tool_call(&block);
    if let Some(output) = &tool.result {
        call.status = if tool.is_error { atic_sync::ToolStatus::Failed } else { atic_sync::ToolStatus::Done };
        if !output.trim().is_empty() && call.detail.as_deref() != Some(hidden()) {
            call.detail = Some(without_secret_lines(output.trim()));
        }
    }
    call
}

/// Las partes de un mensaje de Atic Code, como las de `claude_entries`. Sin imágenes:
/// achicarlas cada vez que se mira costaría; se ve que hubo una.
fn chat_item_entries(item: &crate::code::chat::Item) -> Vec<atic_sync::AgentEntry> {
    use crate::code::chat::Item;
    use atic_sync::EntryKind;
    match item {
        Item::User { text, images, .. } => {
            // Lo que se le pidió a un subagente, sin las instrucciones que le agrega Atic.
            let (text, notes) = crate::code::chat::split_subagent_notes(crate::code::delegate::without_guide(text));
            let text = if text.is_empty() && !images.is_empty() { crate::i18n::t("pill.agentsList.imageLine").to_string() } else { text };
            (!text.is_empty()).then(|| entry(EntryKind::User, text)).into_iter().chain(notes.iter().map(subagent_entry)).collect()
        }
        Item::Text(text) => {
            let text = text.trim();
            if text.is_empty() { Vec::new() } else { vec![entry(EntryKind::Assistant, text.to_string())] }
        }
        Item::Tool(tool) => vec![chat_tool_entry(tool)],
        Item::Task(note) => vec![subagent_entry(note)],
        Item::Peer(note) => vec![entry(EntryKind::Assistant, format!("**{}**\n\n{}", note.label(), note.body.trim()))],
        // Los avisos van como `Notice` o `Error`: `Desktop::agent_entries` se los quita a un
        // celular que no anuncia `entry_notices`.
        Item::Notice { text, error } => {
            let text = text.trim();
            let kind = if *error { EntryKind::Error } else { EntryKind::Notice };
            if text.is_empty() { Vec::new() } else { vec![entry(kind, text.to_string())] }
        }
        Item::ProviderFailure(card) => vec![entry(EntryKind::Error, provider_failure_text(card))],
        Item::Compact => vec![entry(EntryKind::Notice, crate::i18n::t("pill.code.view.compacted").to_string())],
        Item::Model(name) => vec![entry(EntryKind::Notice, crate::i18n::tf("pill.code.view.switchedTo", &[("name", name)]))],
        Item::Transfer(mark) if mark.handoff => vec![entry(EntryKind::Notice, crate::i18n::tf("pill.code.handoff.continues", &[("titulo", &mark.from_label)]))],
        Item::Transfer(mark) => vec![entry(EntryKind::Notice, crate::i18n::tf("pill.code.transfer.continues", &[("dest", &mark.to_label)]))],
        Item::Thinking(_) | Item::Turn(_) => Vec::new(),
    }
}

/// Lo que se le cuenta al celular de un fallo del proveedor: el título y la frase de qué
/// hacer; si no se supo clasificar, el mensaje original (cortado) en vez de la frase genérica.
fn provider_failure_text(card: &crate::code::provider_error::ProviderFailureCard) -> String {
    use crate::code::provider_error::ProviderFailure;
    let detail = head(card.detail.trim(), 300);
    let body = if card.failure == ProviderFailure::Other && !detail.is_empty() { detail.to_string() } else { card.body() };
    format!("{}\n{body}", card.title())
}

/// Qué está haciendo una conversación de Atic Code con un turno en curso, desde lo que
/// tiene en memoria (la de un agente ACP no deja un registro que leer): lo mismo que
/// `claude_activity` saca del último mensaje.
pub fn chat_activity(items: &[crate::code::chat::Item]) -> String {
    use crate::code::chat::Item;
    let last = items.iter().rev().find(|item| matches!(item, Item::User { .. } | Item::Text(_) | Item::Thinking(_) | Item::Tool(_)));
    match last {
        Some(Item::Tool(tool)) if tool.result.is_none() => {
            tool_activity(&serde_json::json!({ "name": tool.name, "input": tool.input.clone().unwrap_or(Value::Null) }))
        }
        Some(Item::Text(_)) => crate::i18n::t("pill.activity.writing").into(),
        _ => crate::i18n::t("pill.activity.thinking").into(),
    }
}

/// Una herramienta de Atic Code: la misma línea y el mismo detalle que una de Claude
/// Code (los agentes ACP ya llegan con nombres de Claude, `acp.rs`), con su estado.
fn chat_tool_entry(tool: &crate::code::chat::ToolCall) -> atic_sync::AgentEntry {
    let block = serde_json::json!({ "id": tool.id, "name": tool.name, "input": tool.input.clone().unwrap_or(Value::Null) });
    let mut call = tool_call(&block);
    let mut cut = false;
    if let Some(output) = &tool.result {
        call.status = if tool.is_error { atic_sync::ToolStatus::Failed } else { atic_sync::ToolStatus::Done };
        // Solo lo que cabe: el resto lo corta `cap` igual. Con 4 bytes de sobra (lo más
        // que ocupa un carácter): con +1, un corte en borde de carácter podía quedar justo
        // en el tope y `cap` no lo marcaba como cortado.
        let whole = output.trim();
        let output = head(whole, atic_sync::MAX_TOOL_DETAIL + 4);
        if !output.is_empty() && call.detail.as_deref() != Some(hidden()) {
            call.detail = Some(without_secret_lines(output));
            cut = whole.len() > atic_sync::MAX_TOOL_DETAIL;
        }
    }
    call.cap();
    // Sacar líneas pudo dejarla bajo el tope: sigue siendo un recorte.
    call.truncated |= cut;
    atic_sync::AgentEntry { kind: atic_sync::EntryKind::Tool, text: tool_activity(&block), images: Vec::new(), tool: Some(call) }
}

/// Los primeros `max` bytes de `text`, sin cortar un carácter.
fn head(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn find_transcript(id: &str) -> Option<(PathBuf, bool)> {
    if id.is_empty() || id.contains(['/', '\\']) {
        return None;
    }
    if let Some(root) = claude_root() {
        let found = std::fs::read_dir(root).ok()?.flatten().map(|project| project.path().join(format!("{id}.jsonl"))).find(|path| path.is_file());
        if let Some(path) = found {
            return Some((path, false));
        }
    }
    // Las cuentas extra: su propio `projects`.
    for (_, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Claude) {
        let projects = dir.join("projects");
        let found = std::fs::read_dir(projects).ok().into_iter().flatten().flatten().map(|project| project.path().join(format!("{id}.jsonl"))).find(|path| path.is_file());
        if let Some(path) = found {
            return Some((path, false));
        }
    }
    // Codex: la carpeta del día; una sesión mirada en vivo es de la última semana.
    for root in codex_roots() {
    for back in 0..7 {
        let day = chrono::Local::now() - chrono::Duration::days(back);
        let dir = root.join(day.format("%Y").to_string()).join(day.format("%m").to_string()).join(day.format("%d").to_string());
        let Ok(files) = std::fs::read_dir(dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.file_stem().and_then(|s| s.to_str()).and_then(codex_id) == Some(id) {
                return Some((path, true));
            }
        }
    }
    }
    None
}

/// `[Image: source: /tmp/…/1.jpg]` o `[Image #1]`: la marca de Claude Code
/// para una imagen del mensaje.
fn is_image_note(text: &str) -> bool {
    let text = text.trim();
    text.starts_with("[Image") && text.ends_with(']') && !text.contains('\n')
}

/// `› ` antes de lo que escribiste; `• ` antes de cada herramienta.
fn prompt_lines(text: &str) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![String::new()];
    lines.extend(text.lines().enumerate().map(|(i, line)| if i == 0 { format!("› {line}") } else { format!("  {line}") }));
    lines
}

fn text_lines(text: &str) -> Vec<String> {
    let text = text.trim_end();
    if text.trim().is_empty() {
        return Vec::new();
    }
    text.lines().map(str::to_string).collect()
}

fn claude_lines(v: &Value) -> Vec<String> {
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    let content = v.pointer("/message/content");
    match v.get("type").and_then(Value::as_str) {
        Some("user") => match content {
            Some(Value::String(text)) => prompt_lines(text),
            // Los resultados de herramientas no: son largos y ya se ve qué se usó.
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .filter(|t| !t.starts_with('<'))
                // Claude Code anota cada imagen con su ruta temporal: se ve solo que hubo una.
                .map(|t| if is_image_note(t) { crate::i18n::t("pill.agentsList.imageLine") } else { t })
                .flat_map(prompt_lines)
                .collect(),
            _ => Vec::new(),
        },
        Some("assistant") => content
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => text_lines(block.get("text").and_then(Value::as_str).unwrap_or("")),
                Some("tool_use") => vec![format!("• {}", tool_activity(block))],
                _ => Vec::new(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn codex_lines(v: &Value) -> Vec<String> {
    let payload = |key: &str| v.pointer(&format!("/payload/{key}")).and_then(Value::as_str);
    match (v.get("type").and_then(Value::as_str), payload("type")) {
        (Some("event_msg"), Some("user_message")) => prompt_lines(payload("message").unwrap_or("")),
        (Some("event_msg"), Some("agent_message")) => text_lines(payload("message").unwrap_or("")),
        (Some("response_item"), Some("function_call" | "custom_tool_call" | "mcp_tool_call")) => {
            let name = payload("name").unwrap_or("herramienta");
            // `shell`: el comando, como en Claude. `exec_command` (Codex nuevo) lo trae en `cmd`.
            let command = payload("arguments")
                .and_then(|args| serde_json::from_str::<Value>(args).ok())
                .and_then(|args| match args.get("command").or_else(|| args.get("cmd")) {
                    Some(Value::Array(parts)) => Some(parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
                    Some(Value::String(command)) => Some(command.clone()),
                    _ => None,
                });
            match command {
                Some(command) => vec![crate::i18n::tf("pill.agentsList.bulletRunning", &[("command", &short(command.lines().next().unwrap_or("")))])],
                None => vec![crate::i18n::tf("pill.agentsList.bulletUsing", &[("name", &name)])],
            }
        }
        _ => Vec::new(),
    }
}

// --- Carpetas --------------------------------------------------------------

pub(crate) fn folder_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

// --- Terminal -----------------------------------------------------------------

/// Si el CLI está en el PATH (o donde lo dejan los instaladores nativos).
pub(crate) fn on_path(cli: &str) -> bool {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = home() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".grok").join("bin"));
    }
    // También el PATH fresco del registro (Windows) y las carpetas conocidas: un CLI
    // recién instalado con `npm -g` se ve sin reiniciar Atic.
    if atic_agents::exe::resolve(cli).is_some() {
        return true;
    }
    if !cfg!(windows) {
        // macOS: sin extensión, y además donde los dejan Homebrew, nvm y los
        // instaladores (la app abierta desde el Finder no hereda ese PATH).
        return dirs.iter().any(|dir| dir.join(cli).is_file());
    }
    dirs.iter().any(|dir| {
        ["exe", "cmd", "bat", "com"]
            .iter()
            .any(|ext| dir.join(format!("{cli}.{ext}")).is_file())
    })
}

/// Las ventanas donde corre el agente (la terminal que lo aloja). `Err` dice
/// por qué no se sabe.
#[cfg(windows)]
fn agent_windows(agent: &Agent) -> Result<HashSet<isize>, String> {
    let processes = process_snapshot();
    let parents: HashMap<u32, (u32, &str)> = processes
        .iter()
        .map(|(pid, ppid, name)| (*pid, (*ppid, name.as_str())))
        .collect();
    let own = std::process::id();
    // Las TUI de agente que no cuelgan de Atic ni de este prototipo.
    let pids: Vec<u32> = processes
        .iter()
        .filter(|(_, _, name)| name == agent.exe)
        .map(|(pid, _, _)| *pid)
        .filter(|&pid| {
            ancestors(pid, &parents).all(|(id, name)| {
                id != own && !matches!(name, "atic.exe" | "atic-desktop.exe")
            })
        })
        .collect();
    if pids.is_empty() {
        return Err(crate::i18n::tf("pill.agentsList.notOpen", &[("name", &agent.name)]));
    }
    let windows = top_windows();
    let found: HashSet<isize> = pids
        .iter()
        .filter_map(|&pid| {
            ancestors(pid, &parents)
                .take_while(|(_, name)| *name != "explorer.exe")
                .find_map(|(id, _)| windows.get(&id).copied())
        })
        .collect();
    Ok(found)
}

/// Lo lento de buscar la terminal de un agente, para tomarlo fuera del hilo de
/// la UI: en macOS, los procesos de `ps`. En Windows la foto de procesos es
/// rápida y se toma al buscar.
#[cfg(target_os = "macos")]
type Processes = Vec<(u32, u32, String)>;
#[cfg(not(target_os = "macos"))]
type Processes = ();

#[cfg(target_os = "macos")]
fn processes() -> Processes {
    process_snapshot()
}

#[cfg(not(target_os = "macos"))]
fn processes() -> Processes {}

/// Trae al frente la ventana de la terminal donde corre el agente, si hay
/// una sola posible. `Err` dice por qué no.
#[cfg(windows)]
fn focus_agent(agent: &Agent, _: &Processes) -> Result<(), String> {
    let found = agent_windows(agent)?;
    match found.len() {
        0 => Err(crate::i18n::tf("pill.agentsList.noWindow", &[("name", &agent.name)])),
        1 => {
            let hwnd = *found.iter().next().unwrap_or(&0);
            restore_if_minimized(hwnd);
            crate::paste::force_foreground(hwnd);
            Ok(())
        }
        n => Err(crate::i18n::tf("pill.agentsList.manyWindows", &[("name", &agent.name), ("n", &n)])),
    }
}

/// macOS: los procesos con `ps`, y de ahí hacia arriba hasta la primera app
/// con Dock (Terminal, iTerm, Ghostty, el editor…), que es la que se trae
/// al frente. Una app con varias pestañas sale con la última que se usó.
#[cfg(target_os = "macos")]
fn agent_apps(agent: &Agent, processes: &[(u32, u32, String)]) -> Result<HashSet<i32>, String> {
    let parents: HashMap<u32, (u32, &str)> =
        processes.iter().map(|(pid, ppid, name)| (*pid, (*ppid, name.as_str()))).collect();
    let own = std::process::id();
    let stem = agent.exe.trim_end_matches(".exe");
    let pids: Vec<u32> = processes
        .iter()
        .filter(|(_, _, name)| name == stem)
        .map(|(pid, _, _)| *pid)
        // Los `claude` de Atic Code (hijos del agente de `atic-code`) no tienen
        // terminal: se abren en su conversación, no se traen al frente.
        .filter(|&pid| ancestors(pid, &parents).all(|(id, name)| id != own && name != "atic-desktop" && name != "atic-code"))
        .collect();
    if pids.is_empty() {
        return Err(crate::i18n::tf("pill.agentsList.notOpen", &[("name", &agent.name)]));
    }
    let regular = regular_apps();
    Ok(pids
        .iter()
        .filter_map(|&pid| ancestors(pid, &parents).find_map(|(id, _)| regular.contains(&(id as i32)).then_some(id as i32)))
        .collect())
}

/// Los pids de las apps con Dock.
#[cfg(target_os = "macos")]
fn regular_apps() -> HashSet<i32> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSArray;
    objc2::rc::autoreleasepool(|_| unsafe {
        let workspace: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let apps: Retained<NSArray<AnyObject>> = msg_send![&workspace, runningApplications];
        apps.iter()
            .filter(|app| {
                let policy: isize = msg_send![&**app, activationPolicy];
                policy == 0
            })
            .map(|app| msg_send![&*app, processIdentifier])
            .collect()
    })
}

#[cfg(target_os = "macos")]
fn focus_agent(agent: &Agent, processes: &Processes) -> Result<(), String> {
    let found = agent_apps(agent, processes)?;
    match found.len() {
        0 => Err(crate::i18n::tf("pill.agentsList.noWindow", &[("name", &agent.name)])),
        1 => {
            crate::paste::force_foreground(*found.iter().next().unwrap_or(&0) as isize);
            Ok(())
        }
        n => Err(crate::i18n::tf("pill.agentsList.manyApps", &[("name", &agent.name), ("n", &n)])),
    }
}

#[cfg(target_os = "macos")]
fn process_snapshot() -> Vec<(u32, u32, String)> {
    let out = std::process::Command::new("ps").args(["-axww", "-o", "pid=,ppid=,comm="]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            let exe = parts.collect::<Vec<_>>().join(" ");
            let name = exe.rsplit('/').next().unwrap_or(&exe).to_lowercase();
            Some((pid, ppid, name))
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn focus_agent(agent: &Agent, _: &Processes) -> Result<(), String> {
    Err(crate::i18n::tf("pill.agentsList.notOpen", &[("name", &agent.name)]))
}

/// Si el usuario está mirando la terminal de ese agente ahora mismo: un turno
/// que termina delante de él no necesita avisarle (`tray.rs`).
#[cfg(windows)]
pub(crate) fn agent_in_front(agent: usize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let front = unsafe { GetForegroundWindow() } as isize;
    front != 0 && agent_windows(&AGENTS[agent]).is_ok_and(|found| found.contains(&front))
}

#[cfg(target_os = "macos")]
pub(crate) fn agent_in_front(agent: usize) -> bool {
    let Some(front) = crate::paste::dictation_target() else {
        return false;
    };
    agent_apps(&AGENTS[agent], &process_snapshot()).is_ok_and(|found| found.contains(&(front as i32)))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn agent_in_front(_: usize) -> bool {
    false
}

/// El proceso y sus padres, en orden.
fn ancestors<'a>(
    pid: u32,
    parents: &'a HashMap<u32, (u32, &'a str)>,
) -> impl Iterator<Item = (u32, &'a str)> + 'a {
    let mut current = Some(pid);
    let mut seen = HashSet::new();
    std::iter::from_fn(move || {
        let pid = current.take()?;
        if !seen.insert(pid) {
            return None;
        }
        let (ppid, name) = *parents.get(&pid)?;
        if ppid != 0 && ppid != pid {
            current = Some(ppid);
        }
        Some((pid, name))
    })
}

/// OpenCode (su SQLite) y Cursor (sus procesos), con las reglas de Atic
/// (`atic_agents`). No tienen JSONL que seguir línea a línea.
fn others(now: i64) -> Vec<Session> {
    use atic_agents::seen::{Seen, SeenStatus};
    let session = |agent: usize, seen: Seen| {
        let status = match seen.status {
            SeenStatus::Working => Status::Working,
            SeenStatus::Ready => Status::Ready,
            SeenStatus::Idle => return None,
        };
        Some(Session {
            id: seen.id,
            agent,
            cwd: seen.cwd,
            status,
            preview: seen.preview,
            activity: None,
            updated: seen.updated,
            role: None,
        })
    };
    let mut out = Vec::new();
    if let Some(db) = atic_agents::opencode::db_path().filter(|path| path.exists()) {
        out.extend(
            atic_agents::opencode::sessions(&db, now, &HashSet::new())
                .into_iter()
                .filter_map(|seen| session(OPENCODE, seen)),
        );
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        use atic_agents::cursor;
        // Un `cursor-agent` hijo del IDE no es el TUI. En macOS los procesos
        // van sin `.exe` (`process_snapshot` los da en minúsculas).
        let (exe, ide) = if cfg!(windows) { (cursor::EXE, "cursor.exe") } else { ("cursor-agent", "cursor") };
        let pids = cursor::pids_outside(&process_snapshot(), exe, &[ide]);
        if !pids.is_empty() {
            let cwd = cursor::acp_root().and_then(|root| cursor::recent_cwd(&root));
            out.extend(
                cursor::sessions(&pids, cwd.as_deref(), now)
                    .into_iter()
                    .filter_map(|seen| session(CURSOR, seen)),
            );
        }
    }
    out
}

/// (pid, ppid, ejecutable en minúsculas) de todos los procesos.
#[cfg(windows)]
pub(crate) fn process_snapshot() -> Vec<(u32, u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                out.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}

/// La primera ventana de usuario (visible, sin dueño, con título) de cada pid.
#[cfg(windows)]
fn top_windows() -> HashMap<u32, isize> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
        GW_OWNER,
    };
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
        let found = &mut *(data as *mut HashMap<u32, isize>);
        if IsWindowVisible(hwnd) != 0
            && GetWindow(hwnd, GW_OWNER).is_null()
            && GetWindowTextLengthW(hwnd) > 0
        {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            found.entry(pid).or_insert(hwnd as isize);
        }
        1
    }
    let mut found = HashMap::new();
    unsafe {
        EnumWindows(Some(each), &mut found as *mut _ as LPARAM);
    }
    found
}

#[cfg(windows)]
fn restore_if_minimized(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindow, SW_RESTORE};
    unsafe {
        if IsIconic(hwnd as _) != 0 {
            ShowWindow(hwnd as _, SW_RESTORE);
        }
    }
}

// --- Panel ------------------------------------------------------------------

struct Colors {
    text: Hsla,
    muted: Hsla,
    faint: Hsla,
    working: Hsla,
    ready: Hsla,
    claude: Hsla,
    /// El esquema de la pill en Expressive; `None` en Atic.
    m3: Option<gpui_m3::Scheme>,
}

impl Colors {
    /// Los del estilo de la pill: en Expressive, los roles de su esquema (el
    /// color de Claude sigue siendo el suyo).
    fn current() -> Self {
        match crate::pill_look::content_scheme() {
            Some(s) => Self {
                text: s.on_surface,
                muted: s.on_surface_variant,
                faint: s.on_surface_variant,
                working: s.warning,
                ready: s.success,
                claude: rgb(0xd97757).into(),
                m3: Some(s),
            },
            None => Self {
                text: rgb(0xf0f0ea).into(),
                muted: rgb(0x9a9a90).into(),
                faint: rgb(0x6e6e66).into(),
                working: rgb(0xe8b04b).into(),
                ready: rgb(0x6cc48a).into(),
                claude: rgb(0xd97757).into(),
                m3: None,
            },
        }
    }
}

pub struct AgentsPanel {
    focus: FocusHandle,
    /// El chat rápido con Atic Code (`notch_chat.rs`): su alto y si hay una
    /// conversación, leídos cada vez que cambia.
    chat: Entity<crate::notch_chat::NotchChat>,
    chat_h: f32,
    chat_active: bool,
    _chat_subs: [gpui::Subscription; 2],
    sessions: Vec<Session>,
    /// Lo último que pasó (un error, «no sé cuál ventana es»), en el pie.
    notice: Option<SharedString>,
    pub pinned: bool,
    /// El tope de alto del panel: en un costado, casi toda la pantalla (lo
    /// pone la pill); si no, el de siempre.
    pub max_height: Option<f32>,
    /// Lo que espera al usuario: turnos terminados y permisos (`tray.rs`).
    inbox: crate::tray::Inbox,
    /// Lo que suena (`media.rs`): si hay algo, el pie lleva su mini reproductor.
    pub media: Option<crate::media::Media>,
    /// El mensaje rápido a las conversaciones de Atic Code por revisar.
    composer: Entity<TextInput>,
    /// El mensaje del celular que se está contestando (id de la fila) y dónde
    /// se escribe la respuesta.
    reply: Option<u64>,
    reply_input: Entity<TextInput>,
    /// La sección «Celular»: el mismo panel con solo lo del celular (avisos y
    /// llamada). Sin ella, Agentes no los muestra.
    phone_mode: bool,
    /// «Vincular y permisos» del Celular (`phone_setup.rs`): lo que mide, si
    /// hay algún celular vinculado (sin ninguno se muestra sola) y si se pidió
    /// con el botón de la franja.
    setup: Entity<crate::phone_setup::PhoneSetup>,
    setup_h: f32,
    phone_paired: bool,
    setup_open: bool,
    _setup_sub: gpui::Subscription,
    /// Pantalla, cámara, micrófono y mouse del celular, arriba de sus avisos (`phone_use.rs`).
    phone_use: Entity<crate::phone_use::PhoneUseView>,
    phone_use_h: f32,
    _phone_use_sub: gpui::Subscription,
    /// «Computadores» del Celular (`computers_notch.rs`): el mouse y el teclado
    /// compartidos con otro computador. Se pide con su botón de la franja, o
    /// la abre la pill cuando otro equipo pide vincularse.
    computers: Entity<crate::computers_notch::ComputersNotch>,
    computers_h: f32,
    computers_open: bool,
    _computers_sub: gpui::Subscription,
    /// «Buscar celular» lo tiene sonando. El celular no avisa cuando para:
    /// se vuelve a «Buscar» al minuto, lo que dura allá. `ring_seq` descarta
    /// el regreso de un toque anterior.
    ringing: bool,
    ring_seq: u64,
    /// La miniatura de «Recibido del celular» apretada y dónde: si se mueve, es arrastre.
    received_press: Option<(usize, Point<Pixels>)>,
    received_dragged: bool,
    /// Las consolas de la demo de la bandeja (`tray::Inbox::demo_consoles`).
    consoles: usize,
    /// Las sesiones que viven en una conversación de Atic Code (se relee cada
    /// segundo): esas filas abren su chat en vez de buscar una terminal.
    code_links: Vec<crate::code::link::ChatLink>,
    /// El scroll del cuerpo con «Por revisar» y «En curso».
    list_scroll: gpui::ScrollHandle,
    colors: Colors,
}

impl EventEmitter<AgentsEvent> for AgentsPanel {}

impl Focusable for AgentsPanel {
    /// Con una respuesta en curso, el foco va a su campo: abrir el notch para
    /// contestar deja escribiendo de una.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.reply.is_some() {
            self.reply_input.focus_handle(cx)
        } else if !self.phone_mode {
            // Abrir Agentes deja escribiendo en el chat con Atic Code.
            self.chat.read(cx).composer.focus_handle(cx)
        } else {
            self.focus.clone()
        }
    }
}

impl AgentsPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::refresh_loop(Arc::new(Mutex::new(Watch::default())), cx);
        let composer = cx.new(|cx| {
            TextInput::new(
                crate::i18n::t("pill.agentsList.quickMessage"),
                rgb(0xf0f0ea).into(),
                rgb(0x9a9a90).into(),
                rgb(0xf0f0ea).into(),
                cx,
            )
        });
        let reply_input = cx.new(|cx| {
            TextInput::new(crate::i18n::t("pill.agentsList.replyPlaceholder"), rgb(0xf0f0ea).into(), rgb(0x9a9a90).into(), rgb(0xf0f0ea).into(), cx)
        });
        // `PILL_TRAY_SEND=texto`: a los 5 s lo manda como mensaje rápido, para
        // probar el camino hasta el espacio sin teclear.
        if let Ok(text) = std::env::var("PILL_TRAY_SEND") {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let _ = this.update(cx, |panel, cx| {
                    panel.composer.update(cx, |input, cx| input.set_text(text, cx));
                    panel.send(cx);
                });
            })
            .detach();
        }
        let chat = cx.new(crate::notch_chat::NotchChat::new);
        let chat_subs = [
            cx.observe(&chat, |panel, chat, cx| {
                let chat = chat.read(cx);
                panel.chat_h = chat.height();
                panel.chat_active = chat.active();
                cx.notify();
            }),
            cx.subscribe(&chat, |_, _, event: &crate::notch_chat::NotchChatEvent, cx| match event {
                crate::notch_chat::NotchChatEvent::Resume { session, cwd, title } => cx.emit(AgentsEvent::CodeResume {
                    session: session.clone(),
                    cwd: cwd.clone(),
                    title: title.clone(),
                }),
            }),
        ];
        let chat_h = chat.read(cx).height();
        let setup = cx.new(crate::phone_setup::PhoneSetup::new);
        let (setup_h, phone_paired) = { let s = setup.read(cx); (s.height(), s.paired()) };
        let setup_sub = cx.observe(&setup, |panel, setup, cx| {
            let setup = setup.read(cx);
            panel.setup_h = setup.height();
            panel.phone_paired = setup.paired();
            panel.sync_setup(cx);
            cx.notify();
        });
        let phone_use = cx.new(|cx| crate::phone_use::PhoneUseView::new(crate::phone_use::Place::Notch, cx));
        let phone_use_sub = cx.observe(&phone_use, |panel, phone_use, cx| {
            panel.phone_use_h = phone_use.read(cx).height();
            cx.notify();
        });
        let computers = cx.new(crate::computers_notch::ComputersNotch::new);
        let computers_h = computers.read(cx).height();
        let computers_sub = cx.observe(&computers, |panel, computers, cx| {
            panel.computers_h = computers.read(cx).height();
            cx.notify();
        });
        Self {
            focus: cx.focus_handle(),
            chat,
            chat_h,
            chat_active: false,
            _chat_subs: chat_subs,
            sessions: Vec::new(),
            notice: None,
            pinned: false,
            max_height: None,
            inbox: crate::tray::Inbox::from_env(),
            media: None,
            composer,
            reply: None,
            reply_input,
            phone_mode: false,
            setup,
            setup_h,
            phone_paired,
            setup_open: false,
            _setup_sub: setup_sub,
            phone_use,
            phone_use_h: 0.0,
            _phone_use_sub: phone_use_sub,
            computers,
            computers_h,
            computers_open: false,
            _computers_sub: computers_sub,
            ringing: false,
            ring_seq: 0,
            received_press: None,
            received_dragged: false,
            consoles: 0,
            code_links: Vec::new(),
            list_scroll: gpui::ScrollHandle::new(),
            colors: Colors::current(),
        }
    }

    /// Lee las sesiones cada segundo, aunque el notch esté cerrado: así al
    /// abrirlo ya están al día. Solo se leen las líneas nuevas.
    fn refresh_loop(watch: Arc<Mutex<Watch>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            let watch = watch.clone();
            let sessions = cx
                .background_spawn(async move {
                    watch.lock().map(|mut w| w.tick(now_secs())).unwrap_or_default()
                })
                .await;
            if this
                .update(cx, |panel, cx| {
                    // Un turno de Atic Code se está mirando si su conversación está a
                    // la vista; ahí no hay terminal que buscar (ni `ps` en macOS).
                    let links = crate::code::link::chat_links(cx);
                    // Solo lo que vive en Atic Code: las sesiones de Claude,
                    // Codex u otros en terminales sueltas ya no se muestran.
                    let sessions: Vec<Session> = sessions
                        .into_iter()
                        .filter_map(|mut session| {
                            let link = crate::code::link::link_for(&links, &session.id)?;
                            mark_waiting(&mut session, link.waiting.as_deref());
                            session.role = link.role.clone();
                            Some(session)
                        })
                        .collect();
                    // P1: el hijo con padre vivo no deja fila (su resultado ya lo
                    // tiene el orquestador); ver al padre o a la raíz cuenta como
                    // verlo. El fallo de un hijo no viaja en la sesión: lo cubre
                    // el aviso del sistema (`notify.rs`).
                    let in_front = |session: &Session| match crate::code::link::link_for(&links, &session.id) {
                        Some(link) => {
                            crate::code::link::viewing_root(link, &links) || !crate::code::link::notifies(link, &links)
                        }
                        None => agent_in_front(session.agent),
                    };
                    panel.inbox.observe(&sessions, now_secs(), &in_front);
                    panel.code_links = links.clone();
                    let waiting = crate::agent_prompts::waiting();
                    panel.inbox.sync_prompts(&waiting, now_secs());
                    panel.inbox.sync_phone(&crate::phone::alerts(), now_secs());
                    if let Some(result) = crate::phone::take_send_result() {
                        panel.notice = Some(result.into());
                    }
                    // Una versión nueva de Atic también avisa en la bandeja.
                    panel.inbox.sync_update(crate::updater::available().map(|u| u.version).as_deref(), now_secs());
                    let now = now_secs();
                    panel.inbox.sync_disk(crate::system::low_disk::pending(), now);
                    panel.inbox.sync_asks(now, || {
                        if crate::headcount::take_due(now) {
                            Some(tray::Kind::Headcount)
                        } else {
                            crate::star::take_due(now).then_some(tray::Kind::Star)
                        }
                    });
                    crate::phone::set_agents(&sessions, &waiting, &links);
                    // Lo que el celular mira y no deja archivo (los agentes ACP).
                    crate::code::link::publish_watched(cx);
                    panel.sessions = sessions;
                    panel.consoles = panel.inbox.demo_consoles();
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
            cx.background_executor().timer(REFRESH_EVERY).await;
        })
        .detach();
    }

    /// Al abrir: sin el aviso de la vez anterior.
    /// Archivos soltados sobre el chat (desde el Portapapeles de al lado).
    pub fn chat_attach(&mut self, paths: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.attach(paths, cx));
    }

    /// Texto soltado sobre el chat: se suma a lo que haya en su campo.
    pub fn chat_insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.insert_text(text, cx));
    }

    /// El panel no se cierra al hacer clic fuera: fijado, o con Atic Code
    /// respondiendo en el chat (se puede ir a otra app mientras tanto).
    pub fn holds_open(&self, cx: &App) -> bool {
        self.pinned
            || self.chat.read(cx).busy()
            || (self.phone_setup_shown() && self.setup.read(cx).holds_open())
            || (self.computers_shown() && self.computers.read(cx).holds_open())
    }

    /// Si hay algún celular vinculado: sin ninguno, el vistazo invita a vincular.
    pub fn phone_paired(&self) -> bool {
        self.phone_paired
    }

    /// En Celular se ve «Vincular y permisos» en vez de los avisos: pedida con
    /// su botón, o sola si todavía no hay ningún celular vinculado.
    fn phone_setup_shown(&self) -> bool {
        self.phone_mode && !self.computers_open && (self.setup_open || !self.phone_paired)
    }

    /// En Celular se ve «Computadores» en vez de los avisos (y de «Vincular y
    /// permisos»): pedida con su botón o abierta por la pill.
    fn computers_shown(&self) -> bool {
        self.phone_mode && self.computers_open
    }

    /// Le avisa a cada vista si está a la vista (solo entonces lee el estado).
    fn sync_setup(&mut self, cx: &mut Context<Self>) {
        let shown = self.phone_setup_shown();
        if self.setup.read(cx).is_visible() != shown {
            self.setup.update(cx, |setup, cx| setup.set_visible(shown, cx));
        }
        let shown = self.computers_shown();
        if self.computers.read(cx).is_visible() != shown {
            self.computers.update(cx, |computers, cx| computers.set_visible(shown, cx));
        }
        let shown = self.phone_mode && !self.phone_setup_shown() && !self.computers_shown();
        if self.phone_use.read(cx).is_visible() != shown {
            self.phone_use.update(cx, |phone_use, cx| phone_use.set_visible(shown, cx));
        }
        // Su alto ya, como el de Computadores: el notch nace con él.
        self.phone_use_h = if shown { self.phone_use.read(cx).height() } else { 0.0 };
    }

    fn toggle_setup(&mut self, cx: &mut Context<Self>) {
        self.setup_open = !self.setup_open;
        self.sync_setup(cx);
        cx.notify();
    }

    /// Abre «Computadores» (la pill, cuando otro equipo pide vincularse).
    /// Llamarlo después de abrir el Celular: `reset` la cierra.
    pub fn show_computers(&mut self, cx: &mut Context<Self>) {
        self.computers_open = true;
        self.setup_open = false;
        self.sync_setup(cx);
        // Su alto ya, con el estado recién leído (`observe` llega después):
        // así el notch nace con el alto de Computadores.
        self.computers_h = self.computers.read(cx).height();
        cx.notify();
    }

    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        // Al abrir el Celular se ven los avisos; un QR de la vez anterior ya no sirve.
        self.setup_open = false;
        self.computers_open = false;
        self.setup.update(cx, |setup, cx| setup.cancel_qr(cx));
        self.sync_setup(cx);
        self.chat.update(cx, |chat, cx| chat.refresh(cx));
        cx.notify();
    }

    /// Las sesiones de «En curso», con su lugar en `sessions`. Las que ya están
    /// en «Por revisar» no se repiten, y caben las que dejen los demás bloques
    /// dentro del alto máximo del notch.
    fn running_rows(&self) -> Vec<(usize, &Session)> {
        // Todas: las que no caben en el alto del notch se ven con el scroll
        // del cuerpo de las listas (`render`).
        self.sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| !self.inbox.has_session(&session.id))
            .collect()
    }

    /// Lo que mide «Por revisar» sin su título.
    /// Las filas de la bandeja de esta sección: lo del celular en «Celular», lo
    /// demás en Agentes.
    fn shown_items(&self) -> Vec<tray::Item> {
        self.inbox.ordered().into_iter().filter(|item| item.phone.is_some() == self.phone_mode).collect()
    }

    /// Agentes o «Celular» (al abrir una u otra en el notch).
    pub fn set_phone_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.phone_mode != on {
            self.phone_mode = on;
            if !on {
                self.reply = None;
            }
            self.sync_setup(cx);
            cx.notify();
        }
    }

    /// Clic en algo recibido del celular: al portapapeles (la foto, o el archivo).
    fn copy_received(&mut self, path: &Path, cx: &mut Context<Self>) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.notice = Some(match crate::phone::copy_received(path) {
            Ok(()) => crate::i18n::tf("pill.agentsList.receivedCopied", &[("name", &name)]).into(),
            Err(error) => {
                tracing::warn!(%error, "no se pudo copiar lo recibido del celular");
                crate::i18n::t("pill.agentsList.receivedCopyFailed").into()
            }
        });
        cx.notify();
    }

    /// «Recibido del celular»: lo último que llegó con Compartir. Clic lo copia,
    /// arrastrarlo lo suelta en otra app y «Carpeta» abre Descargas/Atic.
    fn render_received(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = crate::phone::received();
        let latest = files.first()?.clone();
        let (text, muted, faint) = (self.colors.text, self.colors.muted, self.colors.faint);
        let header = div()
            .h(px(HEADER_H))
            .flex_none()
            .flex()
            .items_end()
            .justify_between()
            .pb(px(4.))
            .px(px(SIDE_PAD + 8.))
            .small_text(10.)
            .text_color(faint)
            .child(crate::i18n::t("pill.agentsList.headerReceived"))
            .child(
                div()
                    .id("received-folder")
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _, _| {
                        let _ = crate::paths::reveal(&latest);
                    })
                    .fx("received-folder", move |el, h| {
                        let fg = h.mix(faint, text);
                        el.text_color(fg)
                            .child(svg().path("icons/folder-open.svg").size(px(11.)).text_color(fg))
                            .child(crate::i18n::t("pill.agentsList.receivedFolder"))
                    }),
            );
        // Solo las que caben, como en «Enviado al celular»: la última quedaba cortada
        // en la orilla. Las demás siguen en «Carpeta».
        let tiles = files.into_iter().take(7).enumerate().map(|(index, path)| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let inner = if crate::phone::is_image(&path) {
                img(path.clone()).size_full().object_fit(ObjectFit::Cover).into_any_element()
            } else {
                let ext = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .small_text(9.)
                    .text_color(muted)
                    .child(svg().path("icons/file.svg").size(px(16.)).text_color(muted))
                    .child(div().max_w_full().truncate().child(SharedString::from(ext)))
                    .into_any_element()
            };
            let clicked = path.clone();
            div()
                .id(("received", index))
                .size(px(RECEIVED_TILE))
                .flex_none()
                .rounded(px(10.))
                .overflow_hidden()
                .bg(text.opacity(0.08))
                .cursor_pointer()
                .tooltip(crate::hover::tip_text(name.into()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |panel, event: &MouseDownEvent, _, _| {
                        panel.received_press = Some((index, event.position));
                        panel.received_dragged = false;
                    }),
                )
                .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, _, cx| panel.maybe_drag_received(event, cx)))
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.received_press = None;
                    if !panel.received_dragged {
                        panel.copy_received(&clicked, cx);
                    }
                }))
                .child(inner)
        });
        Some(
            div()
                .h(px(RECEIVED_H))
                .flex_none()
                .flex()
                .flex_col()
                .child(header)
                .child(div().flex().gap(px(6.)).px(px(SIDE_PAD + 8.)).children(tiles))
                .into_any_element(),
        )
    }

    /// «Enviado al celular» se ve con algo enviado o un celular que recibe archivos (la ficha
    /// para mandar va primera).
    fn shows_sent(&self) -> bool {
        crate::phone::can_send_files() || !crate::phone::sent().is_empty()
    }

    /// «Enviado al celular»: primero «Enviar» (el selector de archivos) y después lo último que
    /// se mandó; clic muestra el archivo en su carpeta. Soltar archivos sobre el panel también los manda.
    fn render_sent(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.shows_sent() {
            return None;
        }
        let (text, muted, faint) = (self.colors.text, self.colors.muted, self.colors.faint);
        let header = div()
            .h(px(HEADER_H))
            .flex_none()
            .flex()
            .items_end()
            .pb(px(4.))
            .px(px(SIDE_PAD + 8.))
            .small_text(10.)
            .text_color(faint)
            .child(crate::i18n::t("pill.agentsList.headerSent"));
        let can_send = crate::phone::can_send_files();
        let send = can_send.then(|| {
            div()
                .id("sent-add")
                .size(px(RECEIVED_TILE))
                .flex_none()
                .cursor_pointer()
                .tooltip(crate::hover::tip(crate::i18n::t("pill.phoneSetup.sendFile")))
                .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| panel.send_files(cx)))
                .child(crate::hover::hover_fx("sent-add-fx", move |h| {
                    let inset = 2.0 * h.press;
                    let fg = h.mix(muted, text);
                    div()
                        .size_full()
                        .relative()
                        .child(
                            div()
                                .absolute()
                                .inset(px(inset))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(3.))
                                .rounded(px(10. - inset))
                                .border_1()
                                .border_dashed()
                                .border_color(text.opacity(0.18 + 0.12 * h.t))
                                .bg(text.opacity(0.04 * h.t))
                                .small_text(9.)
                                .text_color(fg)
                                .child(svg().path("icons/plus.svg").size(px(16.)).text_color(fg))
                                .child(crate::i18n::t("pill.agentsList.sendTile")),
                        )
                        .into_any_element()
                }))
        });
        let tiles = crate::phone::sent().into_iter().take(if can_send { 6 } else { 7 }).enumerate().map(|(index, path)| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let inner = if crate::phone::is_image(&path) {
                img(path.clone()).size_full().object_fit(ObjectFit::Cover).into_any_element()
            } else {
                let ext = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .small_text(9.)
                    .text_color(muted)
                    .child(svg().path("icons/file.svg").size(px(16.)).text_color(muted))
                    .child(div().max_w_full().truncate().child(SharedString::from(ext)))
                    .into_any_element()
            };
            div()
                .id(("sent", index))
                .size(px(RECEIVED_TILE))
                .flex_none()
                .rounded(px(10.))
                .overflow_hidden()
                .bg(text.opacity(0.08))
                .cursor_pointer()
                .tooltip(crate::hover::tip_text(name.into()))
                .on_click(move |_: &ClickEvent, _, _| {
                    let _ = crate::paths::reveal(&path);
                })
                .child(inner)
        });
        Some(
            div()
                .h(px(RECEIVED_H))
                .flex_none()
                .flex()
                .flex_col()
                .child(header)
                .child(div().flex().gap(px(6.)).px(px(SIDE_PAD + 8.)).children(send).children(tiles))
                .into_any_element(),
        )
    }

    /// Archivos soltados sobre el panel Celular: van al celular conectado.
    fn send_dropped(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let files: Vec<PathBuf> = paths.into_iter().filter(|path| path.is_file()).collect();
        if files.is_empty() {
            return;
        }
        let sent = files.into_iter().fold(0, |n, path| n + usize::from(crate::phone::send_file(path)));
        let key = if sent > 0 { "pill.phoneSetup.sending" } else { "pill.phoneSetup.sendNoPhone" };
        self.notice = Some(crate::i18n::t(key).into());
        cx.notify();
    }

    fn maybe_drag_received(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((index, origin)) = self.received_press else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            self.received_press = None;
            return;
        }
        let delta = event.position - origin;
        if f32::from(delta.x).hypot(f32::from(delta.y)) < DRAG_THRESHOLD {
            return;
        }
        self.received_press = None;
        self.received_dragged = true;
        if let Some(path) = crate::phone::received().into_iter().nth(index) {
            cx.emit(AgentsEvent::DragFile(path));
        }
    }

    /// «Foto con el celular»: el celular abre su cámara y la foto llega al portapapeles.
    fn take_photo(&mut self, cx: &mut Context<Self>) {
        let key = if crate::phone::take_photo() { "pill.agentsList.photoAsked" } else { "pill.agentsList.photoNoPhone" };
        self.notice = Some(crate::i18n::t(key).into());
        cx.notify();
    }

    /// «Enviar archivo»: el selector de archivos y, lo elegido, al celular conectado.
    fn send_files(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(crate::i18n::t("pill.phoneSetup.sendFile").into()),
        });
        cx.spawn(async move |panel, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let sent = paths.into_iter().fold(0, |n, path| n + usize::from(crate::phone::send_file(path)));
            let _ = panel.update(cx, |panel, cx| {
                let key = if sent > 0 { "pill.phoneSetup.sending" } else { "pill.phoneSetup.sendNoPhone" };
                panel.notice = Some(crate::i18n::t(key).into());
                cx.notify();
            });
        })
        .detach();
    }

    /// Hace sonar los celulares conectados, o los calla.
    fn toggle_ring(&mut self, cx: &mut Context<Self>) {
        let on = !self.ringing;
        let devices = crate::phone::status().devices.into_iter().filter(|(_, _, connected)| *connected);
        let sent = devices.fold(false, |any, (id, _, _)| crate::phone::ring_phone(&id, on) | any);
        if on && !sent {
            self.notice = Some(crate::i18n::t("pill.agentsList.phoneNoRing").into());
            cx.notify();
            return;
        }
        self.ringing = on;
        self.ring_seq += 1;
        if on {
            let seq = self.ring_seq;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RING_FOR).await;
                let _ = this.update(cx, |panel, cx| {
                    if panel.ring_seq == seq {
                        panel.ringing = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn pending_height(&self) -> f32 {
        let items = self.shown_items();
        if items.is_empty() {
            return EMPTY_H;
        }
        let max = self.inbox_rows();
        let rows: f32 = items.iter().take(max).map(|item| tray::row_height(item.kind)).sum();
        rows + if items.len() > max { MORE_H } else { 0.0 }
    }

    /// Las filas de la bandeja que caben: menos con los botones de uno o dos celulares arriba,
    /// para que el panel no pase de su alto.
    fn inbox_rows(&self) -> usize {
        match (self.phone_use_h / crate::phone_use::BLOCK_H).round() as usize {
            0 => MAX_INBOX_ROWS,
            1 => MAX_INBOX_ROWS - 1,
            _ => MAX_INBOX_ROWS - 3,
        }
    }

    /// Lo del notch que no es «En curso»: franja, bandeja, «Nuevo» y pie.
    fn fixed_height(&self) -> f32 {
        BAND_H
            + self.reply_height()
            + HEADER_H
            + self.pending_height()
            + HEADER_H
            + self.chat_h
            + self.player_height()
            + FOOTER_H
            + SIDE_PAD
    }

    /// La conversación de Atic Code donde vive esa sesión, si es de Atic Code.
    fn chat_of(&self, session: &str) -> Option<String> {
        crate::code::link::link_for(&self.code_links, session).map(|link| link.key.clone())
    }

    /// Las conversaciones de Atic Code por revisar: el mensaje rápido también les
    /// llega, como respuesta a su turno.
    fn code_targets(&self) -> Vec<(u64, String)> {
        let mut targets: Vec<(u64, String)> = Vec::new();
        for item in self.inbox.ordered() {
            let tray::Origin::Session(session) = &item.origin else {
                continue;
            };
            if let Some(key) = self.chat_of(session) {
                if !targets.iter().any(|(_, k)| *k == key) {
                    targets.push((item.id, key));
                }
            }
        }
        targets
    }



    /// Enter en el mensaje rápido: va a las conversaciones de Atic Code por revisar.
    fn send(&mut self, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let mut sent = 0;
        for (id, key) in self.code_targets() {
            if crate::code::link::send_to_chat(cx, &key, &text) {
                sent += 1;
                // Ya tiene respuesta: su fila se va.
                self.inbox.accept(id);
            }
        }
        println!("bandeja → mensaje a {sent} agentes: {text}");
        self.notice = Some(if sent == 0 {
            crate::i18n::t("pill.agentsList.noAgentsOpen").into()
        } else {
            self.composer.update(cx, |input, cx| input.clear(cx));
            crate::i18n::tf(
                if sent == 1 { "pill.agentsList.sentOne" } else { "pill.agentsList.sentMany" },
                &[("sent", &sent)],
            )
            .into()
        });
        cx.notify();
    }


    /// Lo que suena ahora, si algo suena (o quedó en pausa).
    fn track(&self) -> Option<crate::media::Track> {
        self.media.as_ref()?.track()
    }

    fn player_height(&self) -> f32 {
        if self.track().is_some() {
            PLAYER_H + PLAYER_GAP
        } else {
            0.0
        }
    }

    /// El mini reproductor: lo que suena y anterior, pausa o siguiente. La
    /// música no desaparece al abrir el notch en Agentes. «Ahora suena» entero
    /// sigue en la carátula del tab.
    fn render_player(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::media::Control;
        let track = self.track()?;
        let (text, muted) = (self.colors.text, self.colors.muted);
        let cream = crate::pill_look::ink(0xe8e8e0);
        let ink = crate::pill_look::ink(0x1a1a18);
        let art = match track.art.clone() {
            Some(art) => img(art).size(px(28.)).flex_none().rounded(px(6.)).into_any_element(),
            None => div()
                .size(px(28.))
                .flex_none()
                .rounded(px(6.))
                .bg(text.opacity(0.08))
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path("icons/audio-lines.svg").size(px(14.)).text_color(muted))
                .into_any_element(),
        };
        let button = |id: &'static str,
                      icon: &'static str,
                      size: f32,
                      big: bool,
                      control: fn() -> Control,
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .size(px(size))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(size / 2.))
                .cursor_pointer()
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(media) = &panel.media {
                        media.control(control());
                    }
                    cx.notify();
                }))
                .child(svg().path(icon).size(px(15.)).text_color(if big { ink } else { text }))
                .hover_bg(
                    id,
                    if big { cream } else { text.opacity(0.0) },
                    if big { cream.opacity(0.86) } else { text.opacity(0.1) },
                )
        };
        let progress = track
            .position_now()
            .map(|(pos, end)| (pos / end.max(1.0)).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        // El artista y la app que suena; lo que no se sepa, no deja un « · » colgando.
        let source = crate::media::source_label(&track.source);
        let by = [track.artist.as_str(), source.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        Some(
            div()
                .relative()
                .h(px(PLAYER_H))
                .flex_none()
                .mx(px(SIDE_PAD))
                .mt(px(PLAYER_GAP))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(12.))
                .bg(text.opacity(0.05))
                .child(art)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().truncate().text_size(px(12.)).child(SharedString::from(track.title.clone())))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(muted)
                                .child(SharedString::from(by)),
                        ),
                )
                .child(button("tray-prev", "icons/skip-back.svg", 28., false, || Control::Previous, cx))
                .child(button(
                    "tray-toggle",
                    if track.playing { "icons/pause.svg" } else { "icons/play.svg" },
                    32.,
                    true,
                    || Control::Toggle,
                    cx,
                ))
                .child(button("tray-next", "icons/skip-forward.svg", 28., false, || Control::Next, cx))
                // La línea de progreso, al pie de la franja, bajo el título.
                .child(
                    div()
                        .absolute()
                        .left(px(46.))
                        .right(px(116.))
                        .bottom(px(0.))
                        .h(px(2.))
                        .rounded(px(1.))
                        .bg(text.opacity(0.12))
                        .child(div().h(px(2.)).rounded(px(1.)).bg(text).w(gpui::relative(progress))),
                )
                .into_any_element(),
        )
    }

    /// Lo que espera al usuario, para los contadores del tab y el vistazo.
    pub fn inbox(&self) -> &tray::Inbox {
        &self.inbox
    }

    /// «Ver»: lleva al frente la terminal del agente de esa fila y la descarta.
    /// Dice si lo logró; si no, el motivo queda en el pie.
    pub fn tray_view(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(item) = self.inbox.get(id).cloned() else {
            return false;
        };
        if item.origin == tray::Origin::Demo {
            println!("bandeja → ver: {}", item.title);
            self.inbox.accept(id);
            cx.notify();
            return true;
        }
        // Un turno de Atic Code: se abre su conversación.
        if let Some(key) = match &item.origin {
            tray::Origin::Session(session) => self.chat_of(session),
            _ => None,
        } {
            self.inbox.accept(id);
            cx.emit(AgentsEvent::CodeChat(key));
            cx.notify();
            return true;
        }
        let item_id = id;
        let title = item.title.clone();
        let agent = item.agent;
        let session = match &item.origin {
            tray::Origin::Session(session) => self
                .sessions
                .iter()
                .find(|s| &s.id == session)
                .map(|s| (session.clone(), std::path::PathBuf::from(&s.cwd))),
            _ => None,
        };
        self.focus_terminal(item.agent, cx, move |panel, result, cx| {
            match result {
                Ok(()) => {
                    panel.inbox.accept(id);
                    cx.emit(AgentsEvent::Left);
                }
                // Sin terminal propia: la sesión vive en Atic Code (un Claude de
                // consola real sí la tendría). Se abre su conversación.
                Err(_) if session.is_some() && agent == CLAUDE => {
                    if let Some((id, cwd)) = session {
                        panel.inbox.accept(item_id);
                        cx.emit(AgentsEvent::CodeResume { session: id, cwd, title });
                    }
                }
                Err(error) => {
                    panel.notice = Some(error.into());
                    cx.emit(AgentsEvent::Explain);
                }
            }
            cx.notify();
        });
        true
    }

    /// «Abrir en el PC» desde el celular, para un agente de consola: su
    /// terminal al frente. `false` si la sesión no está en el notch.
    pub fn focus_session_terminal(&mut self, session: &str, cx: &mut Context<Self>) -> bool {
        let Some(agent) = self.sessions.iter().find(|s| s.id == session).map(|s| s.agent) else {
            return false;
        };
        self.focus_terminal(agent, cx, |_, result, _| {
            if let Err(error) = result {
                tracing::warn!(%error, "celular: no se pudo traer la terminal del agente");
            }
        });
        true
    }

    /// Trae al frente la terminal del agente sin trabar la UI: lo lento (en
    /// macOS, `ps`) corre aparte y el resultado llega a `done`.
    fn focus_terminal(
        &mut self,
        agent: usize,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<(), String>, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let processes = cx.background_spawn(async move { processes() }).await;
            let _ = this.update(cx, |panel, cx| {
                let result = focus_agent(&AGENTS[agent], &processes);
                done(panel, result, cx);
            });
        })
        .detach();
    }

    /// «Aceptar»: la fila se descarta sin abrir nada.
    /// «Luego» en la actualización: la fila se esconde un rato; la cara sigue
    /// avisando.
    pub fn tray_skip_update(&mut self, id: u64, cx: &mut Context<Self>) {
        self.inbox.skip_update(id, now_secs());
        cx.notify();
    }

    /// La fila del contador anónimo: solo suma con el sí (`headcount.rs`).
    pub fn tray_headcount(&mut self, id: u64, yes: bool, cx: &mut Context<Self>) {
        self.inbox.accept(id);
        crate::headcount::answer(yes);
        cx.notify();
    }

    /// La fila de poco disco: «Ahora no» o «Liberar espacio».
    pub fn tray_low_disk(&mut self, id: u64, open: bool, cx: &mut Context<Self>) {
        self.inbox.accept(id);
        crate::system::low_disk::dismiss();
        if open {
            cx.emit(AgentsEvent::FreeSpace);
        }
        cx.notify();
    }

    /// La fila de la estrella: «Luego» ya quedó agendada al mostrarla (`star.rs`).
    pub fn tray_star(&mut self, id: u64, answer: StarAnswer, cx: &mut Context<Self>) {
        self.inbox.accept(id);
        if answer != StarAnswer::Later {
            crate::star::done(answer == StarAnswer::Give);
        }
        if answer == StarAnswer::Give {
            crate::star::open(cx);
        }
        cx.notify();
    }

    /// «Instalar»: descarga y comprueba el instalador como en Ajustes y cierra la
    /// pill; el instalador la vuelve a abrir al terminar.
    pub fn tray_install(&mut self, cx: &mut Context<Self>) {
        let Some(update) = crate::updater::available() else {
            return;
        };
        self.notice = Some(crate::i18n::t("pill.agentsList.downloading").into());
        cx.spawn(async move |panel, cx| {
            let ok = cx.background_spawn(async move { crate::updater::install(&update) }).await;
            if ok {
                let _ = cx.update(|cx| cx.quit());
            } else {
                let _ = panel.update(cx, |panel, cx| {
                    panel.notice = Some(crate::i18n::t("pill.agentsList.installFailed").into());
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// «Aceptar» desde el celular: lo que dejó esa sesión en la bandeja se
    /// descarta y su conversación queda leída.
    pub fn accept_session(&mut self, session: &str, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self
            .inbox
            .ordered()
            .into_iter()
            .filter(|item| matches!(&item.origin, tray::Origin::Session(s) if s == session))
            .map(|item| item.id)
            .collect();
        for id in ids {
            self.inbox.accept(id);
        }
        if let Some(key) = self.chat_of(session) {
            crate::code::link::mark_read(cx, &key);
        }
        cx.notify();
    }

    /// «Aceptar»: la fila se descarta sin abrir nada; si el turno es de Atic Code,
    /// su conversación también queda leída.
    pub fn tray_accept(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tray::Origin::Session(session)) = self.inbox.get(id).map(|item| item.origin.clone()) {
            if let Some(key) = self.chat_of(&session) {
                crate::code::link::mark_read(cx, &key);
            }
        }
        self.inbox.accept(id);
        cx.notify();
    }

    /// «Permitir» o «Negar»: se teclea en la consola del agente
    /// (`agent_prompts`). Si ya no se puede, el motivo queda en el pie.
    pub fn tray_decide(&mut self, id: u64, allow: bool, cx: &mut Context<Self>) {
        if let Some(tray::Origin::Prompt { session, id: prompt }) = self.inbox.get(id).map(|item| item.origin.clone()) {
            if let Err(error) = crate::agent_prompts::decide(&session, &prompt, allow) {
                self.notice = Some(error.into());
            }
        }
        self.inbox.accept(id);
        cx.notify();
    }

    /// Los botones de un aviso o de la llamada del celular. Aviso: «Descartar»
    /// (`left`, también en el celular) o «Listo» (solo aquí); con un código,
    /// «Copiar código» (y la fila se va de aquí). Sonando: «Colgar» o
    /// «Contestar». En llamada: «Ocultar» o «Colgar».
    pub fn tray_phone(&mut self, id: u64, left: bool, cx: &mut Context<Self>) {
        let Some(item) = self.inbox.get(id).cloned() else {
            return;
        };
        match (&item.origin, item.kind, left) {
            // Un código en una conversación: a la izquierda va «Responder».
            (tray::Origin::PhoneNotice { .. }, tray::Kind::Code, true) if self.can_reply(id) => {
                self.start_reply(id, cx);
                return;
            }
            // Descartar la conversación: todos sus avisos, también en el celular.
            (tray::Origin::PhoneNotice { device, .. }, _, true) => {
                for key in item.phone.as_ref().map(|p| p.keys.clone()).unwrap_or_default() {
                    crate::phone::notice_dismiss(device, &key);
                }
                self.inbox.accept(id);
            }
            (tray::Origin::PhoneNotice { .. }, tray::Kind::Code, false) => {
                let code = item.phone.as_ref().and_then(|p| p.code.clone()).unwrap_or_default();
                self.notice = Some(match atic_clipboard::set_system_text(code.clone()) {
                    Ok(()) => crate::i18n::tf("pill.agentsList.codeCopied", &[("code", &code)]).into(),
                    Err(error) => error.to_string().into(),
                });
                self.inbox.hide_phone(id);
            }
            (tray::Origin::PhoneNotice { .. }, _, false) => self.inbox.hide_phone(id),
            (tray::Origin::PhoneCall { device }, tray::Kind::Ringing, left) => crate::phone::call_action(device, !left),
            // «Negar» o «Permitir» lo que pidió el celular.
            (tray::Origin::PhoneAccess { device }, _, left) => {
                crate::phone::access_answer(device, !left);
                self.inbox.accept(id);
            }
            (tray::Origin::PhoneCall { .. }, _, true) => self.inbox.hide_phone(id),
            (tray::Origin::PhoneCall { device }, _, false) => crate::phone::call_action(device, false),
            _ => {}
        }
        cx.notify();
    }

    /// Tocar un aviso del celular: le pide que comparta su pantalla y abra la app del
    /// aviso, para verla y manejarla aquí. El celular confirma; el aviso se queda
    /// hasta que allá se abra (ahí se va solo).
    pub fn tray_open_on_phone(&mut self, id: u64, cx: &mut Context<Self>) {
        let asked = self.inbox.get(id).and_then(|item| item.phone.as_ref()).and_then(|phone| {
            phone.keys.last().map(|key| crate::phone::request_screen(&phone.device, Some(key.as_str())))
        });
        let Some(asked) = asked else {
            return;
        };
        // Si la ventana del celular ya estaba abierta, pasa al frente.
        crate::phone_screen::raise(cx);
        self.notice = Some(crate::i18n::t(if asked { "pill.agentsList.openOnPhone" } else { "pill.agentsList.openOnPhoneFailed" }).into());
        cx.notify();
    }

    /// Pone al día las filas del celular ya (`phone::take_alerts_changed`).
    pub fn sync_phone_now(&mut self, cx: &mut Context<Self>) {
        self.inbox.sync_phone(&crate::phone::alerts(), now_secs());
        // El mensaje que se contestaba ya no está (se leyó en el celular).
        if self.reply.is_some_and(|id| self.inbox.get(id).is_none()) {
            self.reply = None;
        }
        cx.notify();
    }

    /// «Responder»: la tarjeta con el mensaje y el campo, arriba del panel.
    /// Si esa fila del celular se puede contestar desde aquí.
    pub fn can_reply(&self, id: u64) -> bool {
        self.inbox.get(id).is_some_and(|item| item.phone.as_ref().is_some_and(|p| p.can_reply))
    }

    pub fn start_reply(&mut self, id: u64, cx: &mut Context<Self>) {
        self.reply = Some(id);
        self.notice = None;
        self.reply_input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn reply_height(&self) -> f32 {
        if self.reply.is_some() { REPLY_H } else { 0.0 }
    }

    /// Enter en la respuesta: va al celular, que la manda con la respuesta
    /// rápida de la notificación. La fila se va y el notch se cierra solo.
    fn send_reply(&mut self, cx: &mut Context<Self>) {
        let text = self.reply_input.read(cx).text().trim().to_string();
        let Some(id) = self.reply else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let Some(item) = self.inbox.get(id).cloned() else {
            self.reply = None;
            cx.notify();
            return;
        };
        let sent = item
            .phone
            .as_ref()
            .and_then(|phone| phone.keys.last().map(|key| crate::phone::notice_reply(&phone.device, key, &text)))
            .unwrap_or(false);
        if !sent {
            self.notice = Some(crate::i18n::t("pill.agentsList.sendFailed").into());
            cx.notify();
            return;
        }
        self.reply = None;
        self.reply_input.update(cx, |input, cx| input.clear(cx));
        self.inbox.hide_phone(id);
        self.notice = Some(crate::i18n::tf("pill.agentsList.sentTo", &[("title", &item.title)]).into());
        cx.notify();
        // Se ve «Enviado» un momento y el notch se recoge.
        cx.spawn(async move |panel, cx| {
            cx.background_executor().timer(Duration::from_millis(900)).await;
            let _ = panel.update(cx, |panel, cx| {
                if panel.reply.is_none() {
                    cx.emit(AgentsEvent::Close);
                }
            });
        })
        .detach();
    }

    /// La tarjeta de la respuesta: de quién es, el último mensaje y el campo.
    fn render_reply(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.inbox.get(self.reply?)?.clone();
        let phone = item.phone.clone().unwrap_or_default();
        let (text, muted, faint) = (self.colors.text, self.colors.muted, self.colors.faint);
        let lead = match &phone.icon {
            Some(icon) => gpui::img(icon.clone()).size(px(30.)).flex_none().rounded_full().into_any_element(),
            None => div()
                .size(px(30.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(text.opacity(0.10))
                .child(svg().path("icons/smartphone.svg").size(px(15.)).text_color(text))
                .into_any_element(),
        };
        Some(
            div()
                .h(px(REPLY_H - COMPOSER_GAP))
                .flex_none()
                .mx(px(SIDE_PAD))
                .mt(px(COMPOSER_GAP))
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .rounded(px(16.))
                .bg(text.opacity(0.07))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(lead)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(SharedString::from(item.title.clone())))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .small_text(10.)
                                        .text_color(faint)
                                        .child(svg().path("icons/smartphone.svg").size(px(10.)).text_color(faint))
                                        .child(SharedString::from(phone.app.clone())),
                                ),
                        ),
                )
                .child(div().line_clamp(2).text_size(px(12.)).text_color(muted).child(SharedString::from(item.detail.clone())))
                .child(
                    div()
                        .h(px(34.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .rounded(px(17.))
                        .bg(text.opacity(0.08))
                        .text_size(px(12.))
                        .child(div().flex_1().min_w_0().child(self.reply_input.clone()))
                        .child(div().flex_none().small_text(10.).text_color(faint).child(crate::i18n::t("pill.agentsList.replyHint"))),
                )
                .into_any_element(),
        )
    }

    /// Si algún agente está en su turno, con actividad en los últimos
    /// `WORKING_FRESH_SECS` (la cara de la pill lo dice). Un turno cortado a la
    /// mala queda «trabajando» para siempre: sin el plazo, la cara no pararía.
    pub fn agent_working(&self) -> bool {
        const WORKING_FRESH_SECS: i64 = 90;
        let now = now_secs();
        self.sessions
            .iter()
            .any(|session| session.status == Status::Working && now - session.updated < WORKING_FRESH_SECS)
    }

    /// El alto que necesita el notch, con la franja.
    pub fn desired_height(&self) -> f32 {
        if self.computers_shown() {
            return (BAND_H + self.computers_h + COMPUTERS_FOOTER_H + SIDE_PAD).min(self.max_height.unwrap_or(MAX_HEIGHT));
        }
        if self.phone_setup_shown() {
            return (BAND_H + self.setup_h + FOOTER_H + SIDE_PAD).min(self.max_height.unwrap_or(MAX_HEIGHT));
        }
        if self.phone_mode {
            let received = if crate::phone::received().is_empty() { 0.0 } else { RECEIVED_H };
            let received = received + if self.shows_sent() { RECEIVED_H } else { 0.0 };
            return (BAND_H + self.reply_height() + self.phone_use_h + self.pending_height() + received + FOOTER_H + SIDE_PAD)
                .min(self.max_height.unwrap_or(MAX_HEIGHT));
        }
        // Conversando, el chat ocupa el lugar de las listas.
        if self.chat_active {
            return (BAND_H + self.reply_height() + self.chat_h + self.player_height() + FOOTER_H + SIDE_PAD)
                .min(self.max_height.unwrap_or(MAX_HEIGHT));
        }
        let rows = self.running_rows().len();
        let running = if rows == 0 {
            EMPTY_H
        } else {
            rows as f32 * ROW_H
        };
        (self.fixed_height() + running).min(self.max_height.unwrap_or(MAX_HEIGHT))
    }


    fn focus_session(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(row) else {
            return;
        };
        // Vive en Atic Code: se abre su conversación, no hay terminal.
        if let Some(key) = self.chat_of(&session.id) {
            cx.emit(AgentsEvent::CodeChat(key));
            return;
        }
        let agent = session.agent;
        self.focus_terminal(agent, cx, move |panel, result, cx| match result {
            Ok(()) => cx.emit(AgentsEvent::Left),
            Err(error) => {
                let hint = if agent == CLAUDE {
                    crate::i18n::t("pill.agentsList.hintResumeCode")
                } else if AGENTS[agent].resume.is_some() {
                    crate::i18n::t("pill.agentsList.hintResumeApart")
                } else {
                    ""
                };
                panel.notice = Some(format!("{error}{hint}").into());
                cx.notify();
            }
        });
    }

    fn resume_session(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(row) else {
            return;
        };
        let agent = &AGENTS[session.agent];
        let Some(template) = agent.resume else {
            return;
        };
        let dir = PathBuf::from(&session.cwd);
        // Atic Code es donde se trabaja: una sesión de Claude se retoma ahí, con su
        // historial; las de otros agentes, en su terminal.
        if session.agent == CLAUDE && dir.is_dir() {
            let title = session.preview.clone().unwrap_or_else(|| folder_name(&session.cwd));
            println!("agentes → reanudar en Atic Code {}", session.id);
            cx.emit(AgentsEvent::CodeResume { session: session.id.clone(), cwd: dir, title });
            return;
        }
        let dir = if dir.is_dir() { dir } else { home().unwrap_or(dir) };
        let line = template.replace("{id}", &session.id);
        let title = format!("{} · {}", agent.name, folder_name(&session.cwd));
        println!("agentes → reanudar {} {}", agent.cli, session.id);
        cx.emit(AgentsEvent::TerminalResume { line, dir, title });
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        // Esc poniéndole nombre a un celular: deja el nombre como estaba, el panel sigue.
        // (Esc y Enter son atajos del panel: llegan aquí antes que al campo.)
        if self.phone_setup_shown() && self.setup.read(cx).renaming() {
            self.setup.update(cx, |setup, cx| setup.finish_rename(false, cx));
            return;
        }
        // Esc con una respuesta a medias: se cancela y el notch se cierra.
        self.reply = None;
        cx.emit(AgentsEvent::Close);
    }

    fn launch_action(&mut self, _: &Launch, window: &mut Window, cx: &mut Context<Self>) {
        // Enter poniéndole nombre a un celular: lo guarda.
        if self.phone_setup_shown() && self.setup.read(cx).renaming() {
            self.setup.update(cx, |setup, cx| setup.finish_rename(true, cx));
            return;
        }
        // Enter manda el mensaje del chat con Atic Code.
        if self.chat.read(cx).composer.focus_handle(cx).is_focused(window) {
            self.chat.update(cx, |chat, cx| chat.send(cx));
        }
        // O la respuesta al mensaje del celular.
        if self.reply.is_some() && self.reply_input.focus_handle(cx).is_focused(window) {
            self.send_reply(cx);
        }
    }

    fn logo(&self, agent: usize, size: f32, color: Hsla) -> impl IntoElement {
        // El logo de Claude va con su color, como en Atic; los demás, del
        // color del texto.
        let color = if agent == CLAUDE { self.colors.claude } else { color };
        svg()
            .path(AGENTS[agent].logo)
            .size(px(size))
            .flex_none()
            .text_color(color)
    }

    fn render_band(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (text, muted) = (self.colors.text, self.colors.muted);
        let counts = self.inbox.counts();
        // En «Vincular y permisos» no va resumen: el botón encendido y las
        // secciones dicen dónde se está, y la franja tiene Foto y Buscar.
        let summary = if self.phone_setup_shown() || self.computers_shown() {
            String::new()
        } else if self.phone_mode {
            let items = self.shown_items();
            let notices = items.iter().filter(|i| matches!(i.kind, tray::Kind::Notice | tray::Kind::Message | tray::Kind::Code)).count();
            let call = items.iter().find_map(|i| match i.kind {
                tray::Kind::Ringing => Some(crate::i18n::t("pill.agentsList.ringing")),
                tray::Kind::OnCall => Some(crate::i18n::t("pill.agentsList.onCall")),
                _ => None,
            });
            match (crate::phone::can_send_files(), notices, call) {
                (false, 0, None) => crate::i18n::t("pill.agentsList.disconnected").to_string(),
                (_, 0, None) => String::new(),
                (_, 0, Some(call)) => call.to_string(),
                (_, n, None) => notices_label(n),
                (_, n, Some(call)) => format!("{call} · {}", notices_label(n)),
            }
        } else {
            match (counts.working, counts.waiting()) {
                (0, 0) => String::new(),
                (w, 0) => crate::i18n::tf("pill.agentsList.working", &[("w", &w)]),
                (0, r) => crate::i18n::tf("pill.agentsList.toReview", &[("r", &r)]),
                (w, r) => format!(
                    "{} · {}",
                    crate::i18n::tf("pill.agentsList.working", &[("w", &w)]),
                    crate::i18n::tf("pill.agentsList.toReview", &[("r", &r)])
                ),
            }
        };
        let phone_mode = self.phone_mode;
        // En Computadores la franja lleva su nombre y solo su botón (encendido) y el pin.
        let computers = self.computers_shown();
        let title = if computers {
            crate::i18n::t("pill.kvm.nav")
        } else if phone_mode {
            crate::i18n::t("settings.nav.phone")
        } else {
            crate::i18n::t("settings.agents.navAgents")
        };
        div()
            .h(px(BAND_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .mark_gap("agents-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(AgentsEvent::Close)), SIDE_PAD)
            .child(match self.colors.m3 {
                // En M3, la barra superior del panel: el título en TITLE_LARGE.
                Some(_) => {
                    use gpui_m3::theme::type_scale::{TypeScaleExt, TITLE_LARGE};
                    div().flex_none().type_style(TITLE_LARGE).child(title)
                }
                None => div().text_size(px(12.)).child(title),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(summary),
            )
            // Atic Code es donde se trabaja con los agentes: el botón se nota.
            .when(!phone_mode, |el| el.child(open_code_button("agents-code", text, cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(AgentsEvent::Code)))))
            // Con un celular conectado: pedirle una foto y hacerlo sonar para encontrarlo.
            .when(phone_mode && !computers && crate::phone::can_send_files(), |el| {
                let ringing = self.ringing;
                let m3 = self.colors.m3;
                // Mandarle archivos: se eligen aquí y llegan a Descargas del celular.
                let send = cx.listener(|panel, _: &ClickEvent, _, cx| panel.send_files(cx));
                let send_tip = crate::i18n::t("pill.phoneSetup.sendFile");
                el.child(match self.colors.m3 {
                    Some(s) => crate::hover::round_button_m3("phone-send", "icons/file.svg", send_tip, false, false, s, send),
                    None => crate::hover::round_button("phone-send", "icons/file.svg", send_tip, false, text, self.colors.faint, send),
                })
                // Pedirle una foto y hacerlo sonar: solo íconos con su globito, para
                // que quepan junto a Ajustes y el pin.
                .child({
                    let photo = cx.listener(|panel, _: &ClickEvent, _, cx| panel.take_photo(cx));
                    let tip = crate::i18n::t("pill.agentsList.takePhoto");
                    match m3 {
                        Some(s) => crate::hover::round_button_m3("phone-photo", "icons/image.svg", tip, false, false, s, photo),
                        None => crate::hover::round_button("phone-photo", "icons/image.svg", tip, false, text, self.colors.faint, photo),
                    }
                })
                .child({
                    let ring = cx.listener(|panel, _: &ClickEvent, _, cx| panel.toggle_ring(cx));
                    let tip = if ringing { crate::i18n::t("pill.agentsList.stopRinging") } else { crate::i18n::t("pill.agentsList.findPhone") };
                    // Sonando, se ve encendido (lleno en el acento).
                    match m3 {
                        Some(s) => crate::hover::round_button_m3("phone-ring", "icons/smartphone.svg", tip, ringing, ringing, s, ring),
                        None => crate::hover::round_button("phone-ring", "icons/smartphone.svg", tip, ringing, text, self.colors.faint, ring),
                    }
                })
            })
            // «Vincular y permisos»: con algún celular vinculado se entra y se
            // sale con este botón (sin ninguno, el panel ya está ahí).
            // Computadores no tiene botón aquí: se abre con su herramienta de la
            // pill (`Pill::open_computers`) y trae su propio «Ajustes».
            .when(phone_mode && !computers && self.phone_paired, |el| {
                let open = self.setup_open;
                let tip = if open { crate::i18n::t("pill.phoneSetup.back") } else { crate::i18n::t("pill.phoneSetup.title") };
                let toggle = cx.listener(|panel, _: &ClickEvent, _, cx| panel.toggle_setup(cx));
                el.child(match self.colors.m3 {
                    Some(s) => crate::hover::round_button_m3("phone-setup-toggle", "icons/settings-2.svg", tip, open, false, s, toggle),
                    None => crate::hover::round_button("phone-setup-toggle", "icons/settings-2.svg", tip, open, text, self.colors.faint, toggle),
                })
            })
            // Con Atic Code respondiendo el panel también queda abierto: el pin
            // se ve encendido mientras tanto (`holds_open`).
            .child({
                let pinned = self.pinned || self.chat.read(cx).busy();
                let toggle = cx.listener(|panel, _: &ClickEvent, _, cx| {
                    panel.pinned = !panel.pinned;
                    cx.notify();
                });
                match self.colors.m3 {
                    Some(s) => crate::hover::pin_button_m3("agents-pin", pinned, s, toggle),
                    None => pin_button("agents-pin", pinned, text, self.colors.faint, toggle),
                }
            })
    }

    fn header(&self, label: &'static str) -> impl IntoElement {
        div()
            .h(px(HEADER_H))
            .flex_none()
            .flex()
            .items_end()
            .pb(px(4.))
            .px(px(SIDE_PAD + 8.))
            .small_text(10.)
            .text_color(self.colors.faint)
            // En Expressive, el subtítulo de lista de M3: en el acento.
            .when_some(self.colors.m3, |el, s| el.text_color(s.primary).font_weight(gpui::FontWeight::MEDIUM))
            .child(label)
    }

    fn render_session(
        &self,
        row: usize,
        session: &Session,
        now: i64,
        ends: (bool, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(s) = self.colors.m3 {
            return self.render_session_m3(row, session, now, ends, s, cx);
        }
        let (text, muted, faint) = (self.colors.text, self.colors.muted, self.colors.faint);
        let working = session.status == Status::Working;
        let waiting = session.status == Status::Waiting;
        let dot = if working { self.colors.working } else if waiting { muted } else { self.colors.ready };
        let detail = if working || waiting {
            session.activity.clone().unwrap_or_else(|| crate::i18n::t("page.agents.window.status.working").into())
        } else {
            session.preview.clone().unwrap_or_else(|| crate::i18n::t("pill.agentsList.ready").into())
        };
        // Una sesión de Atic Code no se reanuda en otra consola: ya tiene su chat.
        let can_resume = AGENTS[session.agent].resume.is_some() && self.chat_of(&session.id).is_none();
        let resume = cx.listener(move |panel, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            panel.resume_session(row, cx)
        });
        div()
            .id(("agent-row", row))
            .h(px(ROW_H))
            .mx(px(SIDE_PAD))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(10.))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.focus_session(row, cx)))
            .child(self.logo(session.agent, 16., muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().size(px(6.)).flex_none().rounded(px(3.)).bg(dot))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .child(folder_name(&session.cwd)),
                            ),
                    )
                    // Como en las filas del Clipboard: el texto recortado va
                    // dentro de una fila flex, si no se encoge a cero.
                    .child(
                        div().w_full().flex().child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(if working { muted } else { faint })
                                .child(detail),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(faint)
                    .child(ago(now - session.updated)),
            )
            .fx(("agent-row-fx", row), move |el, h| {
                // Retomar aparece con el cursor sobre la fila, fundiéndose.
                el.bg(h.mix(text.opacity(0.0), text.opacity(0.06))).when(can_resume, |el| {
                    el.child(
                        div()
                            .id(("agent-resume", row))
                            .size(px(24.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(12.))
                            .opacity(h.t)
                            .when(h.t < 0.05, |el| el.invisible())
                            .on_click(resume)
                            .child(
                                svg()
                                    .path("icons/arrow-up-right.svg")
                                    .size(px(12.))
                                    .text_color(muted),
                            )
                            .hover_bg(("agent-resume-fx", row), text.opacity(0.0), text.opacity(0.1)),
                    )
                })
            })
            .into_any_element()
    }

    /// Una sesión como tarjeta de M3 en una lista agrupada: el agente como
    /// avatar en una forma de la biblioteca (Cookie, Clover…), la carpeta y lo
    /// que hace, el estado como chip y la hora. Al apretar, las esquinas se
    /// cuadran.
    fn render_session_m3(
        &self,
        row: usize,
        session: &Session,
        now: i64,
        (first, last): (bool, bool),
        s: gpui_m3::Scheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_m3::ShapeName;
        let working = session.status == Status::Working;
        let waiting = session.status == Status::Waiting;
        let detail = if working || waiting {
            session.activity.clone().unwrap_or_else(|| crate::i18n::t("page.agents.window.status.working").into())
        } else {
            session.preview.clone().unwrap_or_else(|| crate::i18n::t("pill.agentsList.ready").into())
        };
        let can_resume = AGENTS[session.agent].resume.is_some() && self.chat_of(&session.id).is_none();
        let resume = cx.listener(move |panel, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            panel.resume_session(row, cx)
        });
        // Cada agente con su forma y su tono, siempre los mismos.
        let shapes = [
            ShapeName::Cookie9,
            ShapeName::Clover4,
            ShapeName::Cookie6,
            ShapeName::Clover8,
            ShapeName::Cookie4,
            ShapeName::Sunny,
        ];
        let tones = [
            (s.primary_container, s.on_primary_container),
            (s.secondary_container, s.on_secondary_container),
            (s.tertiary_container, s.on_tertiary_container),
        ];
        let (avatar_bg, avatar_fg) = tones[session.agent % tones.len()];
        let avatar = gpui_m3::Shape::new(shapes[session.agent % shapes.len()])
            .size(px(30.))
            .color(avatar_bg)
            .child(self.logo(session.agent, 15., avatar_fg));
        // El estado como chip: trabajando en el terciario, listo en el secundario.
        let (chip_bg, chip_fg, chip_label) = if working {
            (s.tertiary_container, s.on_tertiary_container, crate::i18n::t("page.agents.window.status.working"))
        } else if waiting {
            // En espera: tenue, ni el terciario de trabajar ni el secundario de listo.
            (s.surface_container_highest, s.on_surface_variant, crate::i18n::t("pill.agentsList.waiting"))
        } else {
            (s.secondary_container, s.on_secondary_container, crate::i18n::t("pill.agentsList.ready"))
        };
        let chip = div()
            .flex_none()
            .h(px(18.))
            .px(px(7.))
            .flex()
            .items_center()
            .rounded(gpui_m3::corner::S)
            .bg(chip_bg)
            .small_text(10.)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(chip_fg)
            .child(chip_label);
        let (on_surface, variant) = (s.on_surface, s.on_surface_variant);
        div()
            .id(("agent-row", row))
            .h(px(ROW_H - 2.))
            .mx(px(SIDE_PAD))
            .mb(px(2.))
            .pl(px(6.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.focus_session(row, cx)))
            .child(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(folder_name(&session.cwd)),
                            )
                            .child(chip),
                    )
                    .child(
                        div().w_full().flex().child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(variant)
                                .child(detail),
                        ),
                    ),
            )
            .child(div().flex_none().small_text(10.).text_color(variant).child(ago(now - session.updated)))
            .fx_cx(("agent-row-fx", row), move |el, h, window, cx| {
                let (top, bottom) = crate::hover::m3_press_radii(h, first, last, crate::hover::M3_GROUP_RADII, window, cx);
                el.rounded_tl(px(top))
                    .rounded_tr(px(top))
                    .rounded_bl(px(bottom))
                    .rounded_br(px(bottom))
                    .bg(crate::hover::m3_layer(s.surface_container_high, on_surface, h))
                    .when(can_resume, |el| {
                        el.child(
                            div()
                                .id(("agent-resume", row))
                                .size(px(26.))
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .opacity(h.t)
                                .when(h.t < 0.05, |el| el.invisible())
                                .on_click(resume)
                                .child(svg().path("icons/arrow-up-right.svg").size(px(13.)).text_color(variant))
                                .fx(("agent-resume-fx", row), move |el, h| el.bg(variant.opacity(crate::pill_look::PillTokens::layer_alpha(h.t, h.press)))),
                        )
                    })
            })
            .into_any_element()
    }

    /// Una fila de «Por revisar»: lo que pasó y los botones para responder.
    /// Las decisiones llevan un fondo azul suave; el resto, solo el realce al
    /// pasar el cursor.
    fn render_item(&self, index: usize, item: &tray::Item, now: i64, cx: &mut Context<Self>) -> impl IntoElement {
        let (id, kind) = (item.id, item.kind);
        let (wl, wr) = tray::button_widths(kind);
        let text = self.colors.text;
        let m3 = self.colors.m3;
        let blue: Hsla = rgb(0x86b6ff).into();
        let review = kind == tray::Kind::Review;
        let left = tray::button(tray::left_label_of(item), wl, tray::left_is_primary(kind), false)
            .id(("tray-left", index))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                match kind {
                    tray::Kind::Review => {
                        panel.tray_view(id, cx);
                    }
                    tray::Kind::Decision => panel.tray_decide(id, false, cx),
                    tray::Kind::Update => panel.tray_skip_update(id, cx),
                    tray::Kind::Star => panel.tray_star(id, StarAnswer::Later, cx),
                    tray::Kind::Headcount => panel.tray_headcount(id, false, cx),
                    tray::Kind::LowDisk => panel.tray_low_disk(id, false, cx),
                    tray::Kind::Notice | tray::Kind::Message | tray::Kind::Code | tray::Kind::Ringing | tray::Kind::OnCall | tray::Kind::Access => {
                        panel.tray_phone(id, true, cx)
                    }
                }
            }))
            .fx(("tray-left-fx", index), |el, h| el.opacity(1.0 - 0.15 * h.t - 0.1 * h.press));
        let has_right = tray::has_right(kind);
        let right = tray::button(if has_right { tray::right_label(kind) } else { "" }, wr, !tray::left_is_primary(kind), false)
            .id(("tray-right", index))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if !has_right {
                    return;
                }
                match kind {
                    tray::Kind::Review => panel.tray_accept(id, cx),
                    tray::Kind::Decision => panel.tray_decide(id, true, cx),
                    tray::Kind::Update => panel.tray_install(cx),
                    tray::Kind::Star => panel.tray_star(id, StarAnswer::Give, cx),
                    tray::Kind::Headcount => panel.tray_headcount(id, true, cx),
                    tray::Kind::LowDisk => panel.tray_low_disk(id, true, cx),
                    tray::Kind::Message => panel.start_reply(id, cx),
                    tray::Kind::Notice | tray::Kind::Code | tray::Kind::Ringing | tray::Kind::OnCall | tray::Kind::Access => {
                        panel.tray_phone(id, false, cx)
                    }
                }
            }))
            .fx(("tray-right-fx", index), |el, h| el.opacity(1.0 - 0.15 * h.t - 0.1 * h.press));
        div()
            .id(("tray-item", index))
            .h(px(tray::row_height(kind)))
            .mx(px(SIDE_PAD))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(10.))
            .when(review, |el| {
                el.cursor_pointer().on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.tray_view(id, cx);
                }))
            })
            .when(matches!(kind, tray::Kind::Notice | tray::Kind::Message | tray::Kind::Code), |el| {
                el.cursor_pointer().on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.tray_open_on_phone(id, cx);
                }))
            })
            .child(tray::row_body(item, now))
            .child(left)
            // Un aviso que no se contesta solo se descarta: sin hueco, el texto
            // usa ese ancho y «Descartar» queda al borde, donde van las acciones.
            .when(has_right, |el| el.child(right))
            .when(tray::has_close(kind), |el| {
                el.child(
                    tray::close_button(false)
                        .id(("tray-close", index))
                        .cursor_pointer()
                        .tooltip(crate::hover::tip(crate::i18n::t("pill.tray.starNever")))
                        .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            panel.tray_star(id, StarAnswer::Never, cx);
                        })),
                )
            })
            .fx(("tray-item-fx", index), move |el, h| match m3 {
                // En M3, cada aviso en su contenedor: lo que se revisa (también
                // los avisos del celular, que solo informan) en la superficie de
                // la lista, y lo que pide decidir en el secundario.
                Some(s) => {
                    let (base, on) = if review || matches!(kind, tray::Kind::Notice | tray::Kind::Message | tray::Kind::Code) {
                        (s.surface_container_high, s.on_surface)
                    } else {
                        (s.secondary_container, s.on_secondary_container)
                    };
                    el.h(px(tray::row_height(kind) - 2.))
                        .mb(px(2.))
                        .rounded(px(12.))
                        .bg(crate::hover::m3_layer(base, on, h))
                }
                None if review => el.bg(h.mix(text.opacity(0.0), text.opacity(0.06))),
                None => el.bg(h.mix(blue.opacity(0.10), blue.opacity(0.14))),
            })
    }

}

/// Una lista vacía en M3, en el alto de siempre (`EMPTY_H`): una forma chica
/// de la biblioteca con su ícono y el texto al lado.
fn empty_m3(s: &gpui_m3::Scheme, shape: gpui_m3::ShapeName, icon: &'static str, text: &'static str) -> AnyElement {
    div()
        .h(px(EMPTY_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(SIDE_PAD + 6.))
        .child(
            gpui_m3::Shape::new(shape)
                .size(px(30.))
                .color(s.surface_container_highest)
                .child(svg().path(icon).size(px(14.)).text_color(s.on_surface_variant)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(s.on_surface_variant)
                .child(text),
        )
        .into_any_element()
}

/// «1 aviso», «3 avisos».
fn notices_label(n: usize) -> String {
    crate::i18n::tf(
        if n == 1 { "pill.agentsList.noticeOne" } else { "pill.agentsList.noticeMany" },
        &[("n", &n)],
    )
}

/// «ahora», «hace 3 min», «hace 2 h».
pub(crate) fn ago(seconds: i64) -> String {
    match seconds {
        s if s < 45 => crate::i18n::t("pill.agentsList.agoNow").into(),
        s if s < 3600 => crate::i18n::tf("pill.agentsList.agoMin", &[("min", &((s + 30) / 60))]),
        s => crate::i18n::tf("pill.agentsList.agoHour", &[("h", &(s / 3600))]),
    }
}

impl Render for AgentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // El estilo de la pill puede cambiar con el panel ya creado.
        self.colors = Colors::current();
        let (text, muted) = (self.colors.text, self.colors.muted);
        for input in [&self.composer, &self.reply_input] {
            input.update(cx, |input, cx| input.set_colors(text, muted, text, cx));
        }
        let now = now_secs();
        let sessions: Vec<(usize, Session)> =
            self.running_rows().into_iter().map(|(row, session)| (row, session.clone())).collect();
        let running = if let (true, Some(s)) = (sessions.is_empty(), self.colors.m3) {
            empty_m3(&s, gpui_m3::ShapeName::Clover4, "icons/bot.svg", crate::i18n::t("pill.agentsList.emptyRunning"))
        } else if sessions.is_empty() {
            div()
                .h(px(EMPTY_H))
                .flex_none()
                .flex()
                .items_center()
                .px(px(SIDE_PAD + 8.))
                .text_size(px(11.))
                .text_color(self.colors.muted)
                .child(crate::i18n::t("pill.agentsList.emptyRunning"))
                .into_any_element()
        } else {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .children(sessions.iter().enumerate().map(|(index, (row, session))| {
                    let ends = (index == 0, index + 1 == sessions.len());
                    self.render_session(*row, session, now, ends, cx)
                }))
                .into_any_element()
        };
        let items = self.shown_items();
        let empty_pending = if self.phone_mode {
            crate::i18n::t("pill.agentsList.emptyPhone")
        } else {
            crate::i18n::t("pill.agentsList.emptyReview")
        };
        let max_rows = self.inbox_rows();
        let pending = if let (true, Some(s)) = (items.is_empty(), self.colors.m3) {
            empty_m3(&s, gpui_m3::ShapeName::Cookie6, "icons/circle-check.svg", empty_pending)
        } else if items.is_empty() {
            div()
                .h(px(EMPTY_H))
                .flex_none()
                .flex()
                .items_center()
                .px(px(SIDE_PAD + 8.))
                .text_size(px(11.))
                .text_color(self.colors.muted)
                .child(if self.phone_mode { crate::i18n::t("pill.agentsList.emptyPhone") } else { crate::i18n::t("pill.agentsList.emptyReview") })
                .into_any_element()
        } else {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .children(
                    items
                        .iter()
                        .take(max_rows)
                        .enumerate()
                        .map(|(index, item)| self.render_item(index, item, now, cx)),
                )
                .when(items.len() > max_rows, |el| {
                    el.child(
                        div()
                            .h(px(MORE_H))
                            .flex_none()
                            .flex()
                            .items_center()
                            .px(px(SIDE_PAD + 8.))
                            .small_text(10.)
                            .text_color(self.colors.faint)
                            .child(SharedString::from(crate::i18n::tf(
                                "pill.agentsList.moreInTray",
                                &[("n", &(items.len() - max_rows))],
                            ))),
                    )
                })
                .into_any_element()
        };
        let footer = self.notice.clone().unwrap_or_else(|| {
            if !self.phone_mode {
                crate::i18n::t("pill.agentsList.footerAgents").into()
            } else if crate::phone::can_send_files() {
                crate::i18n::t("pill.agentsList.footerPhone").into()
            } else {
                crate::i18n::t("pill.agentsList.footerConnect").into()
            }
        });
        let footer = div()
            .h(px(FOOTER_H))
            .flex_none()
            .flex()
            .items_center()
            .px(px(SIDE_PAD + 8.))
            .small_text(10.)
            .text_color(self.colors.faint)
            .truncate()
            .child(footer);
        if self.computers_shown() {
            // El aviso de escape es largo en los dos idiomas: va en dos
            // renglones fijos (ver `COMPUTERS_FOOTER_H`), no truncado.
            let escape = if cfg!(target_os = "macos") { "pill.kvm.escapeMac" } else { "pill.kvm.escape" };
            return div()
                .key_context(KEY_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(Self::dismiss))
                .on_action(cx.listener(Self::launch_action))
                .size_full()
                .flex()
                .flex_col()
                .pb(px(SIDE_PAD))
                .font_family(crate::fonts::UI)
                .text_color(self.colors.text)
                .child(self.render_band(cx))
                .child(div().flex_1().min_h_0().child(self.computers.clone()))
                .child(
                    div()
                        .h(px(COMPUTERS_FOOTER_H))
                        .flex_none()
                        .flex()
                        .items_center()
                        .px(px(SIDE_PAD + 8.))
                        .small_text(10.)
                        .text_color(self.colors.faint)
                        .child(div().flex_1().min_w_0().child(crate::i18n::t(escape))),
                );
        }
        if self.phone_setup_shown() {
            return div()
                .key_context(KEY_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(Self::dismiss))
                .on_action(cx.listener(Self::launch_action))
                .size_full()
                .flex()
                .flex_col()
                .pb(px(SIDE_PAD))
                .font_family(crate::fonts::UI)
                .text_color(self.colors.text)
                .child(self.render_band(cx))
                .child(div().flex_1().min_h_0().child(self.setup.clone()))
                .child(
                    div()
                        .h(px(FOOTER_H))
                        .flex_none()
                        .flex()
                        .items_center()
                        .px(px(SIDE_PAD + 8.))
                        .small_text(10.)
                        .text_color(self.colors.faint)
                        .truncate()
                        .child(self.notice.clone().unwrap_or_else(|| crate::i18n::t("pill.phoneSetup.footer").into())),
                );
        }
        if self.phone_mode {
            return div()
                .key_context(KEY_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(Self::dismiss))
                .on_action(cx.listener(Self::launch_action))
                .size_full()
                .flex()
                .flex_col()
                .pb(px(SIDE_PAD))
                .font_family(crate::fonts::UI)
                .text_color(self.colors.text)
                .child(self.render_band(cx))
                .children(self.render_reply(cx))
                .when(self.phone_use_h > 0.0, |el| el.child(self.phone_use.clone()))
                .child(pending)
                .children(self.render_received(cx))
                .children(self.render_sent(cx))
                .child(div().flex_1())
                .child(footer)
                // Soltar archivos sobre el panel los manda al celular.
                .drag_over::<gpui::ExternalPaths>(|style, _, _, _| style.bg(gpui::white().opacity(0.04)))
                .on_drop(cx.listener(|panel, paths: &gpui::ExternalPaths, _, cx| panel.send_dropped(paths.paths().to_vec(), cx)));
        }

        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::launch_action))
            .size_full()
            .flex()
            .flex_col()
            .pb(px(SIDE_PAD))
            .font_family(crate::fonts::UI)
            .text_color(self.colors.text)
            .child(self.render_band(cx))
            .children(self.render_reply(cx))
            // Conversando en el notch, el chat ocupa el lugar de las listas;
            // si no, las conversaciones de Atic Code y abajo, para escribir.
            // Las listas se desplazan (con su barra) cuando hay más de las que
            // caben; el título, el campo, la música y el pie quedan fijos.
            .when(!self.chat_active, |el| {
                el.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .id("agents-lists")
                                .size_full()
                                .flex()
                                .flex_col()
                                .overflow_y_scroll()
                                .track_scroll(&self.list_scroll)
                                .child(self.header(crate::i18n::t("pill.agentsList.headerReview")))
                                .child(pending)
                                .child(self.header(crate::i18n::t("pill.agentsList.headerRunning")))
                                .child(running),
                        )
                        .child(gpui_m3::Scrollbar::new("agents-lists-bar", self.list_scroll.clone()).mode(gpui_m3::ScrollbarMode::Transient)),
                )
            })
            .child(self.chat.clone())
            .children(self.render_player(cx))
            .when(self.chat_active, |el| el.child(div().flex_1()))
            .child(footer)
    }
}

/// «Abrir Atic Code»: claro sobre la piel oscura, con su marca, para que se
/// note entre lo demás. Lo usan el panel de Agentes y su vistazo.
pub(crate) fn open_code_button(
    id: &'static str,
    text: Hsla,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut App) + 'static,
) -> impl IntoElement {
    code_button(id, crate::i18n::t("pill.agents.openCode"), text, on_click)
}

/// Un botón claro con la marca de Atic Code («Abrir Atic Code», «Seguir en
/// Atic Code»).
pub(crate) fn code_button(
    id: &'static str,
    label: &'static str,
    text: Hsla,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut App) + 'static,
) -> impl IntoElement {
    // En Expressive, el botón lleno de M3 (la acción que se nota).
    let m3 = crate::pill_look::content_scheme();
    let ink: Hsla = m3.map_or(rgb(0x1a1a18).into(), |s| s.on_primary);
    div()
        .id(id)
        .h(px(26.))
        .pl(px(6.))
        .pr(px(11.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .rounded(px(13.))
        .text_size(px(11.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(ink)
        .cursor_pointer()
        .on_click(on_click)
        .child(crate::kit::chrome::logo(16.))
        .child(label)
        .fx(id, move |el, h| match m3 {
            Some(s) => el.bg(crate::hover::m3_layer(s.primary, s.on_primary, h)),
            None => el.bg(text.opacity(0.88 + 0.12 * h.t)),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_prompt_abre_y_fin_de_turno_cierra() {
        let prompt = json!({"type": "user", "promptSource": "user", "message": {}});
        assert_eq!(claude_kind(&prompt), LineKind::Prompt);
        let tool = json!({"type": "assistant", "message": {"stop_reason": "tool_use"}});
        assert_eq!(claude_kind(&tool), LineKind::Activity);
        let end = json!({"type": "assistant", "message": {
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "\nListo: subí el cambio.\nMás detalle"}]
        }});
        assert_eq!(
            claude_kind(&end),
            LineKind::EndTurn {
                preview: Some("Listo: subí el cambio.".into())
            }
        );
        let side = json!({"type": "user", "promptSource": "user", "isSidechain": true});
        assert_eq!(claude_kind(&side), LineKind::Ignore);
    }

    #[test]
    fn actividad_dice_que_hace() {
        let edit = json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "voy"},
            {"type": "tool_use", "name": "Edit", "input": {"file_path": "C:\\a\\src\\main.rs"}}
        ]}});
        assert_eq!(claude_activity(&edit).as_deref(), Some("Editando main.rs"));
        let bash = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Bash", "input": {"command": "cargo test --locked -p x"}}
        ]}});
        assert_eq!(claude_activity(&bash).as_deref(), Some("Ejecutando cargo test"));
        let mcp = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "mcp__atic__atic_list_agents", "input": {}}
        ]}});
        assert_eq!(claude_activity(&mcp).as_deref(), Some("Usando atic_list_agents"));
    }

    #[test]
    fn listo_no_vuelve_a_trabajando_por_actividad_suelta() {
        let mut t = Tracked::new(PathBuf::from("no-existe.jsonl"), None);
        t.apply(LineKind::Prompt, None, "C:\\x", 10);
        t.apply(LineKind::EndTurn { preview: None }, None, "", 20);
        t.apply(LineKind::Activity, Some("Leyendo a".into()), "", 30);
        assert_eq!(t.status, Some(Status::Ready));
        assert_eq!(t.updated, 20);
        assert_eq!(t.cwd, "C:\\x");
    }

    #[test]
    fn listo_desaparece_a_la_media_hora() {
        let mut t = Tracked::new(PathBuf::from("no-existe.jsonl"), None);
        t.apply(LineKind::EndTurn { preview: None }, None, "", 1000);
        assert!(t.keep(1000 + DISAPPEAR_SECS - 1));
        assert!(!t.keep(1000 + DISAPPEAR_SECS));
        t.apply(LineKind::Prompt, None, "", 1000);
        assert!(t.keep(1000 + DISAPPEAR_SECS * 10));
    }

    #[test]
    fn codex_tareas_y_rollouts() {
        assert_eq!(
            codex_kind(&json!({"type": "event_msg", "payload": {"type": "task_started"}})),
            LineKind::Prompt
        );
        assert_eq!(
            codex_kind(&json!({"type": "event_msg", "payload": {
                "type": "task_complete", "last_agent_message": "Hecho"
            }})),
            LineKind::EndTurn {
                preview: Some("Hecho".into())
            }
        );
        assert_eq!(
            codex_id("rollout-2026-10-03T10-11-12-0199aaaa-bbbb"),
            Some("0199aaaa-bbbb")
        );
        assert_eq!(codex_id("otro-archivo"), None);
    }

    #[test]
    fn lineas_cortadas_esperan_y_la_cabeza_se_descarta() {
        let mut tail = Tail {
            skip_head: true,
            ..Tail::default()
        };
        assert_eq!(consume(&mut tail, b"basura\r\n{\"a\":1}\n{\"b\""), vec!["{\"a\":1}"]);
        assert_eq!(consume(&mut tail, b":2}\n"), vec!["{\"b\":2}"]);
    }

    #[test]
    fn trabajando_va_primero() {
        let session = |id: &str, status, updated| Session {
            id: id.into(),
            agent: CLAUDE,
            cwd: String::new(),
            status,
            preview: None,
            activity: None,
            updated,
            role: None,
        };
        let mut list = vec![
            session("listo-nuevo", Status::Ready, 50),
            session("trabaja-viejo", Status::Working, 10),
            session("trabaja-nuevo", Status::Working, 40),
        ];
        sort_sessions(&mut list);
        let ids: Vec<_> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["trabaja-nuevo", "trabaja-viejo", "listo-nuevo"]);
    }

    #[test]
    fn un_turno_listo_que_espera_dice_a_que_espera() {
        let mut session = Session { id: "a".into(), agent: CLAUDE, cwd: String::new(), status: Status::Ready, preview: Some("Delegué".into()), activity: None, updated: 1, role: None };
        mark_waiting(&mut session, None);
        assert_eq!(session.status, Status::Ready);
        mark_waiting(&mut session, Some("Esperando a 2 subagentes"));
        assert_eq!((session.status, session.activity.as_deref()), (Status::Waiting, Some("Esperando a 2 subagentes")));
        // Con turno en curso manda el turno.
        let mut busy = Session { status: Status::Working, activity: None, ..session.clone() };
        mark_waiting(&mut busy, Some("Esperando a 2 subagentes"));
        assert_eq!((busy.status, busy.activity), (Status::Working, None));
    }

    #[test]
    fn nombres_y_tiempos() {
        assert_eq!(folder_name("C:\\Users\\x\\Documents\\atic\\"), "atic");
        assert_eq!(folder_name("C:\\"), "C:");
        assert_eq!(ago(10), "ahora");
        assert_eq!(ago(170), "hace 3 min");
        assert_eq!(ago(7300), "hace 2 h");
    }

    #[test]
    fn al_empezar_a_mirar_quedan_las_ultimas_partes() {
        let path = std::env::temp_dir().join(format!("atic-entries-{}.jsonl", std::process::id()));
        let lines: Vec<String> = (0..6)
            .map(|i| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("parte {i}")}]}}).to_string())
            .collect();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let mut transcript = Transcript { path: path.clone(), codex: false, tail: Tail::default() };
        let texts: Vec<String> = transcript.read_entries(Some(2)).into_iter().map(|e| e.text).collect();
        assert_eq!(texts, vec!["parte 4", "parte 5"]);
        // Lo que sigue llega entero.
        std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| {
            use std::io::Write;
            writeln!(f, "{}", json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "parte 6"}]}}))
        }).unwrap();
        assert_eq!(transcript.read_entries(None).len(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn al_empezar_se_lee_mas_atras_si_no_alcanzan_las_partes() {
        let path = std::env::temp_dir().join(format!("atic-entries-back-{}.jsonl", std::process::id()));
        // Cada parte con un resultado de herramienta enorme en medio: en los últimos
        // `WATCH_BACK` no caben las que se piden.
        let big = "x".repeat(300 * 1024);
        let mut lines = Vec::new();
        for i in 0..20 {
            lines.push(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("parte {i}")}]}}).to_string());
            lines.push(json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": format!("t{i}"), "content": big}]}}).to_string());
        }
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let mut transcript = Transcript { path: path.clone(), codex: false, tail: Tail::default() };
        let texts: Vec<String> = transcript.first_entries(15, 5).into_iter().filter(|e| e.tool.is_none()).map(|e| e.text).collect();
        assert_eq!(texts.first().map(String::as_str), Some("parte 13"));
        assert_eq!(texts.last().map(String::as_str), Some("parte 19"));
        // Lo que sigue llega entero, sin repetir lo leído.
        std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| {
            use std::io::Write;
            writeln!(f, "{}", json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "parte 20"}]}}))
        }).unwrap();
        let next: Vec<String> = transcript.read_entries(None).into_iter().map(|e| e.text).collect();
        assert_eq!(next, vec!["parte 20"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn lo_que_escribe_un_agente_se_lee_en_lineas() {
        let prompt = json!({"type": "user", "promptSource": "x", "message": {"content": "arregla el test\nporfa"}});
        assert_eq!(claude_lines(&prompt), vec!["", "› arregla el test", "  porfa"]);
        let with_image = serde_json::json!({ "type": "user", "message": { "content": [
            { "type": "text", "text": "que ves aqui?" },
            { "type": "text", "text": "[Image: source: /private/tmp/claude/images/1.jpg]" },
        ] } });
        assert_eq!(claude_lines(&with_image), vec!["", "› que ves aqui?", "", "› [Imagen]"]);
        // Por partes, la marca no va: va la imagen, achicada.
        let png = {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::new(1600, 900).write_to(&mut out, image::ImageFormat::Png).unwrap();
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, out.into_inner())
        };
        let photo = serde_json::json!({ "type": "user", "message": { "content": [
            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": png } },
            { "type": "text", "text": "que ves aqui?" },
            { "type": "text", "text": "[Image: source: /private/tmp/claude/images/1.jpg]" },
        ] } });
        let entries = claude_entries(&photo, true);
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].kind, entries[0].text.as_str()), (atic_sync::EntryKind::User, "que ves aqui?"));
        let image = &entries[0].images[0];
        assert_eq!((image.mime.as_str(), image.width, image.height), ("image/jpeg", 720, 405));
        // Para contar no se achica nada, y un mensaje de solo imagen sigue siendo una parte.
        let only = serde_json::json!({ "type": "user", "message": { "content": [
            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "no es base64" } },
        ] } });
        assert_eq!(claude_entries(&only, false).len(), 1);
        assert!(claude_entries(&photo, false)[0].images.is_empty());
        let reply = serde_json::json!({ "type": "assistant", "message": { "content": [
            { "type": "text", "text": "Una **bolsa**." },
            { "type": "tool_use", "name": "Bash", "input": { "command": "ls" } },
        ] } });
        let kinds: Vec<_> = claude_entries(&reply, true).into_iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![atic_sync::EntryKind::Assistant, atic_sync::EntryKind::Tool]);
        // El resultado de un subagente llega como respuesta con encabezado, sin el XML,
        // escrito como texto o como bloque.
        let wake = "<atic-subagent>\nEl subagente c4 (codex) terminó su turno.\n<session>c4</session>\n<title>Revisar tests</title>\n<agent>codex</agent>\n<role>review</role>\n<status>completed</status>\n<duration_ms>3000</duration_ms>\n<result>\nTodo **bien**.\n</result>\n</atic-subagent>";
        for content in [json!(wake), json!([{ "type": "text", "text": wake }])] {
            let line = json!({ "type": "user", "message": { "content": content } });
            let entries = claude_entries(&line, false);
            assert_eq!(entries.len(), 1, "{entries:?}");
            assert_eq!(entries[0].kind, atic_sync::EntryKind::Assistant);
            assert!(entries[0].text.starts_with("**") && entries[0].text.contains("Revisar tests"), "{}", entries[0].text);
            assert!(entries[0].text.ends_with("Todo **bien**.") && !entries[0].text.contains("<atic-subagent>"), "{}", entries[0].text);
        }
        let answer = json!({"type": "assistant", "message": {"content": [
            {"type": "thinking", "thinking": "hmm"},
            {"type": "text", "text": "Listo.\nCorrí los tests."},
            {"type": "tool_use", "name": "Bash", "input": {"command": "cargo test --locked"}}
        ]}});
        assert_eq!(claude_lines(&answer), vec!["Listo.", "Corrí los tests.", "• Ejecutando cargo test"]);
        // Los resultados de herramientas y lo de los subagentes no se muestran.
        let result = json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "mucho"}]}});
        assert!(claude_lines(&result).is_empty());
        let side = json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "x"}]}});
        assert!(claude_lines(&side).is_empty());
        let codex = json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": "{\"command\":[\"ls\",\"-la\"]}"}});
        assert_eq!(codex_lines(&codex), vec!["• Ejecutando ls -la"]);
        let said = json!({"type": "event_msg", "payload": {"type": "agent_message", "message": "Hecho"}});
        assert_eq!(codex_lines(&said), vec!["Hecho"]);
    }

    #[test]
    fn las_herramientas_van_con_detalle_y_su_resultado_las_completa() {
        use atic_sync::ToolStatus;
        let edit = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Edit", "input": {"file_path": "C:/repo/src/main.rs", "old_string": "a\nb", "new_string": "c"}},
            {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "cargo test\n--locked"}}
        ]}});
        let entries = claude_entries(&edit, false);
        let tool = entries[0].tool.as_ref().unwrap();
        assert_eq!((tool.id.as_str(), tool.verb.as_str(), tool.target.as_str()), ("t1", "Edit", "C:/repo/src/main.rs"));
        assert_eq!((tool.status, tool.diff.as_deref(), tool.detail.as_deref()), (ToolStatus::Running, Some("-a\n-b\n+c"), None));
        // La línea corta sigue igual para un celular viejo.
        assert!(!entries[0].text.is_empty());
        let bash = entries[1].tool.as_ref().unwrap();
        assert_eq!((bash.target.as_str(), bash.detail.as_deref()), ("cargo test", Some("cargo test\n--locked")));
        // El resultado llega aparte, sin texto, con el mismo id.
        let result = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t2", "is_error": true, "content": [{"type": "text", "text": "falló 1 test"}]}
        ]}});
        let entries = claude_entries(&result, false);
        assert_eq!(entries.len(), 1);
        let done = entries[0].tool.as_ref().unwrap();
        assert_eq!((entries[0].text.as_str(), done.id.as_str(), done.status, done.detail.as_deref()), ("", "t2", ToolStatus::Failed, Some("falló 1 test")));
    }

    #[test]
    fn codex_nuevo_trae_el_comando_en_cmd() {
        let exec = json!({"type": "response_item", "payload": {"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"cargo test --locked\"}"}});
        assert_eq!(codex_lines(&exec), vec!["• Ejecutando cargo test --locked"]);
        let entries = codex_entries(&exec);
        assert_eq!((entries[0].kind, entries[0].text.as_str()), (atic_sync::EntryKind::Tool, "Ejecutando cargo test --locked"));
    }

    #[test]
    fn el_celular_ve_los_comandos_con_barra_y_su_salida() {
        use atic_sync::EntryKind;
        let parts = |content: Value| -> Vec<(EntryKind, String)> {
            claude_entries(&json!({ "type": "user", "message": { "content": content } }), false).into_iter().map(|e| (e.kind, e.text)).collect()
        };
        // Como lo guarda Claude Code: texto con etiquetas, en el orden que sea.
        let skill = "<command-message>impeccable</command-message>\n<command-name>/impeccable</command-name>\n<command-args>audita la web</command-args>";
        assert_eq!(parts(json!(skill)), vec![(EntryKind::User, "/impeccable audita la web".to_string())]);
        let compact = "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>";
        assert_eq!(parts(json!(compact)), vec![(EntryKind::User, "/compact".to_string())]);
        // También como bloque de texto.
        assert_eq!(parts(json!([{ "type": "text", "text": compact }])), vec![(EntryKind::User, "/compact".to_string())]);
        // La salida va como respuesta, sin los colores de la terminal.
        let out = "<local-command-stdout>\u{1b}[2mCompacted\u{1b}[22m </local-command-stdout>";
        assert_eq!(parts(json!(out)), vec![(EntryKind::Assistant, "Compacted".to_string())]);
        // El aviso de antes y una salida vacía no muestran nada (ni las etiquetas crudas).
        assert!(parts(json!("<local-command-caveat>The command below was run directly in Claude Code…</local-command-caveat>")).is_empty());
        assert!(parts(json!("<local-command-stdout></local-command-stdout>")).is_empty());
        // Un mensaje normal sigue igual.
        assert_eq!(parts(json!("hola")), vec![(EntryKind::User, "hola".to_string())]);
    }

    #[test]
    fn la_actividad_de_una_conversacion_sale_de_lo_ultimo() {
        use crate::code::chat::Item;
        let thinking = crate::i18n::t("pill.activity.thinking");
        // Recién enviado o sin nada: pensando.
        assert_eq!(chat_activity(&[]), thinking);
        assert_eq!(chat_activity(&[user("hola")]), thinking);
        // Una herramienta que corre: lo que hace, como en el notch.
        let mut edit = crate::code::chat::ToolCall::new("t1".into(), "Edit".into(), Some(json!({ "file_path": "/repo/src/main.rs" })));
        assert_eq!(chat_activity(&[user("hola"), Item::Tool(edit.clone())]), "Editando main.rs");
        assert_eq!(chat_activity(&[user("hola"), bash("t2", "cargo test --locked", None, false), Item::Turn("1 s".into())]), "Ejecutando cargo test");
        // Ya terminó: vuelve a pensar. Con texto, escribe.
        edit.result = Some(String::new());
        assert_eq!(chat_activity(&[Item::Tool(edit)]), thinking);
        assert_eq!(chat_activity(&[Item::Text("Listo".into())]), crate::i18n::t("pill.activity.writing"));
    }

    fn user(text: &str) -> crate::code::chat::Item {
        crate::code::chat::Item::User { text: text.into(), uuid: None, images: Vec::new() }
    }

    fn bash(id: &str, command: &str, result: Option<&str>, failed: bool) -> crate::code::chat::Item {
        let mut tool = crate::code::chat::ToolCall::new(id.into(), "Bash".into(), Some(json!({ "command": command })));
        tool.result = result.map(str::to_string);
        tool.is_error = failed;
        crate::code::chat::Item::Tool(tool)
    }

    #[test]
    fn la_conversacion_de_atic_code_va_por_partes() {
        use crate::code::chat::Item;
        use atic_sync::{EntryKind, ToolStatus};
        let items = vec![
            user("<instrucciones_de_atic>\nUsa atic_wait.\n</instrucciones_de_atic>\n<pedido_del_usuario>\nRevisa los tests\n</pedido_del_usuario>"),
            Item::Thinking("hmm".into()),
            bash("t1", "cargo test\n--locked", Some("ok"), false),
            bash("t2", "ls", Some("no existe"), true),
            bash("t3", "sleep 5", None, false),
            Item::Text("  Listo.  ".into()),
            Item::Turn("3 s".into()),
        ];
        let found = chat_entries(&items, 60);
        assert_eq!(found.start, 0);
        let keys: Vec<_> = found.entries.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, vec![(0, 0), (2, 0), (3, 0), (4, 0), (5, 0)]);
        let entries: Vec<_> = found.entries.into_iter().map(|(_, entry)| entry).collect();
        // El pedido, sin las instrucciones que le agrega Atic.
        assert_eq!((entries[0].kind, entries[0].text.as_str()), (EntryKind::User, "Revisa los tests"));
        let tool = |i: usize| entries[i].tool.clone().unwrap();
        assert_eq!((tool(1).id.as_str(), tool(1).verb.as_str(), tool(1).target.as_str()), ("t1", "Bash", "cargo test"));
        assert_eq!((tool(1).status, tool(1).detail.as_deref()), (ToolStatus::Done, Some("ok")));
        assert_eq!((tool(2).status, tool(2).detail.as_deref()), (ToolStatus::Failed, Some("no existe")));
        // Corriendo: el detalle es el comando.
        assert_eq!((tool(3).status, tool(3).detail.as_deref()), (ToolStatus::Running, Some("sleep 5")));
        assert_eq!(entries[1].text, "Ejecutando cargo test");
        assert_eq!((entries[4].kind, entries[4].text.as_str()), (EntryKind::Assistant, "Listo."));
    }

    #[test]
    fn los_avisos_y_errores_de_la_conversacion_van_como_avisos() {
        use crate::code::chat::Item;
        use crate::code::provider_error::ProviderFailureCard;
        use atic_sync::EntryKind;
        let items = vec![
            user("hola"),
            Item::Notice { text: "  Sin conexión con el servidor  ".into(), error: true },
            Item::Notice { text: "Plan activado".into(), error: false },
            Item::Notice { text: "   ".into(), error: false },
            Item::Model("Opus 4.5".into()),
            Item::Compact,
            Item::ProviderFailure(ProviderFailureCard::new(None, "401 Please run /login", None)),
            Item::ProviderFailure(ProviderFailureCard::new(None, "algo raro pasó con el proveedor", None)),
            Item::Turn("3 s".into()),
            Item::Thinking("hmm".into()),
        ];
        let entries: Vec<_> = chat_entries(&items, 60).entries.into_iter().map(|(_, entry)| (entry.kind, entry.text)).collect();
        assert_eq!(entries.len(), 7);
        assert_eq!(entries[1], (EntryKind::Error, "Sin conexión con el servidor".to_string()));
        assert_eq!(entries[2], (EntryKind::Notice, "Plan activado".to_string()));
        assert_eq!(entries[3], (EntryKind::Notice, crate::i18n::tf("pill.code.view.switchedTo", &[("name", &"Opus 4.5")])));
        assert_eq!(entries[4], (EntryKind::Notice, crate::i18n::t("pill.code.view.compacted").to_string()));
        // Un fallo clasificado: el título y qué hacer. Uno sin clasificar: el mensaje original.
        let login = ProviderFailureCard::new(None, "401 Please run /login", None);
        assert_eq!(entries[5], (EntryKind::Error, format!("{}\n{}", login.title(), login.body())));
        assert_eq!(entries[6].0, EntryKind::Error);
        assert!(entries[6].1.ends_with("algo raro pasó con el proveedor"), "{}", entries[6].1);
    }

    #[test]
    fn un_subagente_ocupado_muestra_igual_su_pedido() {
        let mut items = vec![user("Revisa los tests")];
        items.extend((0..10).map(|i| bash(&format!("t{i}"), "ls", Some("ok"), false)));
        let found = chat_entries(&items, 4);
        assert_eq!(found.start, 7);
        let keys: Vec<_> = found.entries.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, vec![(0, 0), (7, 0), (8, 0), (9, 0), (10, 0)]);
        assert_eq!(found.entries[0].1.text, "Revisa los tests");
        // Una salida enorme llega cortada.
        let big = vec![bash("t", "cat", Some(&"á".repeat(atic_sync::MAX_TOOL_DETAIL)), false)];
        let tool = chat_entries(&big, 4).entries[0].1.tool.clone().unwrap();
        assert!(tool.truncated && tool.detail.unwrap().len() <= atic_sync::MAX_TOOL_DETAIL + '…'.len_utf8());
    }
}
