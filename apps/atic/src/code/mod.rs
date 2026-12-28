//! Atic Code: trabajar con Claude Code en una ventana, a la manera de la referencia.
//!
//! A la izquierda, los espacios de trabajo (un nombre y varias carpetas, los
//! mismos de `space/workspaces.rs`) con sus conversaciones: las abiertas y las
//! guardadas por Claude Code. Al centro, el chat. A la derecha, el árbol de
//! archivos y lo que cambió en git, con un visor de solo lectura.
//!
//! Las conversaciones las maneja el sidecar (`sidecar.rs`): un Node con el
//! Claude Agent SDK. Cada una arranca en la primera carpeta del espacio y
//! recibe las demás como `additionalDirectories`. La configuración de Claude
//! (modelo, permisos, esfuerzo, razonamiento) es por espacio (`config.rs`).
//!
//! `CODE_ALONE=1` abre solo esta ventana, sin la pill. `CODE_DEMO=1` abre
//! además una conversación de ejemplo (`demo.rs`). `CODE_OPEN` abre una pantalla al
//! arrancar, sin tomar el foco, para revisarla con una captura: `settings`,
//! `settings:1` (Claude), `settings:2` (Apariencia), `settings:3` (Atajos), `settings:5`
//! (Teléfono), `history`, `usage` o `agents`.

pub(crate) mod acp;
pub(crate) mod accounts;
mod acp_sessions;
mod agent_accounts;
mod agent_details;
mod agent_menu;
pub(crate) mod agent_setup;
pub(crate) mod app_view;
mod agents_tab;
mod backdrop;
pub(crate) mod commit_guard;
pub(crate) mod chat;
pub(crate) mod child_worktree;
pub(crate) mod config;
pub(crate) mod delegate;
mod demo;
mod devices;
mod devices_view;
mod diagram_view;
mod drafts;
mod edits;
mod editor;
mod elsewhere;
mod delegation_log;
mod recover;
mod emulator;
pub(crate) mod enter;
mod error_text;
mod file_menu;
mod file_ops;
mod file_state;
mod files;
mod find;
mod fold_bar;
pub(crate) mod git;
pub(crate) mod git_actions;
mod handoff;
mod handoff_ui;
mod highlight;
mod history_cache;
pub(crate) mod hub;
mod inbox_page;
pub(crate) mod integrate;
pub(crate) mod link;
pub(crate) mod marks;
mod mention;
mod mic;
mod migrate;
mod migrate_ui;
mod model_mention;
mod menus;
mod notify;
mod overlay;
mod palette;
mod panel;
mod path_menu;
mod peers;
mod permissions;
mod phone_ops;
mod profile;
pub(crate) mod provider_error;
mod rewind;
mod section;
mod settings_flat;
mod settings_m3;
mod settings_search;
mod setup;
mod shelf_float;
mod shortcuts;
mod sidebar;
pub(crate) mod sidecar;
mod spinners;
mod split;
mod stash;
pub(crate) mod style;
mod subagents;
mod subagents_panel;
mod pending_panel;
pub(crate) mod checks;
mod gate;
mod gate_card;
pub(crate) mod review;
mod review_ui;
mod to_test;
mod to_test_panel;
pub(crate) mod worktree_pending;
mod child_spend;
mod model_spend;
mod quota_gate;
mod quota_store;
mod subscriptions;
mod swap;
mod term_find;
mod term_links;
mod terminal;
mod thread_list;
mod tools;
mod transfer;
mod usage;
mod view;
mod vscode;
mod worktree_card;
pub(crate) mod worktree_env;
mod worktree_siblings;
pub(crate) mod worktrees;

pub(crate) use view::pasted_preview;

use crate::i18n::tf;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use base64::Engine;
use gpui::{
    actions, prelude::*, px, size, App, Bounds, ClipboardEntry, Context, Entity, EntityInputHandler, FocusHandle,
    Focusable, ImageFormat, KeyBinding, PathPromptOptions, Pixels, Point, Window,
    WindowBackgroundAppearance,
};
use serde_json::{json, Value};

use crate::kit::explorer::Explorer;
use crate::kit::viewer::Doc;
use crate::kit::workspaces::Workspaces;
use crate::text_area::TextArea;

use chat::{Applied, Chat};
use config::{ClaudeConfig, Configs};
use sidecar::{Incoming, Reply, Sidecar};

actions!(
    atic_code,
    [Send, SendAlt, AcceptSuggestion, CloseTab, PasteAttach, CloseMenu, OpenPalette, NewConversation, ToggleSidebar, ToggleSettings, Attach, SubmitAnswers, ShowFiles, ShowChanges, OpenFolder, ClearConversation, FindInChat, PrevMessage, NextMessage, NewTerminal, NextChat, PrevChat, ShowShortcuts, GoToLine]
);

/// La CPU que lleva usada el hilo actual (el de GPUI), en milisegundos.
#[cfg(windows)]
pub(crate) fn main_thread_cpu_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    if unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return 0.;
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64;
    (ticks(kernel) + ticks(user)) / 10_000.
}

/// macOS: el tiempo de CPU del hilo que llama (el principal, el de GPUI).
#[cfg(target_os = "macos")]
pub(crate) fn main_thread_cpu_ms() -> f64 {
    #[repr(C)]
    #[derive(Default)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clock: u32, out: *mut Timespec) -> i32;
    }
    // `CLOCK_THREAD_CPUTIME_ID`.
    let mut now = Timespec::default();
    // SAFETY: `now` vive durante la llamada.
    if unsafe { clock_gettime(16, &mut now) } != 0 {
        return 0.;
    }
    now.sec as f64 * 1000. + now.nsec as f64 / 1_000_000.
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn main_thread_cpu_ms() -> f64 {
    0.
}

/// El contexto de teclas de la caja del chat: Enter manda, Mayús+Enter baja de línea.
const COMPOSER: &str = "CodeComposer";
/// Cada cuánto se mira qué cambió en git, con la ventana adelante. También se mira al
/// activarla y al terminar cada respuesta: lanzar `git` seguido gastaba batería.
const CHANGES_EVERY: Duration = Duration::from_secs(20);
/// Cuadros por segundo del texto que va llegando (`redraw_on_tick`): el ritmo de los
/// spinners de gpui-m3, que a la vista es continuo. Con la ventana atrás, el de ellos.
/// Cada cuadro redibuja la ventana entera: más es batería sin diferencia a la vista.
const STREAM_FPS: f32 = 15.;
const STREAM_FPS_BACKGROUND: f32 = 4.;
/// Por los demás eventos de una conversación a la vista (herramientas, contexto…), a lo más
/// tantos redibujos por segundo, en la grilla de los spinners.
const EVENT_FPS: f32 = 30.;
/// Lo mismo para una que no se ve: solo puede cambiar algo chico de la barra.
const HIDDEN_EVENT_FPS: f32 = 2.;

/// Los atajos salen de `shortcuts::TABLE` con lo que el usuario cambió (Configuración > Atajos).
pub fn bind_keys(cx: &mut App) {
    shortcuts::bind_keys(cx, &Configs::load().shortcuts);
}

/// Lo que ocupa el centro de la ventana.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Chat,
    History,
    /// «Por revisar» (`inbox_page`).
    Inbox,
}

/// Los menús de la caja de texto y de la barra de estado.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    /// Modelo y esfuerzo.
    Model,
    /// «/»: comandos de Claude Code y acciones.
    Actions,
    /// El modo de permisos.
    Mode,
    /// El proyecto, desde la pantalla de inicio.
    Project,
}

/// Una capa flotante que se cerró con un clic fuera de ella (ver `note_dismiss`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Dismissed {
    Menu(Menu),
    Pop(usage::Pop),
    Profile,
    Style,
}

/// Lo que va con el próximo mensaje: una imagen (se manda como imagen) o un
/// archivo (se manda su ruta, para que Claude lo lea).
#[derive(Clone)]
pub enum Attachment {
    /// `image` es la misma imagen ya lista para su miniatura; `size` es su ancho y alto
    /// (px), para que la miniatura conserve la proporción.
    Image { name: String, media_type: &'static str, data: String, image: Arc<gpui::Image>, size: (f32, f32) },
    File(PathBuf),
    /// Un texto largo pegado en la caja: al enviar se guarda como archivo .md y el mensaje
    /// solo lo nombra (`pasted_ref`); si no se puede guardar, va dentro, en su propio bloque.
    Pasted { text: String, lines: usize },
    /// Lo seleccionado en el chat con «Citar»: va al comienzo del mensaje como cita (`> línea`)
    /// y en la caja se ve como un chip, no como texto.
    Quote(String),
}

/// Un pegado con al menos tantas líneas o tantos caracteres se vuelve adjunto.
const PASTE_MIN_LINES: usize = 20;
const PASTE_MIN_CHARS: usize = 2000;

/// Cómo nombra el mensaje un pegado largo guardado como archivo:
/// `(Texto pegado adjunto: "/ruta/pegado-….md", 120 líneas)`. La ruta va entre comillas
/// porque la carpeta de datos puede tener espacios («Application Support»).
const PASTED_REF: &str = "(Texto pegado adjunto: ";

/// Un pegado largo ya guardado como archivo, nombrado en un mensaje.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PastedRef {
    pub path: PathBuf,
    pub lines: usize,
}

/// La línea que va en el mensaje en vez del texto pegado.
fn pasted_ref(path: &str, lines: usize) -> String {
    format!("{PASTED_REF}\"{path}\", {lines} líneas)")
}

fn parse_pasted_ref(line: &str) -> Option<PastedRef> {
    let rest = line.strip_prefix(PASTED_REF)?.strip_suffix(" líneas)")?;
    let (path, lines) = rest.rsplit_once(", ")?;
    let path = path.strip_prefix('"')?.strip_suffix('"')?;
    Some(PastedRef { path: PathBuf::from(path), lines: lines.parse().ok()? })
}

/// El mensaje sin los pegados guardados que lleva al final, y esos pegados en orden.
pub(crate) fn split_pasted_refs(message: &str) -> (&str, Vec<PastedRef>) {
    let mut rest = message.trim_end();
    let mut refs = Vec::new();
    loop {
        let (head, last) = match rest.rfind("\n\n") {
            Some(at) => (&rest[..at], &rest[at + 2..]),
            None => ("", rest),
        };
        let Some(found) = parse_pasted_ref(last) else {
            break;
        };
        refs.push(found);
        rest = head;
    }
    refs.reverse();
    (rest, refs)
}

/// `message` con las citas al comienzo, en un solo bloque `> línea`.
pub(crate) fn with_quotes(quotes: &[String], message: String) -> String {
    if quotes.is_empty() {
        return message;
    }
    let block = quotes.join("\n>\n");
    if message.is_empty() { block } else { format!("{block}\n\n{message}") }
}

/// La cita con que empieza un mensaje (sin los `> `) y el resto del mensaje; sin cita, `None`.
pub(crate) fn split_quote(message: &str) -> (Option<String>, &str) {
    let mut end = 0;
    let mut lines = Vec::new();
    for line in message.split_inclusive('\n') {
        let Some(rest) = line.trim_end().strip_prefix('>') else {
            break;
        };
        lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        end += line.len();
    }
    if lines.is_empty() {
        return (None, message);
    }
    (Some(lines.join("\n").trim().to_string()), message[end..].trim_start_matches('\n'))
}

/// El mensaje sin la lista «(Archivos adjuntos: @a @b)» que lleva al final (y sin el texto
/// que pone `compose_message_with` cuando solo hay archivos), y esas rutas en orden.
pub(crate) fn split_attached_files(message: &str) -> (&str, Vec<String>) {
    let rest = message.trim_end();
    let (head, last) = match rest.rfind("\n\n") {
        Some(at) => (&rest[..at], &rest[at + 2..]),
        None => ("", rest),
    };
    let Some(list) = last.strip_prefix(FILES_OPEN).and_then(|list| list.strip_suffix(')')) else {
        return (message, Vec::new());
    };
    let files: Vec<String> = list.split(" @").map(|file| file.strip_prefix('@').unwrap_or(file).to_string()).filter(|file| !file.is_empty()).collect();
    if files.is_empty() {
        return (message, Vec::new());
    }
    (if head == FILES_ONLY_TEXT { "" } else { head }, files)
}

/// El nombre del archivo del pegado `n` (desde 1) de un mensaje enviado a la hora `stamp`.
fn pasted_file_name(stamp: &str, n: usize) -> String {
    format!("pegado-{stamp}-{n}.md")
}

/// Dónde se guardan los pegados largos: en los datos de Atic, no en el repo del usuario.
fn pasted_root() -> Option<PathBuf> {
    crate::paths::file("code-attachments")
}

/// La carpeta de los pegados, creada, para darla al agente en `additionalDirectories`: así
/// Claude los lee sin pedir permiso.
pub(crate) fn pasted_dir_for_agent() -> Option<PathBuf> {
    pasted_root().filter(|root| std::fs::create_dir_all(root).is_ok())
}

/// La hora con que se nombran los pegados de un mensaje.
pub(crate) fn pasted_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d-%H%M%S").to_string()
}

/// Guarda un pegado largo en la carpeta de la conversación `folder` (su sesión o su clave).
pub(crate) fn save_long_paste(folder: &str, stamp: &str, n: usize, text: &str) -> Option<PathBuf> {
    save_pasted(&pasted_root()?.join(folder), stamp, n, text)
}

/// Guarda un pegado largo en `dir` como `pegado-<stamp>-<n>.md`, sin pisar otro que ya esté.
fn save_pasted(dir: &std::path::Path, stamp: &str, mut n: usize, text: &str) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let mut path = dir.join(pasted_file_name(stamp, n));
    while path.exists() {
        n += 1;
        path = dir.join(pasted_file_name(stamp, n));
    }
    std::fs::write(&path, text).ok()?;
    Some(path)
}

/// ¿Este texto pegado es tan largo que va como adjunto y no en la caja?
pub(crate) fn is_long_paste(text: &str) -> bool {
    text.chars().count() >= PASTE_MIN_CHARS || text.lines().count() >= PASTE_MIN_LINES
}

/// Cómo abre `compose_message_with` la lista de archivos adjuntos de un mensaje.
const FILES_OPEN: &str = "(Archivos adjuntos: ";
/// El texto que lleva un mensaje con archivos y nada escrito.
const FILES_ONLY_TEXT: &str = "Revisa los archivos adjuntos.";

const PASTED_OPEN: &str = "<texto pegado>";
const PASTED_CLOSE: &str = "</texto pegado>";

/// Dónde va el ↑ / ↓ del historial: qué mensaje enviado se ve (0 = el último) y
/// lo que había escrito antes de empezar a navegar.
struct PromptNav {
    key: String,
    pos: usize,
    draft: String,
}

/// El siguiente paso del historial con ↑ (`up`) o ↓ desde `current` (el mensaje que se ve,
/// 0 = el último) entre `len`. `None`: no hay a dónde ir; `Some(None)`: volver a lo que
/// se estaba escribiendo; `Some(Some(i))`: mostrar el mensaje `i`.
fn recall_step(current: Option<usize>, len: usize, up: bool) -> Option<Option<usize>> {
    match (current, up) {
        (None, true) => (len > 0).then_some(Some(0)),
        (Some(i), true) => (i + 1 < len).then_some(Some(i + 1)),
        (None, false) => None,
        (Some(0), false) => Some(None),
        (Some(i), false) => Some(Some(i - 1)),
    }
}

/// Lo que el usuario escribió en un mensaje ya compuesto: sin los bloques de texto pegado,
/// la lista de archivos adjuntos ni la nota de contexto del editor que agrega `compose_message`.
pub(crate) fn typed_prompt(message: &str) -> String {
    let mut text = split_quote(split_pasted_refs(message).0).1;
    if text.starts_with(PASTED_OPEN) {
        text = "";
    } else if let Some(at) = text.find(&format!("\n\n{PASTED_OPEN}\n")) {
        text = &text[..at];
    }
    let files_marker = format!("\n\n{FILES_OPEN}");
    for marker in [files_marker.as_str(), "\n\n(Contexto: @"] {
        if let Some(at) = text.rfind(marker) {
            if text[at..].trim_end().ends_with(')') && !text[at + 2..].contains("\n\n") {
                text = &text[..at];
            }
        }
    }
    text.trim().to_string()
}

pub(crate) fn image_type(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_string_lossy().to_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Como mucho, las imágenes de un mensaje (como en la referencia).
pub(crate) const MAX_IMAGES: usize = 10;
/// Dos Esc seguidos dentro de este tiempo abren el Rewind.
const DOUBLE_ESC: Duration = Duration::from_millis(500);

/// El texto que se manda, como `send` de la referencia: el contexto del editor, los archivos
/// adjuntos como `@ruta` al final y, si solo hay imágenes, un texto por defecto.
pub(crate) fn compose_message(text: &str, context: Option<&str>, files: &[String], images: bool) -> String {
    compose_message_with(text, context, files, images, &[])
}

/// Como `compose_message`, y con los textos largos pegados al final, cada uno en su bloque
/// `<texto pegado>…</texto pegado>` (solos, si no se escribió nada).
pub(crate) fn compose_message_with(text: &str, context: Option<&str>, files: &[String], images: bool, pasted: &[String]) -> String {
    let mut full = text.to_string();
    // El archivo y las líneas del editor a la vista (la referencia: `(Contexto: @ruta, líneas 3-9)`).
    if let (Some(note), false) = (context, text.is_empty()) {
        full = format!("{text}\n\n{note}");
    }
    if !files.is_empty() {
        let base = if text.is_empty() { FILES_ONLY_TEXT } else { full.as_str() };
        let list: Vec<String> = files.iter().map(|f| format!("@{f}")).collect();
        full = format!("{base}\n\n{FILES_OPEN}{})", list.join(" "));
    }
    for block in pasted {
        let block = format!("{PASTED_OPEN}\n{}\n{PASTED_CLOSE}", block.trim_end_matches('\n'));
        full = if full.is_empty() { block } else { format!("{full}\n\n{block}") };
    }
    if full.is_empty() && images {
        full = "Mira la imagen adjunta.".into();
    }
    full
}

/// `message` con los pegados guardados (ruta y líneas) nombrados al final, uno por párrafo.
pub(crate) fn with_pasted_refs(message: String, saved: &[(String, usize)]) -> String {
    let mut full = message;
    for (path, lines) in saved {
        let line = pasted_ref(path, *lines);
        full = if full.is_empty() { line } else { format!("{full}\n\n{line}") };
    }
    full
}

/// El borrador con `text` al final: separado por un espacio si lo escrito no
/// termina en uno (como `insert` de la referencia).
fn append_draft(draft: &str, text: &str) -> String {
    if draft.is_empty() || draft.ends_with(char::is_whitespace) {
        format!("{draft}{text}")
    } else {
        format!("{draft} {text}")
    }
}

/// La línea de estado bajo la caja, como la de la referencia: modelo · contexto N% ·
/// $costo y, si ya hubo una respuesta, cuánto tardó.
fn status_line(model: &str, context: Option<(u64, u64)>, cost: f64, last_ms: Option<u64>) -> String {
    let pct = context.filter(|(_, max)| *max > 0).map_or(0, |(used, max)| (used as f64 / max as f64 * 100.).round() as u64);
    let mut line = tf("pill.code.mod.statusLine", &[("model", &model), ("pct", &pct), ("cost", &format!("{cost:.2}"))]);
    if let Some(ms) = last_ms {
        line.push_str(&format!(" · {:.1} s", ms as f64 / 1000.));
    }
    line
}

/// La ruta de un adjunto relativa a la carpeta del proyecto que la contiene
/// (con `/`, como las menciones de Claude Code); fuera de ellas, la completa.
pub(crate) fn relative_to(path: &std::path::Path, roots: &[PathBuf]) -> String {
    for root in roots {
        if let Ok(rest) = path.strip_prefix(root) {
            let rest = rest.to_string_lossy().replace('\\', "/");
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    path.display().to_string()
}

/// La misma ruta aunque cambien las barras o las mayúsculas (Windows).
fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

/// El «espacio» de los chats sueltos (sin proyecto): no está en la lista de
/// espacios. Corren en una carpeta propia para no mezclarse con ningún
/// proyecto, como `~/.referencia/chats` en la referencia.
pub const LOOSE: u64 = u64::MAX;
/// Lo que se le dice a Claude en un chat suelto (el de la referencia).
/// La sesión de sondeo: una de Claude Code abierta sin mensajes, solo para saber qué
/// modelos hay (con sus nombres completos), la cuenta y el uso antes de la primera
/// conversación. Es el precalentado de la referencia; no gasta nada hasta que se le escribe, y
/// nunca se le escribe.
const PROBE: &str = "__probe";
/// Cada cuánto se mira si Claude Code se actualizó (para traer sus modelos nuevos).
const CLAUDE_CHECK_EVERY: Duration = Duration::from_secs(60);

/// La fecha del ejecutable de `claude`: cambia cuando se actualiza.
fn claude_stamp() -> Option<std::time::SystemTime> {
    sidecar::claude_path().and_then(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
}
/// Motivo por el que el compositor está deshabilitado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerBlocked {
    /// Ningún proveedor listo (`no_provider_ready`).
    NoProvider,
}

pub(crate) const LOOSE_CONTEXT: &str = "El usuario abrió un chat suelto en Atic Code, sin proyecto: es una conversación general. No asumas que hay un repositorio o código de por medio salvo que lo mencione.";

/// La clave que sigue (o la anterior) a `current` en `keys`, dando la vuelta; sin `current`
/// en la lista, la primera (o la última). `None` si no hay a cuál pasar.
fn cycled(keys: &[String], current: Option<&str>, forward: bool) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let next = match keys.iter().position(|k| Some(k.as_str()) == current) {
        Some(at) if forward => (at + 1) % keys.len(),
        Some(at) => (at + keys.len() - 1) % keys.len(),
        None if forward => 0,
        None => keys.len() - 1,
    };
    (Some(keys[next].as_str()) != current).then(|| keys[next].clone())
}

/// A dónde sigue una conversación traspasada en el mismo chat (`transfer.rs`):
/// la sesión vieja se cierra y la próxima abre con esto.
struct TransferDest {
    acp: Option<&'static str>,
    acp_cfg: Option<chat::AcpConfig>,
    want_model: Option<String>,
    want_effort: Option<String>,
    account: Option<String>,
}

/// Con qué se arma el separador de un traspaso en el mismo chat.
struct TransferSeed {
    from_provider: String,
    from_label: String,
    to_provider: String,
    to_label: String,
    turns: usize,
    prompt: String,
    /// Presupuesto con que se armó el contexto: para reintentar más chico.
    budget: usize,
    prev_session: Option<String>,
    prev_account: Option<String>,
}

/// La carpeta de los chats sueltos, dentro de los datos de Atic.
pub(crate) fn loose_dir() -> Option<PathBuf> {
    crate::paths::file("code-chats")
}

#[derive(Clone)]
pub struct SessionInfo {
    pub session_id: String,
    pub title: String,
    /// La última actividad (segundos o milisegundos desde 1970).
    pub modified: Option<f64>,
    /// La rama de git en la que quedó, si Claude Code la anotó.
    pub branch: Option<String>,
    /// El agente ACP que la tuvo (`codex`); `None`: Claude.
    pub agent: Option<&'static str>,
}

/// Como mucho estas conversaciones con su proceso de Claude abierto
/// (`MAX_LIVE` de la referencia): las demás se retoman al escribirles.
const MAX_LIVE: usize = 4;
/// Una conversación abierta que no se usa por este rato cierra su proceso de
/// Claude (cientos de MB): sigue en la lista y se retoma al escribirle.
const IDLE_CLOSE: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Cada cuánto se busca alguna así (y alguna para compactar: `COMPACT_IDLE_AFTER`).
const IDLE_CHECK: std::time::Duration = std::time::Duration::from_secs(30);
/// El caché de prompts de Anthropic dura 5 minutos: una conversación grande que
/// lleva este rato sin uso se compacta mientras el caché sigue tibio (sale barato
/// y queda más chica al retomarla). Es menor que `IDLE_CLOSE`, así que se
/// compacta antes de que se cierre su proceso; con `IDLE_CHECK` de 30 s ocurre
/// entre el minuto 4:00 y el 4:30.
const COMPACT_IDLE_AFTER: std::time::Duration = std::time::Duration::from_secs(4 * 60);
/// «Contexto grande»: desde este porcentaje del máximo...
const COMPACT_MIN_PERCENT: u64 = 40;
/// ...o desde estos tokens.
const COMPACT_MIN_TOKENS: u64 = 80_000;

/// Cuánto sin uso antes de compactar. En debug, `ATIC_COMPACT_IDLE_SECS=20` lo
/// acorta para probar sin esperar 4 minutos (en release se ignora).
fn compact_idle_after() -> std::time::Duration {
    #[cfg(debug_assertions)]
    {
        if let Some(secs) = std::env::var("ATIC_COMPACT_IDLE_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
            return std::time::Duration::from_secs(secs);
        }
    }
    COMPACT_IDLE_AFTER
}

/// Lo que se mira de una conversación para decidir si toca compactarla por inactividad.
struct CompactProbe {
    /// El ajuste «Compactar conversaciones inactivas» de su espacio.
    enabled: bool,
    /// Es de Claude (los agentes ACP no compactan así).
    claude: bool,
    live: bool,
    /// Un turno, un permiso o una tarea en segundo plano (`Chat::in_use`).
    in_use: bool,
    queued: usize,
    context: Option<(u64, u64)>,
    idle: std::time::Duration,
    /// Ya se compactó en este período sin uso (`Chat::idle_compacted`).
    done: bool,
    /// Lo último que pasó en la conversación fue una compactación.
    ends_compacted: bool,
    /// La ventana se está cerrando.
    closing: bool,
}

/// Lo que se mira de una conversación para decidir si toca compactarla por haber pasado el
/// umbral de contexto elegido.
struct AutoCompactProbe {
    /// El ajuste «Autocompactar al llegar a» de su espacio, en tokens (0: no).
    threshold: u64,
    claude: bool,
    live: bool,
    in_use: bool,
    queued: usize,
    used: Option<u64>,
    ends_compacted: bool,
    closing: bool,
}

/// ¿Toca compactar ahora por haber pasado el umbral? Solo con la conversación quieta, y no
/// otra vez mientras lo último que pasó fue la compactación (si no baja del umbral, espera al
/// siguiente turno en vez de repetirla sin parar).
fn compact_over_threshold(p: &AutoCompactProbe) -> bool {
    p.threshold > 0 && p.claude && p.live && !p.in_use && p.queued == 0 && !p.closing && !p.ends_compacted && p.used.is_some_and(|used| used >= p.threshold)
}

/// Cuánto falta para que el umbral de autocompactado se cumpla: desde este porcentaje se avisa.
const COMPACT_AHEAD_PERCENT: u64 = 90;

/// Qué avisar sobre la próxima compactación automática de una conversación de Claude.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactAhead {
    /// Ya pasó el umbral: se compacta al terminar el turno que va.
    AfterTurn,
    /// Cerca del umbral: el próximo mensaje podría cruzarlo (faltan `left` tokens).
    Soon { left: u64 },
}

fn compact_ahead(threshold: u64, used: Option<u64>, claude: bool, ends_compacted: bool) -> Option<CompactAhead> {
    let used = used?;
    if threshold == 0 || !claude {
        return None;
    }
    if used >= threshold {
        // Recién compactada y todavía arriba del umbral: no se repite hasta el turno siguiente.
        return (!ends_compacted).then_some(CompactAhead::AfterTurn);
    }
    (used * 100 >= threshold * COMPACT_AHEAD_PERCENT).then_some(CompactAhead::Soon { left: threshold - used })
}

/// El contexto pesa lo bastante como para que compactar valga la pena.
fn context_is_big(context: Option<(u64, u64)>) -> bool {
    context.is_some_and(|(used, max)| used >= COMPACT_MIN_TOKENS || (max > 0 && used * 100 >= max * COMPACT_MIN_PERCENT))
}

/// La conversación termina en una compactación (se ignoran las marcas que el
/// turno deja después: su resumen, avisos, cambios de modelo).
fn ends_compacted(items: &[chat::Item]) -> bool {
    items.iter().rev().find(|item| !matches!(item, chat::Item::Turn(_) | chat::Item::Notice { .. } | chat::Item::Model(_))).is_some_and(|item| matches!(item, chat::Item::Compact))
}

/// ¿Toca compactar esta conversación ahora, por inactividad? Una sola vez por
/// período sin uso.
fn compact_when_idle(p: &CompactProbe, after: std::time::Duration) -> bool {
    p.enabled
        && p.claude
        && p.live
        && !p.in_use
        && p.queued == 0
        && !p.closing
        && !p.done
        && !p.ends_compacted
        && p.idle >= after
        && context_is_big(p.context)
}

/// Cuánto se ve de una conversación, para saber cuándo redibujar por sus eventos.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Seen {
    /// En un panel, o la activa.
    Shown,
    /// Subagente (o nieto) de una que se ve: su tarjeta muestra el estado y el reloj.
    Kin,
    Hidden,
}

/// Cuándo redibujar por un evento del agente.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Redraw {
    Now,
    /// Junto con lo que llegue en el mismo tick (`EVENT_FPS`).
    Soon,
    /// Igual, a `HIDDEN_EVENT_FPS`.
    Later,
    /// El texto que llega: solo el hilo (`redraw_on_tick`).
    Stream,
    Skip,
}

fn seen_of<'a>(key: &'a str, shown: &[String], active: Option<&str>, parent_of: impl Fn(&str) -> Option<&'a str>) -> Seen {
    let visible = |key: &str| active == Some(key) || shown.iter().any(|k| k == key);
    if visible(key) {
        return Seen::Shown;
    }
    let mut current = key;
    // Con tope: una delegación mal anotada no puede dejar esto girando.
    for _ in 0..8 {
        let Some(parent) = parent_of(current) else { break };
        if visible(parent) {
            return Seen::Kin;
        }
        current = parent;
    }
    Seen::Hidden
}

fn redraw_for(event: &str, seen: Seen) -> Redraw {
    match event {
        // Lo que el usuario está esperando, o lo que cambia la fila de la barra: al tiro.
        "permission" | "permission_cancel" | "result" | "error" | "closed" | "notice" | "session" | "turn" | "external" | "fatal" => Redraw::Now,
        // El texto de una conversación que no se ve no está en ninguna parte; el de un
        // subagente tampoco, pero mientras escribe avanza el reloj de su tarjeta.
        "stream" => match seen {
            Seen::Shown => Redraw::Stream,
            Seen::Kin => Redraw::Later,
            Seen::Hidden => Redraw::Skip,
        },
        _ if seen == Seen::Shown => Redraw::Soon,
        _ => Redraw::Later,
    }
}

/// ¿Hay que armar un temporizador para redibujar en `due`? No si ya hay uno que llega antes
/// o en el mismo tick.
fn needs_timer(pending: Option<std::time::Instant>, due: std::time::Instant) -> bool {
    pending.is_none_or(|at| due + Duration::from_millis(2) < at)
}

/// Lo que pidió redibujar desde la última mirada de `note_frame`, para que el registro diga
/// la causa.
#[derive(Default)]
struct RedrawLog {
    /// Avisos de la vista entera (`observe_self`), vengan de donde vengan.
    notifies: u32,
    /// Eventos del agente, respuestas y ticks del streaming.
    causes: HashMap<String, u32>,
}

impl RedrawLog {
    fn note(&mut self, cause: String) {
        *self.causes.entry(cause).or_default() += 1;
    }

    fn note_event(&mut self, event: String, seen: Seen) {
        self.note(match seen {
            Seen::Shown => event,
            Seen::Kin => format!("{event} (subagente)"),
            Seen::Hidden => format!("{event} (oculto)"),
        });
    }

    /// Cuántos avisos hubo y las causas, de más a menos; queda todo en cero.
    fn take(&mut self) -> (u32, String) {
        let mut causes: Vec<(String, u32)> = self.causes.drain().collect();
        causes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let list = causes.iter().take(8).map(|(cause, n)| format!("{cause} ×{n}")).collect::<Vec<_>>().join(", ");
        (std::mem::take(&mut self.notifies), list)
    }
}

/// Las abiertas que pasaron `after` sin usarse y se pueden cerrar, salvo las
/// que están a la vista (`shown`). `live` es como en `idle_to_close`.
fn idle_expired(live: &[(String, std::time::Instant, bool)], shown: &[String], now: std::time::Instant, after: std::time::Duration) -> Vec<String> {
    live.iter()
        .filter(|(key, used, closable)| *closable && !shown.contains(key) && now.saturating_duration_since(*used) >= after)
        .map(|(key, _, _)| key.clone())
        .collect()
}

/// Las conversaciones abiertas que hay que cerrar para quedar en `max`: las
/// que llevan más tiempo sin usarse, nunca la visible. `live` trae, por cada
/// abierta, su clave, su último uso y si se puede cerrar (no trabaja, no
/// espera un permiso y tiene sesión para retomarla).
fn idle_to_close(live: &[(String, std::time::Instant, bool)], active: Option<&str>, max: usize) -> Vec<String> {
    if live.len() <= max {
        return Vec::new();
    }
    let mut idle: Vec<&(String, std::time::Instant, bool)> =
        live.iter().filter(|(key, _, closable)| *closable && Some(key.as_str()) != active).collect();
    idle.sort_by_key(|(_, used, _)| *used);
    idle.into_iter().take(live.len() - max).map(|(key, _, _)| key.clone()).collect()
}

/// Qué se pide al cerrar una conversación del todo (su «×»).
#[derive(Debug, PartialEq, Eq)]
enum Close {
    /// Cerrar su sesión: la de Claude, o el agente ACP con su proceso.
    Session,
    /// Cortar en el proceso del agente un agente ACP que esta ventana no tiene enganchado.
    Agent,
}

/// Cerrar una conversación la corta, como siempre (también a un subagente: deja de trabajar
/// y nadie espera su resultado). Un agente ACP sin la sesión enganchada (se cortó la conexión
/// con el proceso del agente) puede seguir vivo allá: también se corta.
fn close_request(chat: &Chat) -> Option<Close> {
    match (chat.live, chat.acp.is_some()) {
        (true, _) => Some(Close::Session),
        (false, true) => Some(Close::Agent),
        (false, false) => None,
    }
}

/// Qué hacer con una conversación que el proceso del agente devuelve en el saludo cuando la
/// pill ya tiene un chat de la misma sesión de Claude con otra clave. Una sesión, un proceso:
/// dos escribiendo el mismo archivo lo parten en dos cadenas.
#[derive(Debug, PartialEq, Eq)]
enum Twin {
    /// El chat de la pill toma el lugar del retomado (el de la pill se queda sin proceso).
    Replace,
    /// El retomado está libre y el de la pill sigue vivo: se cierra el retomado.
    CloseAdopted,
    /// Los dos trabajan: ninguno se puede cortar sin perder un turno.
    Both,
}

fn twin_plan(twin_alive: bool, twin_in_use: bool, adopted_busy: bool) -> Twin {
    match (twin_alive, twin_in_use, adopted_busy) {
        (false, _, _) => Twin::Replace,
        (true, _, false) => Twin::CloseAdopted,
        (true, false, true) => Twin::Replace,
        (true, true, true) => Twin::Both,
    }
}

/// Otra conversación de Claude con la misma sesión que `key` y su proceso abierto (con si
/// está trabajando), cuando `key` todavía no lo tiene: abrirle otro partiría la sesión.
fn live_twin(chats: &[Chat], key: &str) -> Option<(String, bool)> {
    let chat = chats.iter().find(|c| c.key == key).filter(|c| !c.live && c.acp.is_none())?;
    let session = chat.session_id.as_deref()?;
    chats
        .iter()
        .find(|c| c.key != key && c.live && c.acp.is_none() && c.session_id.as_deref() == Some(session))
        .map(|c| (c.key.clone(), c.in_use()))
}

/// Las hijas (y la cadena) que apuntaban a la clave `old` de su madre pasan a `new`.
/// Devuelve las que cambiaron, para guardarles el `tag` de nuevo.
fn hand_over_children(chats: &mut [Chat], old: &str, new: &str) -> Vec<String> {
    let mut moved = Vec::new();
    for chat in chats.iter_mut() {
        let Some(delegation) = chat.delegation.as_mut() else {
            continue;
        };
        let parent = delegation.parent == old;
        if parent {
            delegation.parent = new.to_string();
        }
        if delegation.root == old {
            delegation.root = new.to_string();
        }
        if parent {
            moved.push(chat.key.clone());
        }
    }
    moved
}

/// La pestaña a la vista del panel derecho (`panel.rs`). Archivos y Cambios siempre
/// están; las demás existen mientras haya algo abierto: el diff del visor (`doc`), la
/// pestaña elegida del editor (`tabs`) o la de la terminal acoplada a la derecha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Files,
    Changes,
    Diff,
    File,
    Term,
}

pub struct CodeView {
    focus: FocusHandle,
    workspaces: Workspaces,
    configs: Configs,
    sidecar: Arc<Sidecar>,
    /// Los agentes ACP (OpenCode, Cursor, Grok, Antigravity): sus conversaciones van aquí.
    acp: Arc<acp::Hub>,
    /// Los agentes ACP instalados en esta máquina (por su CLI).
    acp_installed: Vec<&'static str>,
    /// El agente elegido para la próxima conversación (`None` es Claude).
    next_agent: Option<&'static str>,
    /// La cuenta elegida para la próxima conversación, con su proveedor (`None`
    /// es la de siempre o la que toque por proyecto o predeterminada; fase B2).
    next_account: Option<(accounts::AccountProvider, String)>,
    /// Lo que cada agente ACP deja elegir antes de escribir: lo leído de una sesión de
    /// prueba y lo que el usuario eligió para la próxima conversación.
    acp_drafts: HashMap<&'static str, chat::AcpConfig>,
    /// Los agentes cuya sesión de prueba está en curso.
    acp_probing: std::collections::HashSet<&'static str>,
    /// Lo último leído de cada agente (para guardarlo y mostrarlo al instante al volver
    /// a abrir la ventana).
    acp_raw: HashMap<&'static str, Value>,
    /// El buscador del submenú de modelos (OpenCode tiene cientos).
    model_filter: Entity<gpui_m3::TextField>,
    /// El filtro de los submenús de estilo, subagentes y comandos.
    sub_filter: Entity<gpui_m3::TextField>,
    /// La versión de cada CLI de agente (`None`: no está), para la pestaña «Agentes».
    agent_versions: HashMap<&'static str, Option<String>>,
    /// La última versión publicada (npm) de los CLI que la publican, para «→ nueva».
    agent_latest: HashMap<&'static str, Option<String>>,
    /// Se está preguntando la última versión (no se pide dos veces).
    latest_loading: bool,
    /// Lo que se sabe de cada cuenta multicuenta (por CLI e id), para sus filas.
    account_infos: HashMap<(String, String), agent_accounts::AccountInfo>,
    /// Se están leyendo las cuentas (no se pide dos veces).
    accounts_loading: bool,
    /// Algo cambió (agregar, quitar, salir, predeterminada): el próximo sondeo
    /// refresca las filas aunque no haya un login en curso.
    accounts_dirty: bool,
    /// El menú ⋮ abierto de una cuenta (CLI e id).
    account_menu: Option<(String, String)>,
    /// El diálogo «Agregar cuenta», si está abierto.
    account_dialog: Option<agent_accounts::AccountDialog>,
    /// La cuenta por quitar con confirmación (CLI e id).
    account_confirm: Option<(String, String)>,
    /// Agentes instalados cuya carpeta no está en el PATH persistido del usuario (solo Windows): ofrecen «Agregar al PATH».
    agent_path_offers: HashMap<&'static str, PathBuf>,
    versions_loading: bool,
    chats: Vec<Chat>,
    /// La clave de la conversación a la vista; ninguna es una nueva por empezar.
    active: Option<String>,
    history: HashMap<u64, Vec<SessionInfo>>,
    explorer: Explorer,
    /// Los repositorios del espacio con lo que cambió.
    repos: Vec<git::Repo>,
    /// Lo que el panel de cambios está haciendo en git (push/pull, confirmar).
    git: git_actions::GitState,
    /// Los grupos del panel de cambios plegados (por raíz).
    collapsed_repos: HashSet<PathBuf>,
    /// Se está actualizando git a pedido (el spinner del panel).
    refreshing: bool,
    /// La búsqueda del panel Archivos, el índice (de qué carpetas y sus
    /// archivos) y si se está armando.
    file_search: Entity<gpui_m3::TextField>,
    file_index: Option<(Vec<PathBuf>, Arc<Vec<files::Indexed>>)>,
    indexing: bool,
    /// El panel de la derecha, si está abierto, y su pestaña a la vista.
    side: Option<Side>,
    /// El panel lo abrió un archivo, una consola o el diff (no Archivos ni Cambios): al
    /// cerrar esa pestaña se cierra el panel, en vez de quedarse en Cambios.
    panel_by_item: bool,
    /// El diff y los archivos abiertos (pestañas) de la conversación activa.
    doc: Option<Doc>,
    tabs: editor::Tabs,
    /// Los de las demás, hasta que se vuelva a ellas (`panel::sync_panel_owner`).
    shelf: panel::Shelf,
    /// El último archivo abierto: queda resaltado en el árbol.
    active_file: Option<PathBuf>,
    /// El cursor del teclado en el árbol de Archivos: se mueve con ↑↓ y se ve
    /// distinto del archivo abierto (que es `active_file`).
    file_cursor: Option<PathBuf>,
    composer: Entity<TextArea>,
    /// La lista de @-menciones abierta (y lo último que mostró, para su salida).
    mention: Option<mention::Mention>,
    mention_last: overlay::Last<mention::MentionShown>,
    /// Herramientas abiertas para ver su detalle.
    expanded: HashSet<String>,
    /// Las colas de mensajes abiertas tras su «N en cola», por conversación.
    queue_open: HashSet<String>,
    /// Cuándo apareció cada tanda de herramientas plegable (`tools::tool_group`): una que se
    /// cierra en vivo se muestra abierta un instante y se pliega con resorte.
    group_folds: std::cell::RefCell<HashMap<String, std::time::Instant>>,
    /// El scroll de cada lista con barra (`view::with_scrollbar`), por clave: la barra lo
    /// lee y lo mueve, así que tiene que ser el mismo cuadro tras cuadro.
    scrolls: std::cell::RefCell<HashMap<gpui::SharedString, gpui::ScrollHandle>>,
    /// Lo mismo para el visor de archivos, que es una `uniform_list`, por archivo abierto.
    doc_scrolls: std::cell::RefCell<HashMap<usize, gpui::UniformListScrollHandle>>,
    /// El mensaje recién copiado en Formal y Glass (su fila y una vuelta, para que «Copiado»
    /// se borre solo después del último clic).
    copied: Option<(usize, u64)>,
    /// El reparto del ancho entre las columnas en este cuadro (`view::Widths`).
    widths: Cell<view::Widths>,
    /// El foco de los botones de permiso en Formal y Glass, el que toca darle y los que ya
    /// lo recibieron una vez (`permissions::perm_handle`).
    perm_focus: std::cell::RefCell<HashMap<String, gpui::FocusHandle>>,
    perm_autofocus: std::cell::RefCell<Option<String>>,
    perm_autofocused: std::cell::RefCell<HashSet<String>>,
    /// Los modelos que ofrece Claude Code (de `meta`), id y nombre.
    models: Vec<(String, String)>,
    settings_open: bool,
    /// En la configuración: también los modelos viejos de cada familia.
    more_models: bool,
    /// Con la conversación empezada, el otro proveedor que se mira en el menú «Modelo»
    /// (su CLI, `"claude"` para Claude Code): elegir uno de sus modelos migra el contexto.
    pub(super) model_browse: Option<String>,
    /// El panel de Teléfono de los Ajustes de la pill, en la pestaña Teléfono (`settings_m3`).
    phone_pane: std::cell::RefCell<Option<gpui::Entity<crate::phone_settings::PhonePane>>>,
    claude_path: Option<PathBuf>,
    /// Node, Claude Code y su sesión (`setup.rs`); `None` mientras no se revisa.
    setup: Option<setup::Setup>,
    setup_checking: bool,
    /// Hasta cuándo se sigue revisando tras correr un paso en la terminal.
    setup_poll_until: Option<std::time::Instant>,
    /// Lo que necesita cada agente (Node, npm, su CLI, su sesión), por CLI (`agent_setup.rs`).
    setup_reports: HashMap<&'static str, agent_setup::Report>,
    /// Lo último que cada proveedor dijo de su sesión, por CLI (`"claude"` es
    /// Claude): si pidió entrar, cuenta sin sesión hasta que responda, termine
    /// bien su inicio de sesión o pasen 30 minutos (ver `provider_error`).
    provider_notes: HashMap<&'static str, provider_error::ProviderNote>,
    /// Los CLI instalados la última vez que se miró (`None`: aún no se miró, como al
    /// arrancar): para avisar una sola vez cuando uno se instala con consolas abiertas.
    seen_agents: Option<HashSet<&'static str>>,
    /// Los recién instalados que ya se avisaron (una vez por instalación).
    announced_agents: HashSet<&'static str>,
    /// El aviso con el botón «Nueva consola» sigue a la vista (su generación).
    toast_console: Option<u64>,
    /// El paso de instalación que corre en la terminal, y el último que falló.
    setup_run: Option<agent_setup::Run>,
    setup_failed: Option<agent_setup::Failure>,
    /// El proveedor elegido en la tarjeta del inicio («Conecta un proveedor»): de él se
    /// ven los pasos y pasa a ser el agente del chat nuevo.
    setup_selected: Option<&'static str>,
    /// El proveedor que quedó instalado y aún no inicia sesión: su tarjeta lo celebra en verde.
    setup_fresh_install: Option<&'static str>,
    /// Inicio de sesión en curso (proveedor y hasta cuándo se revisa rápido).
    setup_login: Option<(&'static str, std::time::Instant)>,
    /// La ventana está al frente (si no, los avisos van al sistema, `notify.rs`).
    window_active: bool,
    /// Hay un redibujo del streaming esperando su tick (`redraw_on_tick`).
    stream_redraw_pending: bool,
    /// Para cuándo está armado el redibujo agrupado de los eventos (`redraw_at_most`).
    redraw_due: Option<std::time::Instant>,
    /// Qué pidió redibujar (`note_frame`).
    redraws: RedrawLog,
    /// En qué cuenta apareció cada sesión sin una anotada (`saved_account`).
    holdings: accounts::Holdings,
    /// El menú abierto y dónde se pidió.
    menu: Option<(Menu, Point<Pixels>)>,
    /// El selector de «Elegir otro proveedor» de una tarjeta de fallo: qué
    /// conversación y qué tarjeta lo abrieron (`toggle_failover`).
    pub(super) failover_open: Option<(String, usize)>,
    /// Las conversaciones que están, o estuvieron, en otro Atic (`elsewhere.rs`), por clave.
    elsewhere: HashMap<String, elsewhere::Elsewhere>,
    /// Lo último que mostraron las capas flotantes, para que salgan animadas.
    menu_last: overlay::Last<(Menu, Point<Pixels>)>,
    session_menu_last: overlay::Last<(sidebar::SessionRef, Point<Pixels>)>,
    space_menu_last: overlay::Last<(u64, Point<Pixels>)>,
    group_menu_last: overlay::Last<(u64, Point<Pixels>)>,
    pop_last: overlay::Last<usage::Pop>,
    new_space_last: overlay::Last<Vec<PathBuf>>,
    toast_last: overlay::Last<gpui::SharedString>,
    attachments: Vec<Attachment>,
    /// Borradores del compositor apartados para después (menú de acciones).
    stash: stash::Stash,
    /// Los modelos elegidos en «Enviar a varios modelos» (sus ids).
    multi_pick: HashSet<String>,
    /// Navegando los mensajes enviados con ↑ / ↓ (ver `composer_edge`).
    prompt_nav: Option<PromptNav>,
    /// Los comandos de Claude Code (de `meta`): nombre y descripción.
    commands: Vec<(String, String)>,
    /// Con qué estilo, modo y acento se armó la caja de texto (cambian sus colores).
    composer_style: (style::Style, bool, Option<u32>),
    /// Un cambio de estilo o modo esperando al revelado circular: se aplica cuando el círculo
    /// cubre la ventana y gpui-m3 cambia su esquema (`theme_reveal`).
    pending_look: Option<(style::Style, style::Mode, gpui_m3::Scheme)>,
    /// El cambio de colores que viene ya se animó (el revelado): no mezclar otra vez.
    skip_blend: bool,
    /// En Apariencia: el selector de color propio abierto.
    accent_picker: bool,
    /// El menú de acciones de Expressive: pestaña, submenú y filtro.
    menu_tab: usize,
    menu_sub: Option<agent_menu::Sub>,
    menu_filter: Entity<gpui_m3::TextField>,
    /// El buscador del menú de proyecto (filtra por nombre, ruta y rama).
    project_filter: Entity<gpui_m3::TextField>,
    /// El próximo cuadro pasa el foco al filtro del menú de acciones (se abrió con «/»).
    focus_menu_filter: bool,
    /// Un chat abierto que se marcó como hecho: el próximo cuadro (que tiene la ventana) pasa
    /// a otro y lo cierra (`leave_settled`).
    leave_settled: Option<String>,
    /// La fila elegida con el teclado en el menú de acciones filtrado.
    menu_pick: usize,
    /// El diálogo «Migrar a otro modelo» (paso 5): a qué chat, su búsqueda y
    /// qué aviso de cuota se descartó por chat (en memoria, no se persiste).
    migrate_open: Option<migrate_ui::MigrateState>,
    pub(super) migrate_dismissed: HashMap<String, String>,
    pub(super) migrate_query: Entity<gpui_m3::TextField>,
    /// Lo último que mostró el aviso de cuota: al descartar, `Presence` lo
    /// sigue dibujando mientras sale (paso 6).
    pub(super) migrate_banner_last: std::cell::RefCell<Option<(String, Option<String>)>>,
    /// El traspaso en curso (paso 6): la llegada a Hechas entra con el tramo B.
    migrate_handoff: Option<migrate_ui::MigrateHandoff>,
    /// Los servidores MCP de la conversación (nombre, estado); `None` mientras carga.
    mcp: Option<Vec<(String, String)>>,
    /// Lo que dice `meta`: subagentes (nombre, descripción), estilos de salida y
    /// la descripción de cada modelo.
    agents: Vec<(String, String)>,
    output_styles: Vec<String>,
    model_info: HashMap<String, String>,
    toast: Option<gpui::SharedString>,
    toast_gen: u64,
    /// Las respuestas de las tarjetas de permiso de Expressive: la indicación
    /// al rechazar, la del plan, lo elegido en cada pregunta y sus «Otro…».
    perm_feedback: Entity<gpui_m3::TextField>,
    plan_feedback: Entity<gpui_m3::TextField>,
    asks: HashMap<String, permissions::AskPicks>,
    ask_other: HashMap<(String, usize), Entity<gpui_m3::TextArea>>,
    /// Los campos «Otro…» que tenían el foco en el cuadro anterior: «Otra» se elige solo cuando
    /// uno lo toma (o al escribir), no en cada cuadro; si no, elegir otra opción con el campo
    /// todavía enfocado no servía (volvía a «Otra» al tiro).
    ask_other_focused: HashSet<(String, usize)>,
    /// Archivos que se adjuntan a la respuesta de una pregunta del agente (por solicitud).
    ask_files: HashMap<String, Vec<PathBuf>>,
    /// La paleta de comandos: la entidad, si está abierta, qué hace cada fila y
    /// el comando elegido que falta ejecutar.
    palette: Entity<gpui_m3::CommandPalette>,
    palette_open: bool,
    palette_acts: Vec<palette::PaletteAct>,
    pending_palette: Option<palette::PaletteAct>,
    /// Configuración de Expressive: la pestaña, lo que se sabe de Claude Code,
    /// su actualización y la cuenta (correo, plan, organización).
    settings_tab: usize,
    /// El scroll del contenido de Ajustes: vuelve arriba al cambiar de pestaña o al buscar.
    settings_scroll: gpui::ScrollHandle,
    /// Al abrir Ajustes, el próximo cuadro enfoca su buscador (una sola vez).
    settings_focus_search: bool,
    /// «Modelos de los subagentes»: los roles desplegados (empiezan todos cerrados).
    model_roles_open: HashSet<String>,
    /// La pestaña «Atajos»: qué atajo espera tecla y el último aviso.
    shortcuts_ui: shortcuts::Ui,
    /// El buscador de la Configuración: filtra los ajustes de todas las pestañas.
    settings_search: Entity<gpui_m3::TextField>,
    /// El buscador de «Modelos de los subagentes» (General): filtra todas sus filas.
    model_pref_filter: Entity<gpui_m3::TextField>,
    claude_info: Option<settings_m3::ClaudeInfo>,
    updating_claude: bool,
    update_log: String,
    update_result: Option<(bool, String)>,
    account: Option<(Option<String>, Option<String>, Option<String>)>,
    /// «Cuenta y uso» o el mapa de agentes, y lo que muestra el primero.
    pop: Option<usage::Pop>,
    usage: Option<usage::UsageInfo>,
    /// El aviso del último evento `rate_limit` (chip bajo la caja).
    rate_alert: Option<usage::RateAlert>,
    /// El reloj del mapa de agentes (cada apertura empieza uno nuevo) y si
    /// se ven los terminados.
    agent_clock: u64,
    agents_done_open: bool,
    /// Los comandos terminados de la pestaña Agentes, desplegados.
    commands_done_open: bool,
    /// La barra lateral de Expressive: abierta o el riel, la página al
    /// centro, el menú contextual y el renombrar en el sitio.
    sidebar_open: bool,
    page: Page,
    /// «Nueva conversación» sin proyecto activo: el panel con las tres salidas
    /// (elegir proyecto, abrir carpeta, sin proyecto), en vez de un callejón
    /// que exige proyecto sin decir cómo salir.
    pub(super) new_pick: bool,
    /// Los chats sueltos de la barra: todos o los últimos cinco.
    loose_all: bool,
    /// Los espacios con la repisa «Hechas» abierta en la barra.
    settled_open: HashSet<u64>,
    /// Lo mismo para la repisa «Pospuestas».
    snoozed_open: HashSet<u64>,
    /// De cada repisa abierta (su clave y si es «Pospuestas»): cuándo se abrió y cuánto muestra.
    shelf_views: HashMap<(u64, bool), sidebar::ShelfView>,
    /// El scroll de la barra y la cabecera pegada de una repisa abierta (`shelf_float.rs`).
    side_floats: shelf_float::SideFloats,
    /// Al arrastrar una conversación por la barra: la fila sobre la que está y si cae antes
    /// (`true`) o después de ella.
    side_drop: Option<(String, bool)>,
    /// Lo que devuelve «Deshacer» mientras su aviso sigue a la vista: la generación del aviso y
    /// las marcas de antes.
    undo: Option<(u64, marks::MarksSnap)>,
    session_menu: Option<(sidebar::SessionRef, Point<Pixels>)>,
    /// El menú del clic derecho del panel Archivos (`file_menu.rs`).
    file_menu: Option<file_menu::FileTarget>,
    file_menu_last: overlay::Last<file_menu::FileTarget>,
    /// El menú del clic derecho sobre un enlace o una ruta del chat (`path_menu.rs`).
    chat_target: Option<path_menu::ChatTarget>,
    chat_target_last: overlay::Last<path_menu::ChatTarget>,
    /// Lo ya comprobado del chat: (espacio, texto) → ruta si existe (`path_menu.rs`).
    path_cache: path_menu::PathCache,
    /// El diálogo de crear, renombrar o eliminar del panel Archivos (`file_menu.rs`).
    pub(super) file_op: Option<file_menu::FileOpState>,
    /// Las carpetas abiertas de cada espacio y el interruptor de ignorados (`file_state.rs`).
    tree_state: file_state::FileState,
    renaming: Option<sidebar::SessionRef>,
    rename_field: Entity<gpui_m3::TextField>,
    /// Se renombra desde el título de la barra superior (no desde la lista).
    rename_in_header: bool,
    /// El campo de renombrar tuvo el foco: al perderlo se guarda (como la referencia).
    rename_had_focus: bool,
    /// Un espacio: su menú contextual y el renombrar en el sitio.
    space_menu: Option<(u64, Point<Pixels>)>,
    /// Una carpeta de la barra: su menú contextual y el renombrar en el sitio (comparte
    /// el campo de `space_rename_field`).
    group_menu: Option<(u64, Point<Pixels>)>,
    renaming_group: Option<u64>,
    /// Qué zona de la barra (una carpeta, los proyectos sueltos o su título) tiene el cursor
    /// encima, el proyecto que se está arrastrando y la zona donde caería (la que se resalta).
    hover_zones: HashSet<u64>,
    /// La tarjeta que sigue al cursor mientras se arrastra un proyecto o una carpeta: su nombre y
    /// dónde está el cursor.
    drag_ghost: Option<(gpui::SharedString, Point<Pixels>)>,
    dragging_project: Option<u64>,
    project_drop: Option<u64>,
    last_project_drop: Option<u64>,
    renaming_space: Option<u64>,
    space_rename_field: Entity<gpui_m3::TextField>,
    space_rename_had_focus: bool,
    /// El diálogo «Nuevo espacio», con las carpetas elegidas, y su nombre.
    new_space: Option<Vec<PathBuf>>,
    /// Con el diálogo abierto para editar un espacio que ya existe: cuál.
    editing_space: Option<u64>,
    /// Los espacios de VS Code y Cursor que el diálogo ofrece importar con un clic.
    vscode_found: Vec<vscode::Imported>,
    space_name_field: Entity<gpui_m3::TextField>,
    /// La búsqueda dentro de la conversación (Ctrl+F): su estado y su campo.
    find: Option<find::Find>,
    /// El diagrama Mermaid abierto en grande (`diagram_view`).
    diagram: Option<diagram_view::DiagramView>,
    find_field: Entity<gpui_m3::TextField>,
    /// El título que tiene la ventana («espacio — Atic Code»).
    window_title: String,
    history_search: Entity<gpui_m3::TextField>,
    /// La conversación del historial con el «Eliminar» armado.
    confirm_delete: Option<String>,
    user_name: Option<String>,
    /// El perfil (nombre y foto), su tarjeta abierta (dónde se pidió), el campo
    /// del nombre y el recorte de la foto elegida.
    profile: profile::Profile,
    profile_card: Option<Point<Pixels>>,
    profile_last: overlay::Last<Point<Pixels>>,
    /// El menú rápido de Apariencia (junto al botón de la barra).
    style_menu: Option<Point<Pixels>>,
    style_menu_last: overlay::Last<Point<Pixels>>,
    profile_field: Entity<gpui_m3::TextField>,
    cropper: Option<Entity<gpui_m3::ImageCropper>>,
    cropper_last: overlay::Last<Entity<gpui_m3::ImageCropper>>,
    /// Mensajes enviados: cada uno hace despegar el botón de enviar.
    sends: u64,
    /// La caja de texto tiene el foco (en Expressive cambia de fondo).
    composer_focused: bool,
    /// El dictado de la pill, para el micrófono de la caja.
    mic: mic::Mic,
    /// Se está escribiendo en un campo de una tarjeta de permiso («Otra…», la
    /// indicación al rechazar): ninguna tarjeta le quita el foco.
    perm_typing: bool,
    /// La solicitud cuyo menú de «Permitir ▾» está abierto (Expressive).
    perm_split: Option<String>,
    /// Se cerró el aviso de «El orquestador decide» en las tarjetas de subagentes (por sesión).
    subagent_hint_closed: bool,
    /// Subagentes pedidos con el tope lleno: su clave y su encargo, en el orden en que se
    /// pidieron. Arrancan solos al liberarse un cupo (`start_queued`).
    queued_children: Vec<(String, String)>,
    /// Los subagentes anotados en disco (`recover.rs`).
    recovery: recover::Recovery,
    /// Las cajas donde se revisa el resumen de un relevo, por conversación (`handoff_ui.rs`).
    handoff_drafts: HashMap<String, Entity<TextArea>>,
    /// Delegaciones en una carpeta fuera del proyecto que esperan la respuesta del usuario
    /// (`delegate::OutsideAsk`), por el id de su tarjeta de permiso.
    outside_asks: HashMap<String, delegate::OutsideAsk>,
    /// Carpetas fuera del proyecto que el usuario dejó usar a una conversación (su clave).
    outside_grants: Vec<(String, PathBuf)>,
    /// Delegaciones con un modelo que gasta, a la espera del usuario (`delegate::ModelAsk`),
    /// por el id de su tarjeta de permiso.
    model_asks: HashMap<String, delegate::ModelAsk>,
    /// Modelos que gastan y el usuario dejó usar en una conversación (la raíz de la cadena y
    /// `model_spend::spend_key`).
    model_grants: Vec<(String, String)>,
    /// Lo que gastan los subagentes y lo que espera cuota (`quota_gate.rs`).
    quota: quota_gate::State,
    /// Lo que ocupan los worktrees de subagentes, para el panel «Subagentes»: se
    /// calcula en segundo plano al abrirlo y se cachea aquí.
    sub_stats: Option<child_worktree::ManagedStats>,
    /// Hay un cálculo de `sub_stats` en curso (no se lanza otro encima).
    sub_stats_loading: bool,
    /// Se está limpiando las carpetas fusionadas desde el panel (su botón se apaga).
    sub_cleaning: bool,
    /// El trabajo de subagentes que espera una decisión («Por revisar»).
    pending: pending_panel::PendingState,
    /// La página «Por revisar»: los cambios abiertos de cada trabajo.
    inbox: inbox_page::InboxState,
    /// Lo que un agente dejó «Por probar».
    to_test: to_test_panel::ToTestState,
    /// Dónde quedó la caja de texto en el último cuadro: en Expressive los
    /// menús se abren sobre ella, como en la referencia.
    composer_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Lo que queda bajo la caja (sus chips y el margen), para que los otros paneles dejen su
    /// caja de mentira a la misma altura. Lo de arriba (avisos, cola) es solo del panel activo.
    composer_foot_h: Rc<Cell<f32>>,
    /// Liquid Glass por piezas: el panel derecho sale de su botón de la
    /// cabecera. Los menús no: flotan sobre el hilo, y un vidrio bajo GPUI
    /// quedaría con el texto del hilo pintado encima.
    side_morph: crate::glass_pieces::MorphState,
    /// Los mensajes marcados y las conversaciones destacadas.
    marks: marks::Marks,
    /// El último Esc (dos seguidos abren el Rewind).
    last_esc: Option<std::time::Instant>,
    /// Dónde quedó cada mensaje marcado en el último cuadro (fila → límites),
    /// para «Siguiente mensaje marcado»; y el que destella.
    flag_bounds: Rc<std::cell::RefCell<HashMap<usize, Bounds<Pixels>>>>,
    flash: Option<usize>,
    flash_gen: u64,
    /// El historial muestra solo las conversaciones con marcador.
    history_marked: bool,
    /// Un error del agente que no es de una conversación.
    error: Option<String>,
    /// Al cerrar con archivos sin guardar, el aviso espera respuesta.
    close_confirm: bool,
    /// El usuario ya aceptó cerrar (descartando o guardando): deja cerrar sin preguntar.
    closing: bool,
    /// La terminal integrada, bajo el chat.
    terminals: Entity<terminal::Terminals>,
    /// La sesión de sondeo (`PROBE`) está abierta o abriéndose.
    probe_live: bool,
    /// La fecha del `claude` con que se abrió el sondeo y cuándo se miró por última vez: si
    /// Claude Code se actualiza (solo o desde Ajustes), el sondeo se rehace y trae los modelos
    /// nuevos.
    probe_claude: Option<std::time::SystemTime>,
    claude_checked: Option<std::time::Instant>,
    /// El cursor está sobre las formas del inicio (se vuelven formas M3).
    hero_hover: bool,
    /// Los espacios cuyo historial se está pidiendo (para no pedirlo dos veces).
    history_loading: HashSet<u64>,
    /// En qué quedó cada sesión guardada según su archivo (las que no están abiertas).
    session_ends: HashMap<String, chat::RowState>,
    /// Cuántas veces se dibujó la ventana desde `frames_since`, y cuántos tramos
    /// seguidos fueron de más (ver `note_frame`).
    frames: u32,
    /// La última capa cerrada con un clic fuera, y cuándo (`was_dismissed`).
    dismissed: Option<(Dismissed, std::time::Instant)>,
    /// La lista virtual del hilo de cada conversación (`thread_list.rs`).
    lists: std::cell::RefCell<HashMap<String, thread_list::ThreadList>>,
    /// El último cambio de conversación del panel activo (`swap.rs`): se anota al dibujar.
    swap: std::cell::RefCell<Option<swap::Swap>>,
    /// La barra, el chat y el panel derecho como vistas cacheadas (`section.rs`); se crean
    /// en el primer `render`.
    sections: Option<section::Sections>,
    /// El idioma con que se dibujaron (ver `render`).
    english: bool,
    frames_since: std::time::Instant,
    /// CPU del hilo principal (ms) al empezar el tramo.
    frames_cpu: f64,
    hot_spells: u32,
    /// Los paneles con una conversación cada uno, en filas y columnas (`split.rs`).
    panes: crate::kit::panes::Panes<String>,
    pane_state: split::PaneState,
    /// El borrador de cada conversación (`drafts.rs`): de quién es lo que está en la caja,
    /// con qué clave se guarda, la vuelta del guardado diferido y el largo del texto y los
    /// adjuntos la última vez que se miró.
    drafts: drafts::Drafts,
    draft_owner: drafts::Owner,
    draft_slot: String,
    draft_gen: u64,
    draft_seen: (usize, usize),
    /// Se está arrastrando una conversación de la barra (cada panel muestra dónde soltarla).
    dragging_chat: bool,
    /// El enganche de esta ventana al hub de la pill (`hub.rs`), por el que los agentes
    /// delegan en otros; se suelta con la ventana.
    delegate_hub: Option<hub::CodeLink>,
    next_key: u64,
    next_doc: u64,
}

impl Focusable for CodeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn open_window(cx: &mut App) -> anyhow::Result<gpui::WindowHandle<CodeView>> {
    let configs = Configs::load();
    style::set(configs.style, configs.mode);
    // La opacidad del vidrio es la de Ajustes › Apariencia (50 % por defecto):
    // la copia de `configs` puede venir atrasada y abriría la ventana sin fondo.
    style::set_glass_opacity(crate::appearance::code_opacity(crate::appearance::current().glass_opacity));
    style::set_chat_width(configs.chat_width);
    style::apply_m3(cx);
    let options = gpui::WindowOptions {
        window_background: background(configs.style),
        titlebar: Some(titlebar()),
        window_min_size: Some(size(px(900.), px(560.))),
        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered(None, size(px(1360.), px(860.)), cx))),
        // Abierta para una captura (`CODE_OPEN`): no le quita el foco a lo que se esté usando.
        focus: crate::win::FOCUS_ON_OPEN && std::env::var_os("CODE_OPEN").is_none(),
        show: true,
        kind: gpui::WindowKind::Normal,
        // Sin el tope de 30 fps de GPUI 0.3 para ventanas inactivas (ver main.rs).
        inactive_frame_interval: None,
        ..Default::default()
    };
    let handle = cx.open_window_sync(options, |window, cx| {
        crate::kit::chrome::setup(window);
        #[cfg(target_os = "macos")]
        crate::win::accept_text_drops(window);
        cx.new(|cx| CodeView::new(window, cx))
    })?;
    // La bandeja del notch alcanza sus conversaciones (`link.rs`).
    link::register(handle, cx);
    // El clic derecho sobre un enlace o una ruta del chat abre su menú (`path_menu.rs`);
    // sin Atic Code abierto, el markdown muestra el suyo genérico de copiar.
    gpui_m3::set_target_menu(|request, window, cx| path_menu::open_chat_target(request, window, cx), cx);
    Ok(handle)
}

/// Al arrancar la pill, levanta el agente de Atic Code en segundo plano para que la ventana lo
/// encuentre listo. Solo para quien ya la usó (hay lista guardada o configuración de Atic Code)
/// y tiene Claude Code: a los demás no se les abre un Node que no van a usar.
pub fn warm_up() {
    let spawned = std::thread::Builder::new().name("atic-agente-previo".into()).spawn(|| {
        // Unos segundos después, para no competir con el arranque de la pill.
        std::thread::sleep(Duration::from_secs(5));
        let used = history_cache::exists() || crate::paths::file("code-claude.json").is_some_and(|path| path.is_file());
        if !used {
            tracing::debug!("atic code: sin uso previo, no se adelanta el agente");
            return;
        }
        if sidecar::claude_path().is_none() {
            tracing::debug!("atic code: sin Claude Code, no se adelanta el agente");
            return;
        }
        sidecar::warm_up();
    });
    if let Err(error) = spawned {
        tracing::debug!(%error, "atic code: no se pudo lanzar el hilo que adelanta el agente");
    }
}

/// Claude Code describe sus modelos en inglés («Sonnet 5.5 · Efficient for routine
/// tasks»): las frases conocidas pasan a español y las demás quedan como vienen.
fn model_description_es(description: &str) -> String {
    // En inglés la traducción es la misma frase: no cambia nada.
    let phrases: [(&str, &str); 6] = [
        ("Efficient for routine tasks", crate::i18n::t("pill.code.mod.descEfficient")),
        ("For complex work and everyday tasks", crate::i18n::t("pill.code.mod.descComplex")),
        ("For your toughest challenges", crate::i18n::t("pill.code.mod.descToughest")),
        ("Most efficient for simpler tasks", crate::i18n::t("pill.code.mod.descSimpler")),
        ("Fastest for quick answers", crate::i18n::t("pill.code.mod.descFastest")),
        ("Best for everyday, complex tasks", crate::i18n::t("pill.code.mod.descEveryday")),
    ];
    phrases.iter().fold(description.to_string(), |text, (en, es)| text.replace(en, es))
}

/// Se eligió el modo en Atic Code: es el mismo «Tema de las ventanas» de Ajustes y Reuniones,
/// así que se guarda en `config.json` (si no, `follow_appearance` lo devolvería).
fn follow_code_mode(mode: style::Mode) {
    if crate::theme::code_mode() == Some(mode) || std::env::var_os("CODE_OPEN").is_some() {
        return;
    }
    let ui_theme = crate::theme::ui_theme_of(mode);
    if let Ok(dirs) = atic_core::AppDirs::new() {
        crate::meetings::settings::save_config(&dirs.config_path(), |cfg| cfg.ui_theme = ui_theme.into());
    }
    crate::theme::set_ui_theme(ui_theme);
}

fn appearance_light(appearance: gpui::WindowAppearance) -> bool {
    matches!(appearance, gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight)
}

/// Lleva a gpui-m3 el «reducir movimiento» del sistema: sus animaciones quedan quietas.
/// Se llama al arrancar la app (`main.rs`), al activar Atic Code y en el sondeo de la
/// pill (`tray.rs`); las demás ventanas leen `MotionSettings::get(cx).reduced` en vez de
/// preguntarle al sistema en cada cuadro.
pub(crate) fn set_reduced_motion(cx: &mut App) {
    apply_reduced_motion(style::system_reduced_motion(), cx);
}

/// Como `set_reduced_motion`, con el valor del sistema ya leído.
pub(crate) fn apply_reduced_motion(reduced: bool, cx: &mut App) {
    let mut motion = gpui_m3::MotionSettings::get(cx);
    if motion.reduced != reduced {
        motion.reduced = reduced;
        cx.set_global(motion);
    }
}

/// La barra de título de Atic Code. Con Liquid Glass por piezas la barra
/// lateral flota separada del borde: los semáforos van dentro de su vidrio,
/// centrados en su cabecera. Se fijan al abrir la ventana (GPUI no los mueve
/// después): si se cambia de estilo, quedan donde estaban hasta reabrirla.
fn titlebar() -> gpui::TitlebarOptions {
    let mut titlebar = crate::kit::chrome::titlebar("Atic Code", 50.);
    if backdrop::pieces() {
        let gap = style::t().gap;
        titlebar.traffic_light_position = titlebar.traffic_light_position.map(|at| gpui::point(at.x + px(gap), at.y + px(gap)));
    }
    titlebar
}

/// Liquid Glass deja ver el escritorio desenfocado detrás de la ventana.
fn background(style: style::Style) -> WindowBackgroundAppearance {
    if style == style::Style::Glass {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

/// El fondo de la ventana según el estilo: en Liquid Glass, el material del
/// sistema si lo hay (`backdrop.rs`) y si no, el desenfoque de GPUI.
fn set_background(style: style::Style, window: &mut Window) {
    set_glass_background(style == style::Style::Glass, style::t().light, window);
    // Expressive en Windows: las esquinas de la ventana las dibuja Atic Code, concéntricas
    // con las de sus paneles (`own_corner`); las de Windows 11 son de 8 px y no calzan.
    let own = own_corner(style).is_some();
    crate::kit::chrome::set_system_corners(window, !own);
    if own {
        window.set_background_appearance(WindowBackgroundAppearance::Transparent);
    }
}

/// El radio de la esquina que dibuja la ventana, si la dibuja ella: el de los paneles más
/// la separación al borde (exterior = interior + separación). Liquid Glass no puede: el
/// material de Windows cubre el rectángulo entero y ni una región de ventana lo recorta
/// (GPUI dibuja con DirectComposition, que tampoco la respeta).
pub(crate) fn own_corner(style: style::Style) -> Option<f32> {
    let t = style::tokens(style, false);
    (cfg!(windows) && style == style::Style::Expressive && t.gap > 0.).then(|| t.r_pane + t.gap)
}

/// Pone o quita el vidrio detrás de una ventana (también la de Ajustes).
pub(crate) fn set_glass_background(glass: bool, light: bool, window: &mut Window) {
    backdrop::forget(window);
    if glass {
        window.set_background_appearance(backdrop::UNDER);
        if backdrop::apply(window, light) {
            return;
        }
        window.set_background_appearance(WindowBackgroundAppearance::Blurred);
    } else {
        backdrop::clear(window);
        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
    }
}

/// El campo de las tarjetas de permiso: 40 de alto sobre el fondo del panel.
fn feedback_field(placeholder: &'static str, cx: &mut Context<CodeView>) -> Entity<gpui_m3::TextField> {
    let field = cx.new(|cx| gpui_m3::TextField::new(cx).height(px(40.)).placeholder(placeholder));
    // Enter con texto rechaza (o sigue planificando) con la indicación; Esc rechaza.
    cx.subscribe(&field, |view, _, event: &gpui_m3::TextFieldEvent, cx| {
        use permissions::{PermAt, PermKey};
        match event {
            gpui_m3::TextFieldEvent::Submitted(text) => {
                view.permission_keypress(PermKey::Enter, PermAt::Field { empty: text.trim().is_empty() }, None, cx);
            }
            gpui_m3::TextFieldEvent::Cancelled => {
                view.permission_keypress(PermKey::Escape, PermAt::Field { empty: true }, None, cx);
            }
            gpui_m3::TextFieldEvent::Changed(_) => {}
        }
        cx.notify();
    })
    .detach();
    field
}

fn new_composer(text: &str, cx: &mut Context<CodeView>) -> Entity<TextArea> {
    let t = style::t();
    let area = cx.new(|cx| {
        let mut area = TextArea::new(crate::i18n::t("pill.code.mod.replyPlaceholder"), t.text, t.muted, t.accent, cx);
        area.set_text(text, cx);
        area
    });
    cx.subscribe(&area, CodeView::composer_changed).detach();
    cx.subscribe(&area, CodeView::composer_edge).detach();
    area
}

/// Si lo último escrito es un «/» al comienzo de una palabra, el texto sin ese «/».
fn slash_opens_menu(text: &str) -> Option<&str> {
    let rest = text.strip_suffix('/')?;
    (rest.is_empty() || rest.ends_with(char::is_whitespace)).then_some(rest)
}

/// Lo leído de cada agente ACP la vez anterior (`code-acp-catalog.json`).
fn load_acp_catalog() -> HashMap<&'static str, Value> {
    let Some(text) = crate::paths::file("code-acp-catalog.json").and_then(|path| std::fs::read_to_string(path).ok()) else {
        return HashMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return HashMap::new();
    };
    map.into_iter().filter_map(|(cli, data)| acp::agent(&cli).map(|agent| (agent.cli, data))).collect()
}

fn save_acp_catalog(catalog: &HashMap<&'static str, Value>) {
    let Some(path) = crate::paths::file("code-acp-catalog.json") else {
        return;
    };
    let map: serde_json::Map<String, Value> = catalog.iter().map(|(cli, data)| (cli.to_string(), data.clone())).collect();
    if let Ok(text) = serde_json::to_string(&Value::Object(map)) {
        let _ = std::fs::write(path, text);
    }
}

/// El `HWND` de la ventana, como entero (para compararlo con el bajo el cursor).
fn own_hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        // macOS: el puntero de la `NSWindow`, como lo da `paste::own_window_under_cursor`.
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(appkit) => {
            // SAFETY: la vista de GPUI vive mientras su ventana.
            let view: &objc2_app_kit::NSView = unsafe { appkit.ns_view.cast().as_ref() };
            view.window().map(|w| objc2::rc::Retained::as_ptr(&w) as isize)
        }
        _ => None,
    }
}

/// Lo que hace una entrada de un menú nativo (`pop_native_menu`).
#[cfg(target_os = "macos")]
pub(super) type NativeAction = Box<dyn FnOnce(&mut CodeView, &mut Window, &mut Context<CodeView>)>;

impl CodeView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Una ventana abierta para capturas (`CODE_OPEN`) va con su propio cliente y sin dejar
        // sesiones: si usara «code», le quitaría la conexión a la Atic Code de verdad.
        let capture = std::env::var_os("CODE_OPEN").is_some();
        let (sidecar, mut events) = Sidecar::new(if capture { "code-capture" } else { "code" }, !capture);
        // Los agentes siguen vivos al cerrar la ventana o reiniciar Atic: si el proceso corre,
        // sus conversaciones vuelven (`attached`).
        sidecar.reattach();
        Self::watch_mic(cx);
        // Los agentes ACP corren en el mismo proceso que Claude (sobreviven a la pill).
        let acp = acp::Hub::with_daemon(&sidecar);
        // Lo leído de cada agente la vez anterior: sus modelos se ven al instante y se
        // ponen al día en segundo plano.
        let acp_raw = load_acp_catalog();
        let acp_drafts = acp_raw
            .iter()
            .map(|(cli, data)| {
                let mut draft = chat::AcpConfig::default();
                draft.read(data);
                draft.read_commands(data.get("commands").unwrap_or(&Value::Null));
                (*cli, draft)
            })
            .collect();
        let model_filter = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.mod.searchModel")).icon("search"));
        cx.subscribe(&model_filter, |_, _, _: &gpui_m3::TextFieldEvent, cx| cx.notify()).detach();
        let sub_filter = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.agentMenu.filterSub")).icon("search"));
        cx.subscribe(&sub_filter, |_, _, _: &gpui_m3::TextFieldEvent, cx| cx.notify()).detach();
        // Qué agentes ACP hay: buscar en el PATH toca el disco, fuera del hilo de la interfaz.
        cx.spawn(async move |this, cx| {
            let (installed, claude) = cx
                .background_spawn(async move {
                    let installed = acp::AGENTS.iter().filter(|agent| crate::agents::on_path(agent.cli)).map(|agent| agent.cli).collect::<Vec<_>>();
                    (installed, sidecar::claude_path())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.apply_installed(installed, claude, cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(message) = events.next().await {
                if this.update(cx, |view, cx| view.incoming(message, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Cuenta los avisos de la vista para el diagnóstico de `note_frame`.
        cx.observe_self(|view, _| view.redraws.notifies += 1).detach();

        // «Sistema» sigue a Windows, también si cambia con la ventana abierta.
        style::set_system_light(appearance_light(window.appearance()));
        set_background(style::current().0, window);
        cx.observe_window_appearance(window, |_, window, cx| {
            style::set_system_light(appearance_light(window.appearance()));
            set_background(style::current().0, window);
            cx.notify();
        })
        .detach();
        // Movimiento reducido si Windows lo pide (se vuelve a mirar al activar la ventana).
        set_reduced_motion(cx);
        cx.observe_window_activation(window, |view, window, cx| {
            view.window_active = window.is_window_active();
            if view.window_active {
                set_reduced_motion(cx);
                // Lo de git pudo cambiar con la ventana atrás (el sondeo se detiene).
                view.refresh_changes(cx);
                // Y las conversaciones pudieron seguir en otro Atic.
                for key in view.panes.shown() {
                    view.refresh_elsewhere(&key, cx);
                }
                // Y los archivos también: el árbol se relee al dibujar.
                view.explorer.refresh();
                // Lo que falte para chatear pudo hacerse fuera de Atic (`setup.rs`).
                if view.setup.is_some_and(|setup| !setup.ready()) {
                    view.load_setup(false, cx);
                }
                // Lo encargado desde el onboarding: corre en la terminal integrada, a la vista.
                for (command, title) in agent_setup::take_queued_terminal() {
                    view.run_in_terminal(command, &title, None, window, cx);
                }
                // Instalar desde el onboarding: la pestaña Agentes, con su flujo completo.
                if agent_setup::take_goto_agents() {
                    view.settings_open = true;
                    view.settings_tab = settings_search::AGENTS_TAB;
                }
                // La pestaña Agentes a la vista se pone al día sola (lo instalado o iniciado
                // fuera, sin «Volver a comprobar»).
                if view.agents_tab_visible() {
                    view.load_agent_versions(cx);
                    view.schedule_agents_poll(window, cx);
                }
            } else {
                // Sin foco se cierran los menús y las tarjetas que cuelgan de la ventana.
                view.menu = None;
                view.pop = None;
                view.profile_card = None;
                view.style_menu = None;
                view.session_menu = None;
                view.space_menu = None;
                view.group_menu = None;
                view.file_menu = None;
                cx.notify();
            }
        })
        .detach();
        // Cerrar con archivos sin guardar pregunta antes: la ventana pide permiso al
        // `on_window_should_close` y el aviso vive en el render.
        let close_view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            close_view.update(cx, |view, cx| view.confirm_close(window, cx)).unwrap_or(true)
        });
        let configs = Configs::load();
        style::set_accent(configs.active_accent(Workspaces::load().active_id()));
        style::apply_m3(cx);
        let composer = new_composer("", cx);
        let t = style::t();
        let focus = cx.focus_handle();
        composer.read(cx).focus_handle(cx).focus(window, cx);
        let menu_filter = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.mod.filterActions")).icon("search"));
        cx.subscribe_in(&menu_filter, window, |view: &mut Self, _, event: &gpui_m3::TextFieldEvent, window, cx| {
            match event {
                // Escribir vuelve a elegir la primera fila de lo que queda.
                gpui_m3::TextFieldEvent::Changed(_) => view.menu_pick = 0,
                gpui_m3::TextFieldEvent::Submitted(_) => view.activate_menu_pick(window, cx),
                gpui_m3::TextFieldEvent::Cancelled => {}
            }
            cx.notify();
        })
        .detach();
        // El buscador del menú de proyecto: filtra por nombre, ruta y rama. Esc
        // cierra el menú, como en los demás; el filtro se limpia al reabrirlo.
        let project_filter = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.project.filter")).icon("search"));
        cx.subscribe_in(&project_filter, window, |view: &mut Self, _, event: &gpui_m3::TextFieldEvent, _window, cx| {
            match event {
                gpui_m3::TextFieldEvent::Changed(_) => view.menu_pick = 0,
                gpui_m3::TextFieldEvent::Submitted(_) => view.activate_project_pick(cx),
                gpui_m3::TextFieldEvent::Cancelled => {}
            }
            cx.notify();
        })
        .detach();
        // El buscador del diálogo «Migrar a otro modelo»: filtra destinos.
        let migrate_query = migrate_ui::migrate_search_field(cx);
        let rename_field = cx.new(|cx| gpui_m3::TextField::new(cx).inline().select_all_on_focus(true).restore_on_cancel(true));
        cx.subscribe(&rename_field, |view: &mut Self, _, event: &gpui_m3::TextFieldEvent, cx| match event {
            gpui_m3::TextFieldEvent::Submitted(_) => view.commit_rename(cx),
            gpui_m3::TextFieldEvent::Cancelled => view.cancel_rename(cx),
            gpui_m3::TextFieldEvent::Changed(_) => {}
        })
        .detach();
        let space_rename_field = cx.new(|cx| gpui_m3::TextField::new(cx).inline().select_all_on_focus(true).restore_on_cancel(true));
        cx.subscribe(&space_rename_field, |view: &mut Self, _, event: &gpui_m3::TextFieldEvent, cx| match event {
            gpui_m3::TextFieldEvent::Submitted(_) => view.commit_space_rename(cx),
            gpui_m3::TextFieldEvent::Cancelled => view.cancel_space_rename(cx),
            gpui_m3::TextFieldEvent::Changed(_) => {}
        })
        .detach();
        let terminals = cx.new(|cx| {
            terminal::Terminals::new(configs.terminal_height, configs.terminal_dock, configs.terminal_font, cx)
        });
        cx.subscribe_in(&terminals, window, |view: &mut Self, _, event: &terminal::TerminalEvent, window, cx| match event {
            terminal::TerminalEvent::Height(height) => view.configs.set_terminal_height(*height),
            terminal::TerminalEvent::FontSize(size) => view.configs.set_terminal_font(*size),
            // Cambia de lugar en la ventana: se vuelve a dibujar todo.
            terminal::TerminalEvent::Dock(dock) => {
                view.configs.set_terminal_dock(*dock);
                cx.notify();
            }
            // A la derecha, si el panel muestra otra pestaña (se cerró una consola que no
            // estaba a la vista), el foco se queda donde está.
            terminal::TerminalEvent::Hidden => {
                if !view.terms_in_panel(cx) || matches!(view.side, None | Some(Side::Term)) {
                    view.focus_composer(window, cx);
                }
            }
            // Cmd+clic (Ctrl+clic fuera de macOS) sobre `ruta:línea` en la terminal.
            terminal::TerminalEvent::OpenRef(text) => view.open_ref(text, cx),
            terminal::TerminalEvent::Error(error) => view.show_toast(error.clone(), cx),
        })
        .detach();
        let space_name_field = cx.new(|cx| gpui_m3::TextField::new(cx).placeholder(crate::i18n::t("pill.code.mod.spaceName")));
        cx.subscribe(&space_name_field, |view: &mut Self, _, event: &gpui_m3::TextFieldEvent, cx| match event {
            gpui_m3::TextFieldEvent::Submitted(_) => view.create_space(cx),
            gpui_m3::TextFieldEvent::Cancelled => {
                view.new_space = None;
                cx.notify();
            }
            gpui_m3::TextFieldEvent::Changed(_) => {}
        })
        .detach();
        let file_search = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.mod.searchFiles")).icon("search"));
        cx.subscribe(&file_search, |view: &mut Self, field, event: &gpui_m3::TextFieldEvent, cx| {
            match event {
                // Esc limpia la búsqueda, como en la referencia.
                gpui_m3::TextFieldEvent::Cancelled => field.update(cx, |field, cx| field.set_text("", cx)),
                gpui_m3::TextFieldEvent::Changed(text) if !text.trim().is_empty() => view.ensure_index(cx),
                _ => {}
            }
            cx.notify();
        })
        .detach();
        let find_field = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.find.placeholder")).icon("search"));
        cx.subscribe_in(&find_field, window, |view: &mut Self, _, event: &gpui_m3::TextFieldEvent, window, cx| match event {
            gpui_m3::TextFieldEvent::Changed(text) => view.find_changed(text.to_string(), window, cx),
            gpui_m3::TextFieldEvent::Submitted(_) => view.find_step(true, window, cx),
            gpui_m3::TextFieldEvent::Cancelled => view.close_find(window, cx),
        })
        .detach();
        let history_search = cx.new(|cx| gpui_m3::TextField::new(cx).placeholder(crate::i18n::t("pill.code.mod.searchChats")).icon("search"));
        cx.subscribe(&history_search, |_, _, _: &gpui_m3::TextFieldEvent, cx| cx.notify()).detach();

        // Transparente: el fondo lo pone la píldora de afuera (`settings_m3`), con el color del
        // tema de ahora. El suyo (`surface_container_high`) era el mismo del diálogo y no se veía.
        let settings_search = cx.new(|cx| gpui_m3::TextField::new(cx).placeholder(crate::i18n::t("pill.code.mod.searchSettings")).icon("search").bg(gpui::transparent_black()));
        cx.subscribe(&settings_search, |view, field, event: &gpui_m3::TextFieldEvent, cx| {
            // Esc borra la búsqueda y vuelve a la pestaña.
            if matches!(event, gpui_m3::TextFieldEvent::Cancelled) {
                field.update(cx, |field, cx| field.set_text("", cx));
            }
            // La consulta cambió: el contenido se rearma desde arriba.
            view.settings_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
            cx.notify();
        })
        .detach();

        let model_pref_filter = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(crate::i18n::t("pill.code.settingsM3.modelPrefs.search")).icon("search"));
        cx.subscribe(&model_pref_filter, |_, field, event: &gpui_m3::TextFieldEvent, cx| {
            // Esc borra el filtro, como el buscador global.
            if matches!(event, gpui_m3::TextFieldEvent::Cancelled) {
                field.update(cx, |field, cx| field.set_text("", cx));
            }
            cx.notify();
        })
        .detach();

        let workspaces = Workspaces::load();
        // La última lista conocida, para no esperar al agente; `load_history` la pone al día.
        let (mut history, session_ends) = history_cache::load();
        history.retain(|id, _| *id == LOOSE || workspaces.get(*id).is_some());
        let mut view = Self {
            focus,
            workspaces,
            configs: Configs::load(),
            sidecar,
            acp,
            acp_installed: Vec::new(),
            next_agent: None,
            next_account: None,
            acp_drafts,
            acp_probing: std::collections::HashSet::new(),
            acp_raw,
            model_filter,
            sub_filter,
            agent_versions: HashMap::new(),
            agent_latest: HashMap::new(),
            latest_loading: false,
            account_infos: HashMap::new(),
            accounts_loading: false,
            accounts_dirty: false,
            account_menu: None,
            account_dialog: None,
            account_confirm: None,
            agent_path_offers: HashMap::new(),
            versions_loading: false,
            chats: Vec::new(),
            active: None,
            history,
            explorer: Explorer::for_code(),
            repos: Vec::new(),
            git: Default::default(),
            collapsed_repos: HashSet::new(),
            refreshing: false,
            file_search,
            file_index: None,
            indexing: false,
            side: None,
            panel_by_item: false,
            shelf: panel::Shelf::default(),
            doc: None,
            tabs: Default::default(),
            active_file: None,
            file_cursor: None,
            composer,
            mention: None,
            mention_last: Default::default(),
            expanded: HashSet::new(),
            queue_open: HashSet::new(),
            group_folds: Default::default(),
            scrolls: Default::default(),
            doc_scrolls: Default::default(),
            copied: None,
            widths: Cell::default(),
            perm_focus: Default::default(),
            perm_autofocus: Default::default(),
            perm_autofocused: Default::default(),
            models: config::MODELS.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect(),
            settings_open: false,
            more_models: false,
            model_browse: None,
            phone_pane: Default::default(),
            claude_path: None,
            setup: None,
            setup_checking: false,
            setup_poll_until: None,
            setup_reports: HashMap::new(),
            provider_notes: HashMap::new(),
            seen_agents: None,
            announced_agents: HashSet::new(),
            toast_console: None,
            setup_run: None,
            setup_failed: None,
            setup_selected: None,
            setup_fresh_install: None,
            setup_login: None,
            window_active: true,
            stream_redraw_pending: false,
            redraw_due: None,
            redraws: RedrawLog::default(),
            holdings: Default::default(),
            close_confirm: false,
            closing: false,
            menu: None,
            failover_open: None,
            elsewhere: HashMap::new(),
            menu_last: Default::default(),
            session_menu_last: Default::default(),
            space_menu_last: Default::default(),
            group_menu_last: Default::default(),
            pop_last: Default::default(),
            new_space_last: Default::default(),
            toast_last: Default::default(),
            attachments: Vec::new(),
            stash: stash::Stash::load(),
            multi_pick: HashSet::new(),
            prompt_nav: None,
            commands: Vec::new(),
            composer_style: (t.style, t.light, style::accent()),
            pending_look: None,
            skip_blend: false,
            accent_picker: false,
            menu_tab: 0,
            menu_sub: None,
            menu_filter,
            project_filter,
            focus_menu_filter: false,
            leave_settled: None,
            menu_pick: 0,
            migrate_open: None,
            migrate_dismissed: HashMap::new(),
            migrate_banner_last: std::cell::RefCell::new(None),
            migrate_handoff: None,
            migrate_query,
            mcp: None,
            agents: Vec::new(),
            output_styles: Vec::new(),
            model_info: HashMap::new(),
            toast: None,
            toast_gen: 0,
            sends: 0,
            perm_feedback: feedback_field(crate::i18n::t("pill.code.mod.permFeedback"), cx),
            plan_feedback: feedback_field(crate::i18n::t("pill.code.mod.planFeedback"), cx),
            asks: HashMap::new(),
            settings_tab: 0,
            settings_scroll: gpui::ScrollHandle::new(),
            settings_focus_search: false,
            model_roles_open: HashSet::new(),
            shortcuts_ui: Default::default(),
            settings_search,
            model_pref_filter,
            claude_info: None,
            updating_claude: false,
            update_log: String::new(),
            update_result: None,
            account: None,
            palette: palette::new_palette(cx),
            palette_open: false,
            palette_acts: Vec::new(),
            pending_palette: None,
            pop: None,
            usage: None,
            rate_alert: None,
            agent_clock: 0,
            agents_done_open: false,
            commands_done_open: false,
            sidebar_open: true,
            page: Page::Chat,
            new_pick: false,
            loose_all: false,
            settled_open: HashSet::new(),
            snoozed_open: HashSet::new(),
            shelf_views: HashMap::new(),
            side_floats: Default::default(),
            side_drop: None,
            undo: None,
            session_menu: None,
            file_menu: None,
            file_menu_last: Default::default(),
            chat_target: None,
            chat_target_last: Default::default(),
            path_cache: Default::default(),
            file_op: None,
            tree_state: file_state::FileState::load(),
            renaming: None,
            rename_field,
            rename_in_header: false,
            rename_had_focus: false,
            space_menu: None,
            group_menu: None,
            renaming_group: None,
            hover_zones: HashSet::new(),
            drag_ghost: None,
            dragging_project: None,
            project_drop: None,
            last_project_drop: None,
            renaming_space: None,
            space_rename_field,
            space_rename_had_focus: false,
            new_space: None,
            editing_space: None,
            vscode_found: Vec::new(),
            space_name_field,
            find: None,
            diagram: None,
            find_field,
            window_title: String::new(),
            history_search,
            confirm_delete: None,
            user_name: None,
            profile: profile::Profile::load(),
            profile_card: None,
            profile_last: Default::default(),
            style_menu: None,
            style_menu_last: Default::default(),
            profile_field: profile::name_field(cx),
            cropper: None,
            cropper_last: Default::default(),
            ask_other: HashMap::new(),
            ask_other_focused: HashSet::new(),
            ask_files: HashMap::new(),
            composer_focused: false,
            mic: Default::default(),
            perm_typing: false,
            perm_split: None,
            subagent_hint_closed: false,
            queued_children: Vec::new(),
            recovery: Default::default(),
            handoff_drafts: HashMap::new(),
            outside_asks: HashMap::new(),
            outside_grants: Vec::new(),
            model_asks: HashMap::new(),
            model_grants: Vec::new(),
            quota: Default::default(),
            sub_stats: None,
            sub_stats_loading: false,
            sub_cleaning: false,
            pending: pending_panel::PendingState::default(),
            inbox: Default::default(),
            to_test: Default::default(),
            composer_bounds: Rc::new(Cell::new(None)),
            composer_foot_h: Rc::new(Cell::new(0.)),
            side_morph: Default::default(),
            marks: marks::Marks::load(),
            last_esc: None,
            flag_bounds: Rc::default(),
            flash: None,
            flash_gen: 0,
            history_marked: false,
            error: None,
            next_key: 0,
            next_doc: 0,
            terminals,
            probe_live: false,
            probe_claude: None,
            claude_checked: None,
            hero_hover: false,
            history_loading: HashSet::new(),
            session_ends,
            frames: 0,
            lists: Default::default(),
            swap: Default::default(),
            sections: None,
            english: crate::i18n::english(),
            dismissed: None,
            frames_since: std::time::Instant::now(),
            frames_cpu: main_thread_cpu_ms(),
            hot_spells: 0,
            panes: crate::kit::panes::Panes::default(),
            pane_state: split::PaneState::default(),
            drafts: drafts::Drafts::load(),
            // Nadie: el primer cuadro pone en la caja el borrador de lo que se ve.
            draft_owner: drafts::Owner::Chat(String::new()),
            draft_slot: String::new(),
            draft_gen: 0,
            draft_seen: (0, 0),
            dragging_chat: false,
            delegate_hub: None,
        };
        if let Some(id) = view.active_workspace() {
            view.expand_first_open(id);
            view.warn_missing_folders(id, cx);
        }
        view.restore_tree_state();
        view.load_history(cx);
        view.load_slow_facts(cx);
        view.load_setup(false, cx);
        view.watch_changes(cx);
        view.watch_files(cx);
        view.watch_idle(cx);
        view.watch_recovery(cx);
        view.start_hub(cx);
        view.load_to_test(cx);
        view.watch_pending(cx);
        if std::env::var_os("CODE_DEMO").is_some() {
            view.open_demo();
        }
        if let Ok(open) = std::env::var("CODE_OPEN") {
            view.open_for_capture(&open, window, cx);
        }
        view
    }

    /// `CODE_OPEN`: deja a la vista lo que se quiere revisar con una captura. Varias
    /// acciones separadas por coma: `settings[:pestaña]`, `history`, `inbox[:open]`, `usage`, `agents`, `subagents`,
    /// `agent:<cli>` (el agente ACP de la conversación nueva),
    /// `terminal`, `files`, `changes`, `menu:actions|model|mode|project`, `open:<ruta>`
    /// (el editor) y `split` (una segunda conversación de ejemplo al lado; con `CODE_DEMO`).
    fn open_for_capture(&mut self, open: &str, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.viewport_size();
        let anchor = gpui::point(size.width / 2. - px(200.), size.height - px(130.));
        for action in open.split(',').map(str::trim) {
            let (what, arg) = action.split_once(':').unwrap_or((action, ""));
            match what {
                "settings" => {
                    self.settings_open = true;
                    self.settings_focus_search = true;
                    self.settings_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
                    self.settings_tab = arg.parse().unwrap_or(0);
                }
                "history" => self.page = Page::History,
                "usage" => self.toggle_pop(usage::Pop::Usage, cx),
                "agents" => self.pop = Some(usage::Pop::Agents),
                "subagents" => self.toggle_pop(usage::Pop::Subagents, cx),
                "inbox" if arg == "open" || arg == "end" => self.open_inbox_for_capture(arg == "end", cx),
                "inbox" => self.open_inbox(cx),
                "terminal" => self.toggle_terminal(window, cx),
                "files" => self.set_side(Some(Side::Files), cx),
                "changes" => self.set_side(Some(Side::Changes), cx),
                "menu" => {
                    let menu = match arg {
                        "model" => Menu::Model,
                        "mode" => Menu::Mode,
                        "project" => Menu::Project,
                        _ => Menu::Actions,
                    };
                    self.menu = Some((menu, anchor));
                }
                "open" => self.open_file(PathBuf::from(arg), cx),
                // `agent:opencode`: la conversación nueva con ese agente ACP.
                "agent" => {
                    if let Some(agent) = acp::agent(arg) {
                        self.choose_agent(Some(agent.cli), cx);
                    }
                }
                "split" => {
                    let (Some(workspace), Some(cwd)) = (self.workspaces.active().map(|w| w.id), self.workspaces.active().and_then(|w| w.main().cloned())) else {
                        continue;
                    };
                    let key = self.new_key();
                    let mut chat = demo::chat(key.clone(), workspace, cwd);
                    chat.title = "Otra conversación".into();
                    self.chats.push(chat);
                    let drag = split::ChatDrag { key: Some(key), session: None, workspace, title: "Otra conversación".into() };
                    self.drop_chat(&drag, self.panes.focused, split::Zone::Right, window, cx);
                }
                _ => {}
            }
        }
    }

    // --- Sidecar -----------------------------------------------------------------

    /// Una petición al sidecar; `done` recibe la respuesta en el hilo de la vista.
    fn request(
        &self,
        method: &str,
        params: Value,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Reply, &mut Context<Self>) + 'static,
    ) {
        // Las conversaciones de un agente ACP van a su proceso; lo que solo existe en
        // Claude (contexto, uso, MCP, Rewind…) no se pide.
        let acp = params
            .get("key")
            .and_then(Value::as_str)
            .and_then(|key| self.chats.iter().find(|c| c.key == key))
            .is_some_and(|chat| chat.acp.is_some());
        // El historial de una conversación de OpenCode, Cursor o Grok lo trae su agente
        // (`session/load`); las de Claude y Codex las lee el sidecar.
        let history = (method == "sessionMessages")
            .then(|| params.get("agent").and_then(Value::as_str).and_then(acp::agent))
            .flatten()
            .filter(|agent| agent.cli != "codex");
        // Codex también lo lee el sidecar (no su `session/load`): con su casa aparte.
        let codex_history = (method == "sessionMessages")
            .then(|| params.get("agent").and_then(Value::as_str))
            .flatten()
            .filter(|agent| *agent == "codex");
        let reply = match (acp, history, codex_history) {
            (_, Some(agent), _) => {
                let text = |field: &str| params.get(field).and_then(Value::as_str).unwrap_or_default().to_string();
                let env = params
                    .get("key")
                    .and_then(Value::as_str)
                    .map(|key| self.account_env_for_key(key))
                    .unwrap_or_default();
                self.acp.history_with_env(agent.cli, PathBuf::from(text("dir")), text("sessionId"), env)
            }
            (_, _, Some(_)) => {
                let mut params = params;
                // El historial de Codex vive en su casa (`CODEX_HOME` de su cuenta).
                if let Some(home) = params.get("key").and_then(Value::as_str).and_then(|key| self.codex_home_for_key(key)) {
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert("codexHome".to_string(), Value::String(home.to_string_lossy().into_owned()));
                    }
                }
                self.sidecar.call(method, params)
            }
            (true, None, None) if acp::handles(method) => self.acp.call(method, params),
            (true, None, None) => return,
            (false, None, None) => {
                let mut params = params;
                // El historial de Claude vive en la carpeta de su cuenta.
                if matches!(method, "sessionMessages" | "sessionInfo" | "sessionSettings") {
                    if let Some(dir) = params.get("key").and_then(Value::as_str).and_then(|key| self.config_dir_for_key(key)) {
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert("configDir".to_string(), Value::String(dir.to_string_lossy().into_owned()));
                        }
                    }
                }
                self.sidecar.call(method, params)
            }
        };
        let cause = format!("reply:{method}");
        cx.spawn(async move |this, cx| {
            let reply = reply.await.unwrap_or_else(|_| Err(crate::i18n::t("pill.code.mod.noAnswer").into()));
            let _ = this.update(cx, |view, cx| {
                done(view, reply, cx);
                view.redraws.note(cause);
                view.redraw_now(cx);
            });
        })
        .detach();
    }

    /// Una petición de la que solo importa si falló.
    fn fire(&self, method: &str, params: Value, cx: &mut Context<Self>) {
        self.request(method, params, cx, |view, reply, _| {
            if let Err(error) = reply {
                view.error = Some(error);
            }
        });
    }

    fn incoming(&mut self, message: Incoming, cx: &mut Context<Self>) {
        match message {
            Incoming::Exit => {
                self.probe_live = false;
                // Los agentes ACP que corrían en el proceso se fueron con él; los de un tubo
                // propio (sin daemon) siguen.
                self.acp.disconnected();
                let local: Vec<String> = self.chats.iter().filter(|c| c.acp.is_some() && self.acp.local_alive(&c.key)).map(|c| c.key.clone()).collect();
                // Los procesos que se fueron con el daemon: su pid anotado deja de valer
                // (al retomarlos, `adopt_agents` lo anota de nuevo). Los de tubo propio siguen.
                let gone: Vec<String> = self.chats.iter().filter(|c| c.live && !local.contains(&c.key)).map(|c| c.key.clone()).collect();
                for key in &gone {
                    hub::forget_agent_pid(key);
                }
                // Los subagentes que trabajaban no van a terminar: quien los espera recibe
                // `failed` (después de marcar las conversaciones como cerradas).
                let lost: Vec<String> = self.delegations_pending().into_iter().filter(|key| !local.contains(key) && self.chats.iter().any(|c| &c.key == key && c.live)).collect();
                for chat in &mut self.chats {
                    if chat.live && !local.contains(&chat.key) {
                        chat.live = false;
                        chat.busy = false;
                        chat.drop_agent_permissions();
                        // Sin proceso la cola no puede salir: se avisa y se suelta,
                        // para que no queden chips pegados que nunca se envían.
                        let message = if chat.queued.is_empty() {
                            crate::i18n::t("pill.code.mod.agentStopped").to_string()
                        } else {
                            let pending = chat.queued.len();
                            chat.queued.clear();
                            tf("pill.code.mod.agentStoppedQueued", &[("pending", &pending)])
                        };
                        chat.notice(message, true);
                    }
                }
                for key in lost {
                    self.delegate_finished(&key, delegate::Ended::Failed, None, cx);
                }
            }
            Incoming::Event { event, key, data } => {
                // Lo que escribe un agente ACP del daemon va a su sesión, que lo traduce.
                if self.acp.route(&event, key.as_deref(), &data) {
                    return;
                }
                if event == "attached" && key.is_none() {
                    self.adopt_sessions(&data, cx);
                    self.redraw_now(cx);
                    return;
                }
                match event.as_str() {
                    "meta" => {
                        self.read_models(&data);
                        self.read_commands(&data);
                        self.read_meta(&data);
                    }
                    "rate_limit" => self.read_rate_limit(&data),
                    "claudeUpdate" => {
                        if let Some(text) = data.get("text").and_then(Value::as_str) {
                            self.update_log.push_str(text);
                        }
                    }
                    "fatal" => {
                        self.error = data.get("message").and_then(Value::as_str).map(|m| m.lines().next().unwrap_or(m).to_string());
                    }
                    _ => {}
                }
                let Some(key) = key else {
                    let redraw = redraw_for(&event, Seen::Shown);
                    self.redraws.note_event(event, Seen::Shown);
                    self.redraw(redraw, cx);
                    return;
                };
                // Codex no pudo dirigir el mensaje al turno en curso: a la cola (sale
                // solo al terminar) o ya, si el turno terminó. Sin perderse.
                if event == "steer_failed" {
                    self.on_steer_failed(&key, &data, cx);
                    self.redraw_now(cx);
                    return;
                }
                // Un subagente que recibe su sesión queda anotado bajo la de su padre: así la
                // barra sigue sin mostrarlo suelto después de reiniciar la pill.
                if event == "session" {
                    if let Some(session) = data.get("sessionId").and_then(Value::as_str) {
                        let parent = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).filter(|d| !d.external).map(|d| d.parent.clone());
                        if let Some(parent_session) = parent.and_then(|p| self.chats.iter().find(|c| c.key == p)).and_then(|c| c.session_id.clone()) {
                            self.marks.set_subagent(session, &parent_session);
                        }
                    }
                }
                let account = self.chats.iter().find(|c| c.key == key).and_then(|c| c.account.clone());
                let session_now = (event == "session").then(|| data.get("sessionId").and_then(Value::as_str).map(str::to_string)).flatten();
                let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
                    return;
                };
                // Un subagente que manda eventos no está pegado (`delegate::watch_stall`).
                if chat.delegation.is_some() {
                    delegate::touch(&key);
                }
                chat.track(&event, &data);
                // Un turno que el usuario detuvo no se avisa (el resultado limpia la marca).
                // `stopped`: el turno de un mensaje en cola que cortó el Detener de antes.
                let interrupted = chat.interrupted || data.get("stopped").and_then(Value::as_bool) == Some(true);
                // Las marcas hechas antes del primer mensaje pasan a la sesión.
                if event == "session" && chat.session_id.is_none() {
                    if let Some(session) = data.get("sessionId").and_then(Value::as_str) {
                        self.marks.move_flags(&chat.key, session);
                    }
                }
                // Se la llevó el otro Atic: lo que esperaba en la cola se queda aquí.
                let handed = (event == "closed").then(|| elsewhere::handed_over(&data)).flatten();
                let kept = handed.map(|_| std::mem::take(&mut chat.queued));
                chat.apply(&event, &data);
                if let (Some(cut), Some(kept)) = (handed, kept) {
                    chat.queued = kept;
                    if cut {
                        chat.notice(crate::i18n::t("pill.code.elsewhere.takenOver"), false);
                    }
                    self.elsewhere.entry(key.clone()).or_default();
                }
                // La sesión ya tiene id: queda anotada con su cuenta para retomarla igual.
                if let Some(session) = session_now {
                    self.configs.set_session_account(&session, account.as_deref());
                    self.holdings.forget(&session);
                    if !self.note_transfer_session(&key) {
                        self.sync_tag(&key);
                    }
                }
                let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
                    return;
                };
                let workspace = chat.workspace;
                let edited = std::mem::take(&mut chat.edited);
                if let Some(doc) = self.doc.as_mut().filter(|doc| edited.iter().any(|path| same_path(path, &doc.path))) {
                    doc.reload();
                }
                // El chequeo de modelo es de Claude: un agente ACP manda su propio nombre.
                if event == "assistant" && chat.acp.is_none() && data.get("parent").is_none_or(Value::is_null) {
                    let model = data.get("model").and_then(Value::as_str).unwrap_or_default();
                    if let Some(want) = chat.check_model(&self.models, model) {
                        self.fire("setModel", json!({ "key": key, "model": want }), cx);
                    }
                }
                // Claude editó archivos abiertos en el editor: se recargan o se avisa.
                self.files_edited(&edited, cx);
                if !edited.is_empty() {
                    self.each_shelved(cx, |view, cx| {
                        if let Some(doc) = view.doc.as_mut().filter(|doc| edited.iter().any(|path| same_path(path, &doc.path))) {
                            doc.reload();
                        }
                        view.files_edited(&edited, cx);
                    });
                }
                if event == "external" {
                    self.resync(&key, cx);
                }
                // El mensaje que esperaba en la cola de Claude Code no abrió turno: lo de la
                // cola de aquí sale ahora, como tras un resultado.
                if event == "turn" && data.get("queued").and_then(Value::as_bool) == Some(false) {
                    self.flush_queue(&key, false, cx);
                }
                if event == "permission" {
                    self.prepare_permission(&key, cx);
                    self.delegate_permission(&key, cx);
                }
                // Un subagente cuyo proceso se cerró a mitad de turno no va a terminar.
                if event == "closed" {
                    // El proceso se fue: su pid anotado deja de valer hasta que se reanude.
                    hub::forget_agent_pid(&key);
                    self.delegate_lost(&key, cx);
                }
                if event == "result" {
                    // Ver al padre o a la raíz cuenta como ver el turno del hijo.
                    let seen = self.chats.iter().find(|c| c.key == key).is_some_and(|chat| link::turn_seen(chat, self.active.as_deref()));
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                        // La compactación por inactividad no es nada que el usuario se haya perdido.
                        if !chat.idle_compacted {
                            chat.unread = !seen;
                        }
                        // Terminar un turno cuenta como uso: el cierre por tiempo
                        // corre desde aquí, no desde que se le escribió.
                        chat.used_at = std::time::Instant::now();
                    }
                    let rename = self.chats.iter_mut().find(|c| c.key == key).and_then(|chat| chat.take_rename().map(|r| (chat.workspace, r)));
                    if let Some((rename_ws, (session_id, title))) = rename {
                        if let Some(dir) = self.workspace_dir(rename_ws) {
                            let config_dir = self.config_dir_for_key(&key);
                            self.request("renameSession", json!({ "sessionId": session_id, "title": title, "dir": dir, "configDir": config_dir }), cx, move |view, _, cx| {
                                view.load_history_for(rename_ws, cx);
                            });
                        }
                    }
                    self.load_history_for(workspace, cx);
                    self.refresh_context(&key, cx);
                    // Al terminar cada respuesta, el panel de cambios se pone al día
                    // y el índice de archivos se rehace la próxima vez que se busque.
                    self.refresh_changes_now(cx);
                    self.file_index = None;
                }
                // Terminó, falló o pide un permiso con la ventana atrás: aviso del sistema.
                if !self.chats.iter().any(|c| c.key == key && c.idle_compacted) {
                    self.system_alert(&key, &event, &data, interrupted);
                }
                if event == "result" {
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                        chat.auto_turn = false;
                    }
                    self.quota_turn_result(&key, &data);
                    // Un subagente terminó su turno: su respuesta va a quien lo delegó (antes
                    // de que la cola mande otro mensaje).
                    self.delegate_finished(&key, delegate::Ended::of(interrupted, &data), data.pointer("/errors/0").and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_string), cx);
                    // Ya entregó: si la pill se reinicia, no se vuelve a entregar.
                    self.sync_tag(&key);
                    // Si era el resumen de un relevo, pasa a la caja de revisión.
                    self.handoff_ready(&key, cx);
                    // Si quedaba algo en cola, sale ahora (el aviso no habló de esta),
                    // salvo que el usuario haya detenido el turno.
                    self.flush_queue(&key, interrupted, cx);
                }
                // Lo que el agente dijo de su sesión queda como evidencia: si la
                // tarjeta dice que hay que entrar, los selectores lo muestran
                // sin sesión hasta que responda; si el turno respondió, se
                // olvida lo anotado. Nunca en `render`: esto corre por evento.
                let observed = self.chats.iter().find(|c| c.key == key).and_then(|chat| match chat.items.last() {
                    Some(chat::Item::ProviderFailure(card)) if card.failure == provider_error::ProviderFailure::NeedsLogin => {
                        Some((card.agent, card.failure))
                    }
                    _ => None,
                });
                match observed {
                    Some((agent, failure)) => self.record_provider_note(agent, failure),
                    None if event == "result" => {
                        let agent = self.chats.iter().find(|c| c.key == key).and_then(|chat| chat.acp);
                        self.clear_provider_note(agent);
                    }
                    None => {}
                }
                // Progreso de herramientas, hooks…: la vista no los dibuja.
                if event == "other" {
                    return;
                }
                // Todo lo anterior ya quedó aplicado; el dibujo se agrupa según se vea.
                let seen = self.seen_chat(&key);
                let mut redraw = redraw_for(&event, seen);
                // Un archivo abierto que acaba de cambiar se ve aunque su conversación no.
                let shows_edit = edited.iter().any(|path| self.tabs.index_of(path).is_some() || self.doc.as_ref().is_some_and(|doc| same_path(path, &doc.path)));
                if shows_edit && matches!(redraw, Redraw::Later | Redraw::Skip) {
                    redraw = Redraw::Soon;
                }
                self.redraws.note_event(event, seen);
                self.redraw(redraw, cx);
                return;
            }
        }
        self.redraw_now(cx);
    }

    fn seen_chat(&self, key: &str) -> Seen {
        seen_of(key, &self.panes.shown(), self.active.as_deref(), |k| self.chats.iter().find(|c| c.key == k).and_then(|c| c.delegation.as_ref()).map(|d| d.parent.as_str()))
    }

    fn redraw(&mut self, when: Redraw, cx: &mut Context<Self>) {
        match when {
            Redraw::Now => self.redraw_now(cx),
            Redraw::Soon => self.redraw_at_most(if self.window_active { EVENT_FPS } else { STREAM_FPS_BACKGROUND }, cx),
            Redraw::Later => self.redraw_at_most(HIDDEN_EVENT_FPS, cx),
            Redraw::Stream => self.redraw_on_tick(cx),
            Redraw::Skip => {}
        }
    }

    fn redraw_now(&mut self, cx: &mut Context<Self>) {
        // Este dibujo ya trae lo que esperaba el temporizador.
        self.redraw_due = None;
        cx.notify();
    }

    /// Un redibujo en el próximo tick de `fps`, junto con todo lo que llegue antes.
    fn redraw_at_most(&mut self, fps: f32, cx: &mut Context<Self>) {
        let delay = gpui_m3::motion::tick_delay(fps);
        let due = std::time::Instant::now() + delay;
        if !needs_timer(self.redraw_due, due) {
            return;
        }
        self.redraw_due = Some(due);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| {
                // Otro, más pronto, o un dibujo inmediato lo dejó sin efecto.
                if view.redraw_due == Some(due) {
                    view.redraw_now(cx);
                }
            });
        })
        .detach();
    }

    /// El streaming se dibuja a lo más `STREAM_FPS` veces por segundo, en los mismos
    /// instantes que los spinners de gpui-m3 (`motion::tick_delay`). Los lotes del
    /// sidecar llegan cada 30 ms sin fase común con el spinner (a 30 cuadros por
    /// segundo): intercalados, la ventana se redibujaba unas 46 veces por segundo
    /// mientras el agente trabajaba. Las respuestas, los permisos y el resultado se
    /// dibujan en el acto; los demás eventos, agrupados (`redraw_for`).
    fn redraw_on_tick(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.stream_redraw_pending, true) {
            return;
        }
        let fps = if self.window_active { STREAM_FPS } else { STREAM_FPS_BACKGROUND };
        let delay = gpui_m3::motion::tick_delay(fps);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| {
                view.stream_redraw_pending = false;
                view.redraws.note("tick".into());
                // El texto nuevo solo está en el hilo: se rehace el chat y no la barra ni el
                // panel derecho (`section.rs`).
                match &view.sections {
                    Some(sections) => sections.chat.update(cx, |_, cx| cx.notify()),
                    None => cx.notify(),
                }
                // El último trozo todavía entra con su fundido (`Chat::fades`): un tick más,
                // en la misma grilla del streaming. Se corta solo a los `FADE_SECS`.
                if view.active_chat().is_some_and(|chat| chat.fading()) {
                    view.redraw_on_tick(cx);
                }
            });
        })
        .detach();
    }

    fn read_commands(&mut self, meta: &Value) {
        let Some(list) = meta.get("commands").and_then(Value::as_array) else {
            return;
        };
        self.commands = list
            .iter()
            .filter_map(|c| {
                let name = c.get("name").and_then(Value::as_str)?;
                let description = c.get("description").and_then(Value::as_str).unwrap_or_default();
                Some((name.to_string(), description.to_string()))
            })
            .collect();
    }

    /// Subagentes y estilos de salida, para el menú de acciones.
    fn read_meta(&mut self, meta: &Value) {
        let text = |value: &Value, name: &str| value.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        if let Some(list) = meta.get("agents").and_then(Value::as_array) {
            self.agents = list.iter().map(|a| (text(a, "name"), text(a, "description"))).filter(|(name, _)| !name.is_empty()).collect();
        }
        if let Some(account) = meta.get("account") {
            // Los correos van tapados a medias: la configuración se muestra en pantalla
            // (capturas, llamadas) y basta con reconocer la cuenta.
            let field = |name: &str| account.get(name).and_then(Value::as_str).filter(|v| !v.is_empty()).map(config::mask_emails);
            self.account = Some((field("email"), field("subscriptionType"), field("organization")));
        }
        if let Some(list) = meta.get("available_output_styles").and_then(Value::as_array) {
            self.output_styles = list.iter().filter_map(Value::as_str).map(str::to_string).collect();
        }
    }

    fn read_models(&mut self, meta: &Value) {
        let Some(list) = meta.get("models").and_then(Value::as_array) else {
            return;
        };
        let mut models = vec![(String::new(), "Predeterminado".to_string())];
        for model in list {
            let Some(id) = model.get("value").and_then(Value::as_str) else {
                continue;
            };
            let description = model.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()).map(model_description_es);
            let description = description.as_deref();
            // El predeterminado de Claude Code es el vacío de Atic Code, con su nombre y descripción.
            if id.is_empty() || id == "default" {
                if let Some(description) = description {
                    self.model_info.insert(String::new(), description.to_string());
                }
                continue;
            }
            let name = model.get("displayName").and_then(Value::as_str).unwrap_or(id);
            if let Some(description) = description {
                self.model_info.insert(id.to_string(), description.to_string());
            }
            models.push((id.to_string(), name.to_string()));
        }
        if models.len() > 1 {
            self.models = models;
        }
    }

    // --- Espacios e historial --------------------------------------------------------

    fn active_workspace(&self) -> Option<u64> {
        self.workspaces.active_id()
    }

    /// El nombre de git y la ruta de `claude`, en otro hilo: lanzar `git config` y
    /// recorrer el PATH al abrir la ventana la dejaban pegada.
    fn load_slow_facts(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (user_name, claude_path) =
                cx.background_spawn(async { (sidebar::git_user_name(), sidecar::claude_path()) }).await;
            let _ = this.update(cx, |view, cx| {
                view.user_name = user_name;
                view.claude_path = claude_path;
                cx.notify();
            });
        })
        .detach();
    }

    /// Pone al día el historial de todos los espacios y de los chats sueltos (la página
    /// Historial los muestra juntos).
    fn load_history(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.workspaces.list().iter().map(|w| w.id).collect();
        for id in ids {
            self.load_history_for(id, cx);
        }
        self.load_history_for(LOOSE, cx);
    }

    /// El agente ACP de una conversación de la lista (`None`: Claude).
    fn session_agent(&self, session_id: &str) -> Option<&'static str> {
        self.chats
            .iter()
            .find(|c| c.listed_session() == Some(session_id))
            .and_then(|c| c.acp)
            .or_else(|| self.history.values().flatten().find(|i| i.session_id == session_id).and_then(|i| i.agent))
    }

    /// Donde corren las conversaciones de un espacio: su primera carpeta o,
    /// para los chats sueltos, la carpeta propia.
    fn workspace_dir(&self, workspace: u64) -> Option<PathBuf> {
        if workspace == LOOSE {
            return loose_dir();
        }
        self.workspaces.get(workspace).and_then(|w| w.main().cloned())
    }

    /// El espacio de una carpeta donde corre una conversación: el que la tiene de principal, el
    /// que la incluye, o los chats sueltos.
    fn workspace_for_cwd(&self, cwd: &Path) -> u64 {
        let list = self.workspaces.list();
        list.iter()
            .find(|w| w.main().is_some_and(|main| crate::kit::workspaces::same(main, cwd)))
            .or_else(|| list.iter().find(|w| w.contains(cwd)))
            .map_or(LOOSE, |w| w.id)
    }

    /// Dónde retomar la sesión `session_id` que trae `cwd` (del saludo del proceso del
    /// agente o al abrirla del historial): `None` si el de `cwd` vale. Si `cwd` es la carpeta
    /// de los chats sueltos pero la sesión pertenece a un proyecto conocido (ya abierta en
    /// otro lugar o en el historial), devuelve el espacio y la carpeta del proyecto. Sin
    /// esto, una sesión retomada una vez con la carpeta suelta quedaba «sin proyecto» y con
    /// el historial vacío en cada arranque: su archivo no está en esa carpeta y el proceso
    /// guarda ese `cwd`.
    fn fixed_session_place(
        workspaces: &Workspaces,
        history: &HashMap<u64, Vec<SessionInfo>>,
        chats: &[Chat],
        cwd: &Path,
        session_id: Option<&str>,
    ) -> Option<(u64, PathBuf)> {
        let known = session_id.filter(|id| !id.is_empty())?;
        let loose = loose_dir()?;
        if !crate::kit::workspaces::same(&loose, cwd) {
            return None;
        }
        // La abierta manda: su lugar es el vigente (y el saludo la reemplaza en su sitio).
        if let Some(chat) = chats.iter().find(|c| c.listed_session() == Some(known)).filter(|c| c.workspace != LOOSE) {
            return Some((chat.workspace, chat.cwd.clone()));
        }
        // Si no, el primer proyecto que la lista en su historial.
        let mut spaces: Vec<u64> = history
            .iter()
            .filter(|(id, _)| **id != LOOSE)
            .filter(|(_, list)| list.iter().any(|info| info.session_id.as_str() == known))
            .map(|(id, _)| *id)
            .collect();
        spaces.sort_unstable();
        spaces.into_iter().find_map(|id| workspaces.get(id).and_then(|w| w.main().cloned()).map(|dir| (id, dir)))
    }

    /// Rearma las conversaciones que el proceso del agente siguió atendiendo mientras la
    /// ventana estuvo cerrada (o Atic se reinició): su historial, si trabaja, si terminó sin
    /// que se viera, sus permisos pendientes y lo que va del mensaje en curso. Las que ya
    /// están (una reconexión) solo se cierran si el proceso ya no las tiene.
    fn adopt_sessions(&mut self, hello: &Value, cx: &mut Context<Self>) {
        // Las delegaciones se devuelven al final, con todos los chats ya rearmados: un hijo
        // que terminó sin la pill despierta a un padre que puede venir después en la lista.
        let mut delegations: Vec<(String, Value, Option<Value>)> = Vec::new();
        self.recovery_attached(hello);
        let alive: Vec<&str> = hello.get("alive").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        if hello.get("fresh").and_then(Value::as_bool) == Some(false) {
            // Los procesos que ya no están: su pid deja de valer (si el proceso vuelve,
            // `adopt_agents` lo anota de nuevo; el del daemon nunca se anota).
            let gone: Vec<String> = self
                .chats
                .iter()
                .filter(|c| c.live && c.acp.is_none() && !alive.contains(&c.key.as_str()))
                .map(|c| c.key.clone())
                .collect();
            for chat in self.chats.iter_mut().filter(|c| c.live && c.acp.is_none() && !alive.contains(&c.key.as_str())) {
                chat.live = false;
                chat.busy = false;
                chat.starting = false;
            }
            for key in &gone {
                hub::forget_agent_pid(key);
            }
        }
        for session in hello.get("sessions").and_then(Value::as_array).into_iter().flatten() {
            let Some(key) = session.get("key").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let session_id = session.get("sessionId").and_then(Value::as_str).map(str::to_string);
            if self.chats.iter().any(|c| c.key == key) {
                continue;
            }
            let Some(cwd) = session.get("cwd").and_then(Value::as_str).map(PathBuf::from) else {
                continue;
            };
            // Ya hay un chat de esta sesión con otra clave (se reabrió antes de que llegara el
            // saludo). Antes se saltaba la retomada: su proceso seguía vivo sin chat y el
            // siguiente mensaje abría otro con `resume`, y los dos escribían la misma sesión.
            let adopted_busy = session.get("busy").and_then(Value::as_bool).unwrap_or(false);
            let twin = session_id
                .as_deref()
                .and_then(|id| self.chats.iter().find(|c| c.session_id.as_deref() == Some(id)))
                .map(|c| (c.key.clone(), c.live && alive.contains(&c.key.as_str()), c.in_use()));
            let mut replaced = None;
            if let Some((twin_key, twin_alive, twin_in_use)) = twin {
                match twin_plan(twin_alive, twin_in_use, adopted_busy) {
                    Twin::CloseAdopted => {
                        tracing::info!(key, twin = twin_key, "atic code: sesión con dos procesos; se cierra el que estaba libre");
                        self.fire("close", json!({ "key": key }), cx);
                        continue;
                    }
                    Twin::Replace => {
                        if twin_alive {
                            self.retire(&twin_key, cx);
                        }
                        replaced = Some(twin_key);
                    }
                    Twin::Both => tracing::warn!(key, twin = twin_key, "atic code: sesión con dos procesos trabajando; quedan los dos"),
                }
            }
            // Sin pid para las sesiones de Claude: su subproceso lo lleva el SDK dentro del
            // daemon y el pid del saludo es el del daemon, compartido por todas. Anotarlo
            // atribuiría pedidos de una conversación nueva bajo el mismo daemon a esta
            // retomada; estas se reconocen solo por su token persistido.
            // El saludo puede traer la carpeta de los chats sueltos para una sesión de
            // proyecto (se retomó una vez con ese `cwd` y el proceso lo guardó así): se
            // retoma con la del proyecto, o el chat quedaba «sin proyecto» y vacío.
            let (workspace, dir) = Self::fixed_session_place(&self.workspaces, &self.history, &self.chats, &cwd, session_id.as_deref())
                .unwrap_or_else(|| (self.workspace_for_cwd(&cwd), cwd.clone()));
            let fixed = dir != cwd;
            let mut chat = Chat::new(key.clone(), workspace, dir);
            chat.session_id = session_id;
            // La cuenta con que se abrió (tag del proceso o lo anotado al recibir la sesión).
            if let Some(account) = session.get("tag").and_then(|t| t.get("account")).and_then(Value::as_str).map(str::to_string).or_else(|| chat.session_id.as_deref().and_then(|s| self.saved_account(accounts::AccountProvider::Claude, s))) {
                chat.account = Some(account);
            }
            if let Some(title) = session.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                chat.title = title.to_string();
            }
            let messages = session.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            chat.load_history(&self.models, messages, None);
            chat.live = true;
            chat.busy = session.get("busy").and_then(Value::as_bool).unwrap_or(false);
            chat.unread = session.get("unseen").and_then(Value::as_bool).unwrap_or(false);
            tracing::info!(key, busy = chat.busy, "atic code: conversación retomada del proceso del agente");
            // `load_history` le puso el primer mensaje de título (el de la foto no distingue el
            // nombre puesto a mano del resumen): el nombre del usuario se pide aparte.
            if let Some(session_id) = chat.session_id.clone() {
                let cwd = chat.cwd.clone();
                self.adopt_custom_title(&key, &session_id, &cwd, cx);
            }
            // Con la carpeta corregida y sin mensajes, el archivo de la sesión se buscó en la
            // carpeta suelta y no se leyó: se vuelve a pedir con la buena. El archivo de la
            // sesión no se toca.
            if fixed && messages.is_empty() {
                if let Some(session_id) = chat.session_id.clone() {
                    let dir = chat.cwd.clone();
                    let retry_key = key.clone();
                    self.request("sessionMessages", json!({ "sessionId": session_id.clone(), "dir": dir, "key": retry_key.clone() }), cx, move |view, reply, cx| {
                        let list = reply.ok().filter(|messages| messages.as_array().is_some_and(|list| !list.is_empty()));
                        let Some(messages) = list.as_ref().and_then(|messages| messages.as_array()) else {
                            return;
                        };
                        let Some(chat) = view.chats.iter_mut().find(|c| c.key == retry_key) else {
                            return;
                        };
                        chat.load_history(&view.models, messages, None);
                        let cwd = chat.cwd.clone();
                        view.adopt_custom_title(&retry_key, &session_id, &cwd, cx);
                        view.note_saved_subagents(&retry_key);
                        cx.notify();
                    });
                }
            }
            match replaced.as_deref().and_then(|old| self.chats.iter().position(|c| c.key == old)) {
                Some(at) => self.chats[at] = chat,
                None => self.chats.push(chat),
            }
            if let Some(old) = replaced {
                tracing::info!(key, old, "atic code: el chat de la sesión toma el proceso retomado");
                self.hand_over(&old, &key);
            }
            // `meta`, `init`, `remote`, los permisos y el mensaje en curso, como si llegaran ahora.
            for replay in session.get("events").and_then(Value::as_array).into_iter().flatten() {
                let Some(event) = replay.get("event").and_then(Value::as_str) else {
                    continue;
                };
                let data = replay.get("data").cloned().unwrap_or(Value::Null);
                self.incoming(Incoming::Event { event: event.to_string(), key: Some(key.clone()), data }, cx);
            }
            self.note_saved_subagents(&key);
            // El modelo con que sigue la sesión (el de su última respuesta o, si no hay, el de
            // su arranque): sin esto el chat retomado mostraba el del espacio y, al enviar, se
            // lo aplicaba, así que todos los chats quedaban con el mismo modelo.
            let config = self.configs.get(self.chats.iter().find(|c| c.key == key).map_or(LOOSE, |c| c.workspace));
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                if let Some(model) = chat::last_model(messages).or_else(|| chat.model.clone()) {
                    chat.want_model.get_or_insert_with(|| model.clone());
                    chat.sent_model = Some(model.clone());
                    // El esfuerzo no viene en el historial: se da por aplicado el que se muestra,
                    // para no cambiárselo al retomar.
                    let effort = chat.chosen_effort(&config);
                    chat.applied = Some(chat::Applied { model, effort });
                }
            }
            if let Some(tag) = session.get("tag").filter(|t| !t.is_null()) {
                delegate::adopt_token(&key, tag);
                delegations.push((key.clone(), tag.clone(), None));
            }
        }
        self.adopt_agents(hello, &mut delegations);
        for (key, tag, last) in delegations {
            self.restore_delegation(&key, &tag, last.as_ref(), cx);
            let records = transfer::records_from_tag(&tag);
            if !records.is_empty() {
                self.rehydrate_chain(&key, records, cx);
            }
        }
        // Con el saludo ya retomado se sabe qué conversaciones existen: los tokens
        // cargados de `hub-sessions.json` que no sean de ninguna se podan (y el archivo
        // se reescribe sin ellos). Los chats que ya estaban y no volvieron en el saludo
        // siguen en la lista, así que su token queda.
        let known: Vec<String> = self.chats.iter().map(|c| c.key.clone()).collect();
        hub::prune_session_tokens(&known);
        // Y lo que no vino de este proceso del agente: los hijos anotados en disco.
        self.recover(cx);
    }

    /// Los agentes ACP que el proceso del agente siguió corriendo: una sesión que les habla
    /// (`acp::Hub::adopt`) y su chat, rearmado con lo que el proceso guardó de ellos.
    fn adopt_agents(&mut self, hello: &Value, delegations: &mut Vec<(String, Value, Option<Value>)>) {
        for agent in hello.get("procs").and_then(Value::as_array).into_iter().flatten() {
            let Some(key) = agent.get("key").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let tag = agent.get("tag").cloned().unwrap_or(Value::Null);
            if let Some(pid) = agent.get("pid").and_then(Value::as_u64) {
                hub::register_agent_pid(&key, pid as u32);
            }
            let cli = agent.pointer("/meta/cli").or_else(|| tag.get("acp")).and_then(Value::as_str).and_then(acp::agent).map(|a| a.cli);
            let Some(cli) = cli else {
                continue;
            };
            let cwd = agent.pointer("/meta/cwd").or_else(|| tag.get("cwd")).and_then(Value::as_str).map(PathBuf::from);
            let exists = self.chats.iter().any(|c| c.key == key);
            if !exists && cwd.is_none() {
                continue;
            }
            let busy = agent.get("busy").and_then(Value::as_bool).unwrap_or(false);
            // Las líneas solo vienen en la foto (al reanudar, lo perdido llega reenviado).
            let lines = agent.get("lines").and_then(Value::as_array);
            let Some(adopted) = self.acp.adopt(&key, cli, busy, lines.map(Vec::as_slice).unwrap_or_default()) else {
                continue;
            };
            if !exists {
                let cwd = cwd.unwrap_or_default();
                // Como en `adopt_sessions`: una sesión de proyecto retomada una vez con la
                // carpeta suelta vuelve con ese `cwd`; se corrige con el del proyecto.
                let session = adopted.session_id.clone().or_else(|| tag.get("acpSession").and_then(Value::as_str).map(str::to_string));
                let (workspace, dir) = Self::fixed_session_place(&self.workspaces, &self.history, &self.chats, &cwd, session.as_deref())
                    .unwrap_or_else(|| (self.workspace_for_cwd(&cwd), cwd.clone()));
                let mut chat = Chat::new(key.clone(), workspace, dir);
                chat.acp = Some(cli);
                if chat.account.is_none() {
                    if let Some(account) = tag.get("account").and_then(Value::as_str).map(str::to_string) {
                        chat.account = Some(account);
                    }
                }
                if let Some(title) = tag.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    chat.title = title.to_string();
                }
                self.chats.push(chat);
            }
            let complete = agent.get("dropped").and_then(Value::as_u64) == Some(0);
            let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
                continue;
            };
            // Un chat nuevo se arma con lo guardado; uno que ya estaba solo si lo guardado
            // está entero (si no, perdería lo de antes).
            if lines.is_some() && (!exists || complete) {
                chat.reset_items();
                for (event, data) in &adopted.events {
                    chat.apply(event, data);
                }
            }
            chat.acp = Some(cli);
            chat.acp_session = adopted.session_id.or_else(|| tag.get("acpSession").and_then(Value::as_str).map(str::to_string)).or(chat.acp_session.take());
            if !chat.items.is_empty() {
                chat.sync_sent_acp();
            }
            chat.live = true;
            chat.starting = false;
            chat.busy = busy;
            tracing::info!(key, cli, busy, "atic code: agente ACP retomado del proceso del agente");
            if !tag.is_null() {
                delegate::adopt_token(&key, &tag);
                delegations.push((key, tag, adopted.last_result));
            }
        }
    }

    /// Le devuelve a una conversación retomada su delegación (guardada con `sync_tag`). Si
    /// terminó su turno sin la pill y debía despertar a su padre, el resultado sale ahora; si
    /// el padre ya no está, no pasa nada.
    fn restore_delegation(&mut self, key: &str, tag: &Value, last: Option<&Value>, cx: &mut Context<Self>) {
        let Some(delegation) = tag.get("delegation").and_then(delegate::Delegation::from_tag) else {
            return;
        };
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        if chat.delegation.is_some() {
            return;
        }
        let pending = delegation.wake && !chat.busy;
        let working = delegation.wake && chat.busy;
        chat.delegation = Some(delegation);
        // La cuenta también viajó en el tag.
        if chat.account.is_none() {
            if let Some(account) = tag.get("account").and_then(Value::as_str).map(str::to_string) {
                chat.account = Some(account);
            }
        }
        // Antes de entregar nada: que la hija sepa con qué clave volvió su madre.
        self.relink_delegations(cx);
        self.note_delegation(key);
        // Sigue en su turno: se vuelve a vigilar que no se quede pegado.
        if working {
            self.watch_stall(key, cx);
        }
        // Los eventos de permiso pendientes llegaron antes de tener `chat.delegation`: se
        // reevalúan ahora que la hija ya sabe quién la delegó.
        if !pending && self.chats.iter().any(|c| c.key == key && !c.permissions.is_empty()) {
            self.prepare_permission(key, cx);
            self.delegate_permission(key, cx);
        }
        if pending {
            let ended = last.map_or(delegate::Ended::Done, |result| delegate::Ended::of(false, result));
            let error = last.and_then(|result| result.pointer("/errors/0")).and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_string);
            self.delegate_finished(key, ended, error, cx);
            self.sync_tag(key);
        }
    }

    /// Le devuelve a la conversación `key` el nombre que le puso el usuario (`renameSession`),
    /// leído de su sesión. Sin nombre, queda el título que tiene (su primer mensaje).
    fn adopt_custom_title(&mut self, key: &str, session_id: &str, cwd: &Path, cx: &mut Context<Self>) {        let key = key.to_string();
        self.request("sessionInfo", json!({ "sessionId": session_id, "dir": cwd, "key": key.clone() }), cx, move |view, reply, _| {
            if let (Ok(info), Some(chat)) = (reply, view.chats.iter_mut().find(|c| c.key == key)) {
                chat.apply_custom_title(&info);
            }
        });
    }

    /// El chat `new` reemplazó en la lista al `old` de la misma sesión: se queda con su lugar
    /// a la vista, su borrador y sus hijas.
    fn hand_over(&mut self, old: &str, new: &str) {
        // La misma conversación sigue con la clave nueva: el token y el pid de la vieja
        // dejan de valer (y el suyo, si el `tag` lo trae, se adopta para la nueva).
        hub::forget_session_token(old);
        hub::forget_agent_pid(old);
        self.drop_list(old);
        if self.active.as_deref() == Some(old) {
            self.active = Some(new.to_string());
        }
        if let Some(pane) = self.panes.pane_of(old.to_string()) {
            self.panes.put(pane, Some(new.to_string()));
        }
        self.shelf.rename(old, new);
        self.drafts.rename(old, new, false);
        if let Some(state) = self.elsewhere.remove(old) {
            self.elsewhere.insert(new.to_string(), state);
        }
        if self.draft_owner == drafts::Owner::Chat(old.to_string()) {
            self.draft_owner = drafts::Owner::Chat(new.to_string());
            if self.draft_slot == old {
                self.draft_slot = new.to_string();
            }
        }
        for child in hand_over_children(&mut self.chats, old, new) {
            self.sync_tag(&child);
        }
    }

    /// Une las hijas retomadas con su madre. La clave de la madre es de la pill anterior: si
    /// su proceso de Claude ya se había cerrado por inactividad, el proceso del agente no la
    /// devuelve y, al reabrirla, tendría otra clave; sus hijas quedaban sueltas en la barra y
    /// nadie las esperaba. Se la reabre (sin proceso, como estaba en la barra) y se las une
    /// por su sesión.
    fn relink_delegations(&mut self, cx: &mut Context<Self>) {
        for (workspace, session_id) in delegate::missing_parents(&self.chats) {
            let title = self.history.values().flatten().find(|info| info.session_id == session_id).map_or_else(|| crate::i18n::t("pill.code.chat.newTitle").to_string(), |info| info.title.clone());
            self.attach_session(workspace, SessionInfo { session_id, title, modified: None, branch: None, agent: None }, None, cx);
        }
        for key in delegate::relink_children(&mut self.chats) {
            tracing::info!(key, "atic code: subagente unido de nuevo a su conversación");
            self.sync_tag(&key);
        }
        self.note_subagents();
    }

    /// Anota en las marcas los subagentes con sesión bajo la de su madre, para que la barra
    /// no los muestre sueltos (también tras reiniciar la pill).
    fn note_subagents(&mut self) {
        for (child, parent) in delegate::subagent_sessions(&self.chats) {
            self.marks.set_subagent(&child, &parent);
        }
    }

    /// Las conversaciones ACP de la lista que fueron subagentes de la conversación `key`
    /// (según las tarjetas de su historial) y se guardaron sin su madre: quedan anotadas bajo
    /// ella, como las demás.
    fn note_saved_subagents(&mut self, key: &str) {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let Some(parent) = chat.listed_session().map(str::to_string) else {
            return;
        };
        let has_cards = chat.items.iter().any(|item| matches!(item, chat::Item::Task(note) if note.agent.as_deref().is_some_and(|a| a != "claude")));
        if !has_cards {
            return;
        }
        let mut children = delegate::delegated_sessions(chat, &acp_sessions::entries());
        children.retain(|child| self.marks.subagent_parent(child).is_none());
        for child in children {
            tracing::info!(child, "atic code: subagente ACP guardado sin su madre, anotado bajo ella");
            self.marks.set_subagent(&child, &parent);
        }
    }

    /// Guarda en el proceso del agente lo que hace falta para rearmar la conversación si la
    /// pill se reinicia: de un agente ACP, cuál es, su sesión y su título; de un subagente, su
    /// delegación; y de todas, su token del hub (su `atic-mcp` sigue pidiendo con ese). Solo si
    /// la conversación vive en ese proceso, que guarda esto en memoria y se lo da solo a la pill.
    pub(super) fn sync_tag(&self, key: &str) {
        // El registro en disco, esté o no abierta: así otro Atic también sabe de ella.
        self.note_delegation(key);
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let there = match chat.acp {
            Some(_) => self.acp.remote(key),
            None => chat.live,
        };
        if !there {
            return;
        }
        let tag = json!({
            "acp": chat.acp,
            "acpSession": chat.acp_session,
            "title": chat.title,
            "cwd": chat.cwd,
            "account": chat.account,
            "delegation": chat.delegation.as_ref().map(delegate::Delegation::to_tag),
            "hubToken": hub::session_token(key),
            "transfers": transfer::tag_value(&chat.transfer_records()),
        });
        // Un proceso viejo no sabe `setTag`: contesta un error que no importa.
        let _ = self.sidecar.call("setTag", json!({ "key": key, "tag": tag }));
    }

    /// La cuenta con que se guardó `session`: la anotada al abrirla o, si no se anotó (la de
    /// siempre, o una de antes de fijarla), la de la carpeta donde está su archivo.
    fn saved_account(&self, provider: accounts::AccountProvider, session: &str) -> Option<String> {
        self.configs
            .account_for_session(session)
            .map(str::to_string)
            .or_else(|| self.holdings.find(provider, session, accounts::session_homes(provider, &self.configs.accounts)))
    }

    /// La cuenta que rige `chat`, la haya fijado ya o no (`accounts::effective`).
    fn effective_account(&self, chat: &Chat) -> String {
        let provider = accounts::AccountProvider::from_cli(chat.acp);
        let project = self.configs.get(chat.workspace).accounts.get(provider.id()).cloned();
        // Una rama del Rewind vive en la carpeta de la sesión de la que sale.
        let session = chat.listed_session().or(chat.fork.as_ref().map(|(session, _)| session.as_str()));
        accounts::effective(provider, chat.account.as_deref(), || session.and_then(|s| self.saved_account(provider, s)), project.as_deref(), &self.configs.accounts)
    }

    /// Fija en el chat `key` la cuenta que lo rige: el historial se lee en la misma carpeta que
    /// usa su proceso, y cambiar después la predeterminada no lo mueve. Devuelve la que tenía,
    /// por si la sesión no llega a abrir.
    fn pin_account(&mut self, key: &str) -> Option<String> {
        let chat = self.chats.iter().find(|c| c.key == key)?;
        let before = chat.account.clone();
        // Los demás agentes no tienen varias cuentas.
        if !matches!(chat.acp, None | Some("codex")) {
            return before;
        }
        let account = self.effective_account(chat);
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.account = Some(account);
        }
        before
    }

    /// El env de la cuenta que rige el chat `key` (para `params["env"]` y procesos).
    pub(super) fn account_env_for_key(&self, key: &str) -> Vec<(String, String)> {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return Vec::new();
        };
        let provider = accounts::AccountProvider::from_cli(chat.acp);
        let scoped = self.configs.get(chat.workspace);
        let project = scoped.accounts.get(provider.id()).map(String::as_str).map(str::to_string);
        accounts::env_for_chat(provider, chat.account.as_deref(), project.as_deref(), &self.configs.accounts)
    }

    /// La carpeta de una cuenta extra de `provider` (`None` es la de siempre).
    fn account_dir_for(&self, provider: accounts::AccountProvider, id: &str) -> Option<PathBuf> {
        if id.is_empty() || id == "default" {
            return None;
        }
        if let Some(dir) = self.configs.accounts.iter().find(|a| a.provider == provider && a.id == id).and_then(|a| a.dir.clone()) {
            return Some(dir);
        }
        accounts::account_dir(provider, id)
    }

    /// La carpeta de configuración de Claude del chat `key`, si usa una cuenta extra.
    pub(super) fn config_dir_for_key(&self, key: &str) -> Option<PathBuf> {
        let chat = self.chats.iter().find(|c| c.key == key)?;
        if chat.acp.is_some() {
            return None;
        }
        self.account_dir_for(accounts::AccountProvider::Claude, &self.effective_account(chat))
    }

    /// La carpeta de Codex del chat `key`, si usa una cuenta extra (`None` es la de siempre).
    pub(super) fn codex_home_for_key(&self, key: &str) -> Option<PathBuf> {
        let chat = self.chats.iter().find(|c| c.key == key)?;
        if !matches!(chat.acp, Some("codex")) {
            return None;
        }
        self.account_dir_for(accounts::AccountProvider::Codex, &self.effective_account(chat))
    }

    /// La conversación visible es un chat suelto.
    fn in_loose_chat(&self) -> bool {
        self.active_chat().is_some_and(|c| c.workspace == LOOSE)
    }

    fn load_history_for(&mut self, workspace: u64, cx: &mut Context<Self>) {
        let Some(dir) = self.workspace_dir(workspace) else {
            // Un espacio sin carpetas no tiene conversaciones que listar.
            self.history.insert(workspace, Vec::new());
            return;
        };
        // Sin chats sueltos todavía, la carpeta no existe: no hay nada que listar.
        if workspace == LOOSE && !dir.is_dir() {
            self.history.insert(LOOSE, Vec::new());
            return;
        }
        // El historial junta las sesiones de todas las cuentas (fase B2): el sidecar
        // las lee en la carpeta de cada una.
        let config_dirs: Vec<String> = accounts::claude_config_dirs(&self.configs.accounts).iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let codex_homes: Vec<String> = accounts::codex_home_dirs(&self.configs.accounts).iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let params = json!({ "dir": dir, "limit": 40, "configDirs": config_dirs, "codexHomes": codex_homes });
        self.history_loading.insert(workspace);
        let list_dir = dir.clone();
        self.request("listSessions", params, cx, move |view, reply, _| match {
            view.history_loading.remove(&workspace);
            reply
        } {
            Ok(list) => {
                let mut sessions: Vec<SessionInfo> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| {
                        let text = |name: &str| s.get(name).and_then(Value::as_str).filter(|t| !t.trim().is_empty());
                        if let (Some(id), Some(end)) = (text("sessionId"), text("endState").and_then(chat::RowState::from_end)) {
                            view.session_ends.insert(id.to_string(), end);
                        }
                        Some(SessionInfo {
                            session_id: text("sessionId")?.to_string(),
                            title: text("customTitle")
                                // El último pedido puede ser el texto oculto de Atic.
                                .or_else(|| text("summary").filter(|t| handoff::listable_title(t)))
                                .or_else(|| text("firstPrompt").filter(|t| handoff::listable_title(t)))
                                .unwrap_or(crate::i18n::t("pill.code.chat.fallbackTitle"))
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .to_string(),
                            modified: sidebar::modified_of(s),
                            branch: text("gitBranch").map(str::to_string),
                            agent: text("agent").and_then(acp::agent).map(|a| a.cli),
                        })
                    })
                    .collect();
                // Las de OpenCode, Cursor y Grok (y los nombres puestos a las de Codex) las anota Atic.
                acp_sessions::merge(&mut sessions, &list_dir, history_cache::PER_SPACE);
                view.history.insert(workspace, sessions);
                view.save_history_cache();
            }
            // Sin lista nueva queda la guardada; sin ninguna, la barra dice «Sin
            // conversaciones» en vez de quedar cargando.
            Err(error) => {
                view.history.entry(workspace).or_default();
                view.error = Some(error);
                view.save_history_cache();
            }
        });
    }

    /// Guarda las listas para la próxima apertura, una vez que llegaron todas las pedidas
    /// (al abrir se piden las de todos los espacios: así se escribe una vez y no una por cada uno).
    fn save_history_cache(&self) {
        if self.history_loading.is_empty() {
            history_cache::save(&self.history, &self.session_ends);
        }
    }

    /// Una capa se cerró con un clic fuera de ella. Ese mismo mouse down puede caer en el
    /// botón que la abre, y su clic llega enseguida: sin esto, la volvía a abrir (parpadeaba).
    pub(super) fn note_dismiss(&mut self, what: Dismissed) {
        self.dismissed = Some((what, std::time::Instant::now()));
    }

    /// El botón de `what` llega justo después de que un clic fuera la cerrara: no se reabre.
    pub(super) fn was_dismissed(&mut self, what: Dismissed) -> bool {
        matches!(self.dismissed.take(), Some((closed, at)) if closed == what && at.elapsed() < std::time::Duration::from_millis(400))
    }

    /// Cuenta los cuadros. Si la ventana se dibuja más de 30 veces por segundo, o el hilo
    /// principal pasa más del 60 % ocupado, durante 4 s seguidos, deja en el registro el
    /// ritmo, cuánta CPU cuesta cada cuadro, cuántas partes tienen los hilos a la vista y
    /// quién pide los cuadros (las animaciones de gpui-m3, por archivo y línea).
    pub(super) fn note_frame(&mut self) {
        self.frames += 1;
        let elapsed = self.frames_since.elapsed().as_secs_f32();
        if elapsed < 2. {
            return;
        }
        let rate = self.frames as f32 / elapsed;
        let cpu = main_thread_cpu_ms();
        let busy = ((cpu - self.frames_cpu) / (elapsed as f64 * 1000.)) as f32;
        let per_frame = (cpu - self.frames_cpu) / self.frames as f64;
        let requests = gpui_m3::motion::take_frame_requests();
        let (notifies, causes) = self.redraws.take();
        self.frames = 0;
        self.frames_since = std::time::Instant::now();
        self.frames_cpu = cpu;
        if rate < 30. && busy < 0.6 {
            self.hot_spells = 0;
            return;
        }
        let shown = self.panes.shown().iter().map(|k| self.chats.iter().find(|c| &c.key == k).map_or(0, |c| c.items.len())).collect::<Vec<_>>();
        self.hot_spells += 1;
        if self.hot_spells == 2 || self.hot_spells % 15 == 0 {
            let top: Vec<String> = requests.iter().take(8).map(|(at, n)| format!("{at} ×{n}")).collect();
            tracing::warn!(
                cuadros_por_s = format!("{rate:.0}"),
                hilo_ocupado = format!("{:.0} %", busy * 100.),
                ms_por_cuadro = format!("{per_frame:.0}"),
                partes = %shown.iter().map(usize::to_string).collect::<Vec<_>>().join(" + "),
                mezcla = style::blending(),
                paneles = self.panes.count(),
                trabajando = self.chats.iter().filter(|c| c.busy).count(),
                // Avisos de la vista entera en el tramo, y lo que llegó en él.
                avisos = notifies,
                causas = %causes,
                tramo_s = format!("{elapsed:.1}"),
                sitios = requests.len(),
                pedidos = %top.join(", "),
                "Atic Code se redibuja sin parar"
            );
        }
    }

    /// Los espacios desplegados en la barra sin su historial lo piden. Al abrir la
    /// app solo se pedía el del espacio activo, y uno que ya venía desplegado se
    /// quedaba en «Cargando…» hasta plegarlo y desplegarlo.
    pub(super) fn load_missing_history(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<u64> = self
            .workspaces
            .list()
            .iter()
            .filter(|w| !w.collapsed && !self.history.contains_key(&w.id) && !self.history_loading.contains(&w.id))
            .map(|w| w.id)
            .collect();
        for workspace in missing {
            self.load_history_for(workspace, cx);
        }
    }

    /// Al abrir un espacio por primera vez se despliega; si después se pliega,
    /// se respeta (`expandOnOpen` de la referencia).
    fn expand_first_open(&mut self, id: u64) {
        if self.configs.first_open(id) {
            self.workspaces.set_collapsed(id, false);
        }
    }

    fn select_workspace(&mut self, id: u64, cx: &mut Context<Self>) {
        self.save_tree_state();
        self.sync_panel_owner(cx);
        // Cambiar de proyecto en el inicio no borra lo escrito: se lleva al borrador nuevo.
        let hero_draft = self.active.is_none().then(|| (self.composer.read(cx).text().to_string(), self.attachments.clone()));
        self.workspaces.select(id);
        self.expand_first_open(id);
        if self.active_chat().is_some_and(|c| c.workspace != id) {
            self.active = None;
            self.sync_panel_owner(cx);
        }
        self.sync_draft(cx);
        if let Some((text, attachments)) = hero_draft {
            if self.composer.read(cx).text().is_empty() && self.attachments.is_empty() && !text.trim().is_empty() {
                self.attachments = attachments;
                self.composer.update(cx, |area, cx| area.set_text(&text, cx));
            }
        }
        self.doc = None;
        self.leave_workspace_tabs(cx);
        self.active_file = None;
        self.repos.clear();
        self.file_index = None;
        self.explorer.refresh();
        self.restore_tree_state();
        self.load_history_for(id, cx);
        self.refresh_changes(cx);
        self.warn_missing_folders(id, cx);
        cx.notify();
    }

    /// Avisa de las carpetas del espacio que ya no existen (`store.ts:102` de la referencia).
    fn warn_missing_folders(&mut self, id: u64, cx: &mut Context<Self>) {
        let note = self.workspaces.get(id).and_then(|w| vscode::missing_note(&w.folders));
        if let Some(note) = note {
            self.show_toast(note, cx);
        }
    }

    fn pick_folders(&mut self, add_to: Option<u64>, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some(crate::i18n::t("pill.code.mod.choose").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let _ = this.update(cx, |view, cx| {
                let id = match add_to {
                    Some(id) => {
                        view.workspaces.add_folders(id, paths);
                        id
                    }
                    None => view.workspaces.create(paths),
                };
                view.select_workspace(id, cx);
            });
        })
        .detach();
    }

    fn remove_workspace(&mut self, id: u64, cx: &mut Context<Self>) {
        let keys: Vec<String> = self.chats.iter().filter(|c| c.workspace == id).map(|c| c.key.clone()).collect();
        for key in keys {
            self.close_chat(&key, cx);
        }
        self.workspaces.remove(id);
        self.history.remove(&id);
        self.tree_state.forget(id);
        if let Some(active) = self.active_workspace() {
            self.select_workspace(active, cx);
        }
        cx.notify();
    }

    // --- Conversaciones ---------------------------------------------------------------

    fn active_chat(&self) -> Option<&Chat> {
        let key = self.active.as_deref()?;
        self.chats.iter().find(|c| c.key == key)
    }

    fn open_demo(&mut self) {
        let Some(workspace) = self.workspaces.active() else {
            return;
        };
        let Some(cwd) = workspace.main().cloned() else {
            return;
        };
        let id = workspace.id;
        let key = self.new_key();
        self.chats.push(demo::chat(key.clone(), id, cwd));
        self.active = Some(key);
        self.side = Some(Side::Changes);
    }

    /// La clave de una conversación nueva. Lleva la marca de esta ejecución: el proceso del
    /// agente sobrevive a la pill y una clave de la vez anterior no debe repetirse.
    fn new_key(&mut self) -> String {
        static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let run = RUN.get_or_init(|| {
            let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
            format!("{millis:x}")
        });
        self.next_key += 1;
        format!("c{}-{run}", self.next_key)
    }

    fn new_chat(&mut self, workspace: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_workspace() != Some(workspace) {
            self.select_workspace(workspace, cx);
        }
        self.active = None;
        self.new_pick = false;
        // Lo instalado o iniciado fuera con Atic abierta (sin reiniciar): en segundo plano.
        self.refresh_provider_presence(cx);
        self.load_setup(false, cx);
        // El chat nuevo parte con un proveedor que tenga sesión y cuota, no
        // siempre con Claude (ver `config::default_provider`).
        self.apply_default_provider(cx);
        self.apply_bypass_default(workspace);
        self.sync_draft(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Con «Permisos sin preguntar por defecto» (Ajustes), lo que se prepara para una
    /// conversación nueva parte en el modo que no pregunta: Claude en su modo del espacio y
    /// cada agente ACP con modo conocido (Codex, Antigravity) en su borrador. Los demás
    /// (OpenCode, Cursor, Grok) se marcan al abrir la sesión (`ensure_live`).
    pub(super) fn apply_bypass_default(&mut self, workspace: u64) {
        if !self.configs.bypass_by_default {
            return;
        }
        self.configs.apply_bypass_default(workspace);
        for (cli, draft) in self.acp_drafts.iter_mut() {
            let offered: Vec<&str> = draft.modes.iter().map(|(id, _, _)| id.as_str()).collect();
            if let Some(mode) = config::acp_bypass_mode(cli, &offered) {
                Self::migrate_apply_acp_mode(draft, mode);
            }
        }
    }

    /// La sesión de `agy` según el llavero, con caché corta: leerlo en cada
    /// cuadro trabaría la ventana (`provider_states` se llama al dibujar).
    /// El llavero solo dice que alguna vez se entró; si el agente pide entrar,
    /// la nota (`provider_notes`) manda sobre esto.
    pub(super) fn agy_keyring_session() -> bool {
        use std::time::Duration;
        static CACHE: std::sync::Mutex<Option<(bool, std::time::Instant)>> = std::sync::Mutex::new(None);
        const KEYRING_TTL: Duration = Duration::from_secs(60);
        let cached = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|(_, at)| at.elapsed() < KEYRING_TTL)
            .map(|(signed_in, _)| *signed_in);
        if let Some(signed_in) = cached {
            return signed_in;
        }
        let signed_in = crate::quota::antigravity_usage::detected();
        if let Ok(mut cache) = CACHE.lock() {
            *cache = Some((signed_in, std::time::Instant::now()));
        }
        signed_in
    }

    /// El estado de cada proveedor para elegir el predeterminado y para atenuar
    /// el selector: instalado, con sesión y con cuota. Lo instalado y la sesión
    /// salen de `setup` y de lo que revisa `agent_setup`; la cuota, de la
    /// terminal (ver `migrate_quota_hit`), que otros hilos ponen al día. Y por
    /// encima de todo, lo observado: si el proveedor pidió entrar, cuenta sin
    /// sesión hasta que responda (ver `provider_notes`).
    pub(super) fn provider_states(&self, cx: &gpui::App) -> Vec<config::ProviderState> {
        config::Provider::ORDER
            .into_iter()
            .map(|provider| {
                let agent = provider.agent_id();
                // Una sola fuente con la tarjeta de proveedores (`setup_row_state`): si la
                // tarjeta dice «Con sesión», el chat no puede decir «ningún agente listo».
                let (installed, detected) = self.setup_row_state(provider.cli().unwrap_or("claude"));
                // Sin dato de sesión, como en la tarjeta (`provider_action`): quien no puede
                // preguntarla (Codex, OpenCode, Cursor, Grok) cuenta con sesión si está
                // instalado, y el primer error de sesión lo corrige (`ProviderNote`). Claude
                // sin revisar aún no cuenta, para no partir con él sin saberlo.
                let signed_in = self.observed_signed_in_for(provider.cli(), detected.unwrap_or(provider != config::Provider::Claude));
                let quota_ok = !self.migrate_quota_hit(agent, cx).0;
                config::ProviderState { provider, installed, signed_in, quota_ok }
            })
            .collect()
    }

    /// La nota vigente de un proveedor (`None`: sin evidencia o caducada).
    /// El agente de Claude va con `None`.
    pub(super) fn provider_note(&self, cli: Option<&'static str>) -> Option<&provider_error::ProviderNote> {
        self.provider_notes.get(cli.unwrap_or("claude")).filter(|note| provider_error::note_active(note))
    }

    /// Con sesión según lo detectado, salvo que el proveedor haya pedido entrar.
    fn observed_signed_in_for(&self, cli: Option<&'static str>, detected: bool) -> bool {
        provider_error::observed_signed_in(self.provider_note(cli), detected)
    }

    /// Anota lo que el proveedor dijo de su sesión (y lo publica para el
    /// onboarding); solo habla la sesión o el arranque: el resto no mancha el
    /// estado (ver `should_record_note`).
    pub(super) fn record_provider_note(&mut self, cli: Option<&'static str>, failure: provider_error::ProviderFailure) {
        if !provider_error::should_record_note(failure) {
            return;
        }
        let key = cli.unwrap_or("claude");
        let note = provider_error::ProviderNote::new(failure);
        self.provider_notes.insert(key, note);
        provider_error::note_store_record(key, note);
    }

    /// Olvida lo anotado de un proveedor: respondió o se revisa de nuevo.
    pub(super) fn clear_provider_note(&mut self, cli: Option<&'static str>) {
        let key = cli.unwrap_or("claude");
        self.provider_notes.remove(key);
        provider_error::note_store_clear(key);
    }

    /// Olvida todo lo anotado (el botón «Volver a revisar»).
    pub(super) fn clear_provider_notes(&mut self) {
        self.provider_notes.clear();
        provider_error::note_store_clear_all();
    }

    /// Por qué el proveedor no está listo (`None`: listo para empezar).
    pub(super) fn provider_issue(&self, cli: Option<&'static str>, cx: &gpui::App) -> Option<config::ProviderIssue> {
        let provider = config::Provider::from_cli(cli);
        let state = self.provider_states(cx).into_iter().find(|state| state.provider == provider)?;
        config::ProviderIssue::of(state)
    }

    /// Ningún proveedor listo: el chat nuevo lo avisa con un botón a Agentes.
    pub(super) fn no_provider_ready(&self, cx: &gpui::App) -> bool {
        !self.provider_states(cx).iter().any(|state| state.ready())
    }

    /// Por qué el compositor no deja escribir (`None`: listo). Pura: la vista la usa para
    /// atenuar la caja y cambiar su ayuda, sin copiar la lógica.
    pub(super) fn composer_blocked_reason(no_provider_ready: bool) -> Option<ComposerBlocked> {
        no_provider_ready.then_some(ComposerBlocked::NoProvider)
    }

    /// Con qué espacio parte una conversación nueva: el activo si sigue existiendo;
    /// si no, suelta sin proyecto (`None`). Pura: los recientes no cambian la selección,
    /// solo el orden del menú.
    pub(super) fn initial_workspace(active: Option<u64>, exists: impl Fn(u64) -> bool) -> Option<u64> {
        active.filter(|id| exists(*id))
    }

    /// Los recientes del menú de proyecto, sin el activo y con tope. Pura.
    pub(super) fn recent_workspaces(ids: &[u64], active: Option<u64>, limit: usize) -> Vec<u64> {
        ids.iter().copied().filter(|id| Some(*id) != active).take(limit).collect()
    }

    /// El proveedor con que parte un chat nuevo: respeta lo elegido si sirve;
    /// si no, el primero con sesión y cuota. Nunca deja a Claude por defecto
    /// sin sesión o sin cuota.
    fn apply_default_provider(&mut self, cx: &mut Context<Self>) {
        let states = self.provider_states(cx);
        let prefer = Some(config::Provider::from_cli(self.next_agent));
        let last_used = self.configs.last_agent.as_deref().and_then(config::Provider::parse);
        if let Some(provider) = config::default_provider(&states, last_used, prefer) {
            // El chat vacío a la vista también debe seguirlo: un chat suelto recién
            // creado nace con Claude aunque `next_agent` ya sea otro.
            let chat_differs = self.active_chat().is_some_and(|chat| chat.items.is_empty() && !chat.live && chat.session_id.is_none() && chat.acp != provider.cli());
            if provider.cli() != self.next_agent || chat_differs {
                self.choose_agent(provider.cli(), cx);
            }
        }
    }

    /// Los datos de instalado y de sesión llegan después de abrir el chat (o cambian
    /// al entrar con otro proveedor): si el agente con que parte el chat nuevo ya no
    /// sirve, se vuelve a elegir uno que sí. No toca lo que el usuario está
    /// instalando o configurando en la tarjeta de proveedores.
    pub(super) fn reconcile_default_provider(&mut self, cx: &mut Context<Self>) {
        let current = config::Provider::from_cli(self.next_agent);
        if self.setup_selected == self.next_agent.or(Some("claude")) || self.setup_login.is_some_and(|(cli, _)| Some(cli) == self.next_agent.or(Some("claude"))) {
            return;
        }
        let states = self.provider_states(cx);
        let current_ready = states.iter().any(|state| state.provider == current && state.ready());
        let chat_pristine = self.active_chat().is_none_or(|chat| chat.items.is_empty() && !chat.live && chat.session_id.is_none());
        if !current_ready && chat_pristine {
            self.apply_default_provider(cx);
        }
    }

    /// Un chat suelto nuevo, sin proyecto (`newLooseChat` de la referencia). La sesión
    /// se abre al mandar el primer mensaje, como las demás.
    pub(super) fn new_loose_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Chat;
        let Some(dir) = loose_dir() else {
            self.show_toast(crate::i18n::t("pill.code.mod.noDataFolder"), cx);
            return;
        };
        // Los chats sueltos vacíos que quedaron sin usar se descartan.
        let current = self.active.clone();
        let antes: Vec<String> = self.chats.iter().map(|c| c.key.clone()).collect();
        self.chats.retain(|c| c.workspace != LOOSE || !c.items.is_empty() || c.live || c.session_id.is_some() || Some(&c.key) == current.as_ref());
        for key in antes.iter().filter(|key| !self.chats.iter().any(|c| &c.key == *key)) {
            hub::forget_session_token(key);
            hub::forget_agent_pid(key);
        }
        if self.active_chat().is_some_and(|c| c.workspace == LOOSE && c.items.is_empty() && c.session_id.is_none()) {
            self.refresh_provider_presence(cx);
            self.apply_default_provider(cx);
            self.focus_composer(window, cx);
            return;
        }
        let key = self.new_key();
        let mut loose = Chat::new(key.clone(), LOOSE, dir);
        loose.account = self.new_chat_account();
        self.chats.push(loose);
        self.active = Some(key);
        self.new_pick = false;
        // Como en `new_chat`: lo instalado o iniciado fuera, en segundo plano.
        self.refresh_provider_presence(cx);
        self.load_setup(false, cx);
        self.apply_default_provider(cx);
        self.sync_draft(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Abre la sesión de sondeo si no está: así el menú de modelos y «Cuenta y uso» tienen
    /// datos desde el inicio, sin esperar a la primera conversación.
    pub(super) fn ensure_probe(&mut self, cx: &mut Context<Self>) {
        if self.probe_live {
            return;
        }
        self.probe_live = true;
        self.probe_claude = claude_stamp();
        let cwd = crate::paths::home().map(std::ffi::OsString::from).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        self.request("start", json!({ "key": PROBE, "cwd": cwd }), cx, |view, reply, cx| {
            match &reply {
                Err(_) => view.probe_live = false,
                // El proceso del agente sobrevive a la pill: el sondeo que ya tenía puede ser de
                // un `claude` anterior. Sin saber de cuál, el próximo chequeo lo rehace.
                Ok(value) if value.get("reused").and_then(Value::as_bool) == Some(true) => {
                    view.probe_claude = None;
                    view.claude_checked = None;
                }
                Ok(_) => {}
            }
            cx.notify();
        });
    }

    /// Una vez por minuto: si el `claude` cambió desde que se abrió el sondeo (se actualizó),
    /// el sondeo se cierra y se vuelve a abrir con el nuevo, y su lista de modelos reemplaza
    /// la vieja. Las conversaciones abiertas siguen con el suyo hasta reabrirse.
    fn recheck_claude(&mut self, cx: &mut Context<Self>) {
        if !self.probe_live || self.claude_checked.is_some_and(|at| at.elapsed() < CLAUDE_CHECK_EVERY) {
            return;
        }
        self.claude_checked = Some(std::time::Instant::now());
        // Buscar `claude` lee el registro y recorre carpetas: en otro hilo.
        cx.spawn(async move |this, cx| {
            let now = cx.background_spawn(async { claude_stamp() }).await;
            let _ = this.update(cx, |view, cx| {
                if !view.probe_live || now.is_none() || now == view.probe_claude {
                    return;
                }
                tracing::info!("atic code: claude cambió; se rehace el sondeo para leer sus modelos");
                view.request("close", json!({ "key": PROBE }), cx, |view, _, cx| {
                    view.probe_live = false;
                    view.ensure_probe(cx);
                });
            });
        })
        .detach();
    }

    /// Una sesión viva para preguntar por la cuenta y el uso: la de la conversación a la
    /// vista o, si no hay, la de sondeo.
    pub(super) fn info_key(&self) -> Option<String> {
        self.active_chat().filter(|c| c.live).map(|c| c.key.clone()).or_else(|| self.probe_live.then(|| PROBE.to_string()))
    }

    /// Dónde abre la terminal: la carpeta de la conversación a la vista o, si
    /// no hay, la primera del proyecto abierto.
    fn terminal_dir(&self) -> Option<PathBuf> {
        match self.active_chat() {
            Some(chat) => self.workspace_dir(chat.workspace),
            None => self.workspaces.active().and_then(|w| w.main().cloned()),
        }
    }

    /// Las demás carpetas del espacio de la terminal: los agentes que abre las reciben
    /// con `--add-dir`, como en el espacio.
    fn terminal_extras(&self, cwd: Option<&PathBuf>) -> Vec<PathBuf> {
        let workspace = match self.active_chat() {
            Some(chat) => self.workspaces.get(chat.workspace),
            None => self.workspaces.active(),
        };
        match (workspace, cwd) {
            (Some(workspace), Some(cwd)) => workspace.extras(cwd),
            _ => Vec::new(),
        }
    }

    /// La terminal abre en el proyecto de la conversación a la vista: se le avisa en cada
    /// cuadro (sin redibujarla), así sus botones «+» y de agentes nunca usan uno viejo.
    pub(super) fn sync_terminal_dirs(&self, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        let extras = self.terminal_extras(cwd.as_ref());
        let hidden = self.configs.hidden_agents.clone();
        self.terminals.update(cx, |terminals, _| {
            terminals.cwd = cwd;
            terminals.extras = extras;
            terminals.hidden = hidden;
        });
    }

    /// Ctrl+J, Ctrl+` y el botón Terminal: la muestra u oculta (`toggleTerminal`).
    fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        let result = self.terminals.update(cx, |terminals, cx| {
            terminals.cwd = cwd;
            terminals.toggle(window, cx)
        });
        if let Err(error) = result {
            self.show_toast(error, cx);
        }
        cx.notify();
    }

    /// El botón Dispositivos de la barra superior (los emuladores).
    fn toggle_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminals.update(cx, |terminals, cx| terminals.toggle_devices(window, cx));
        cx.notify();
    }

    fn toggle_terminal_action(&mut self, _: &terminal::ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_terminal(window, cx);
    }

    /// Ctrl+T: una terminal nueva en la carpeta de la conversación.
    fn new_terminal_action(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        let result = self.terminals.update(cx, |terminals, cx| {
            terminals.cwd = cwd;
            terminals.open(None, None, window, cx)
        });
        if let Err(error) = result {
            self.show_toast(error, cx);
        }
        cx.notify();
    }

    /// La conversación abierta siguiente o anterior (sin los subagentes, que van dentro de
    /// la suya), dando la vuelta: Ctrl+Tab y Ctrl+Mayús+Tab en Windows, ⌘⌥↓ y ⌘⌥↑ (o ⌃Tab)
    /// en macOS (`shortcuts.rs`). Es como elegirla en la barra: con la vista dividida sigue
    /// la opción de la Configuración (`split::pick_chat`).
    fn next_chat_action(&mut self, _: &NextChat, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_chat(true, window, cx);
    }

    fn prev_chat_action(&mut self, _: &PrevChat, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_chat(false, window, cx);
    }

    fn cycle_chat(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let keys: Vec<String> = self.chats.iter().filter(|c| c.delegation.is_none() && (!c.items.is_empty() || c.session_id.is_some())).map(|c| c.key.clone()).collect();
        if let Some(key) = cycled(&keys, self.active.as_deref(), forward) {
            self.pick_chat(Some(key), None, LOOSE, window, cx);
        }
    }

    /// Ctrl+/: la Configuración en la pestaña Atajos.
    fn show_shortcuts_action(&mut self, _: &ShowShortcuts, _: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.settings_focus_search = true;
        self.settings_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        self.settings_tab = shortcuts::TAB;
        cx.notify();
    }

    /// Abre la Configuración en una pestaña (`general`, `claude`, `appearance`, `shortcuts`,
    /// `agents`, `phone` o su número) y, si se pide, el detalle de un agente en Agentes. Lo usa
    /// el reinicio (`restart.rs`) para volver a donde se estaba.
    pub(crate) fn open_settings_at(&mut self, tab: &str, agent: Option<&str>, cx: &mut Context<Self>) {
        let index = match tab {
            "general" => settings_search::GENERAL_TAB,
            "claude" => settings_search::AGENTS_TAB,
            "appearance" => settings_search::APPEARANCE_TAB,
            "shortcuts" => settings_search::SHORTCUTS_TAB,
            "agents" => settings_search::AGENTS_TAB,
            "phone" => settings_search::PHONE_TAB,
            other => other.parse().unwrap_or(settings_search::GENERAL_TAB).min(settings_search::TAB_TITLES.len() - 1),
        };
        self.settings_open = true;
        self.settings_focus_search = true;
        self.settings_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        self.settings_tab = index;
        let cli = agent.and_then(|agent| crate::agents::AGENTS.iter().find(|a| a.cli == agent)).map(|a| a.cli);
        if let Some(cli) = cli {
            self.settings_tab = settings_search::AGENTS_TAB;
            if !self.agent_details_open(cli) {
                self.toggle_agent_details(cli, cx);
            }
        }
        cx.notify();
    }

    /// Una terminal nueva en `dir` (el menú del panel Archivos).
    /// Reanuda en una pestaña de la terminal la sesión de un agente que no es
    /// Claude (desde la bandeja de agentes): `line` corre en `dir`.
    pub(crate) fn resume_in_terminal(&mut self, line: String, dir: PathBuf, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let dir = dir.display().to_string();
        // Entre comillas simples en zsh y en PowerShell; `;` separa en los dos.
        let quoted = if cfg!(windows) { format!("'{}'", dir.replace('\'', "''")) } else { format!("'{}'", dir.replace('\'', "'\\''")) };
        let command = format!("cd {quoted}; {line}");
        let opened = self.terminals.update(cx, |terminals, cx| terminals.open(Some(command), Some(title), window, cx));
        if let Err(error) = opened {
            self.show_toast(error, cx);
        }
        cx.notify();
    }

    fn open_terminal_at(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.terminals.update(cx, |terminals, cx| {
            terminals.cwd = Some(dir);
            terminals.open(None, None, window, cx)
        });
        if let Err(error) = result {
            self.show_toast(error, cx);
        }
        cx.notify();
    }

    /// Corre `command` en una pestaña nueva de la terminal integrada (`inTerminal` de la referencia).
    fn run_in_terminal(&mut self, command: String, name: &str, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.run_in_terminal_with_env(command, name, cwd, Vec::new(), window, cx);
    }

    /// Lo mismo, con el env de una cuenta (su carpeta de Claude/Codex). Fase B lo usa
    /// para el login y las consolas de cada cuenta.
    pub(super) fn run_in_terminal_with_env(&mut self, command: String, name: &str, cwd: Option<PathBuf>, env: Vec<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = cwd.or_else(|| self.terminal_dir());
        let result = self.terminals.update(cx, |terminals, cx| {
            terminals.cwd = cwd;
            terminals.open_with_env(Some(command), Some(name.to_string()), env, window, cx)
        });
        if let Err(error) = result {
            self.show_toast(error, cx);
        }
        cx.notify();
    }

    /// Archivos que manda la pill (una imagen del portapapeles): adjuntos en la conversación
    /// abierta, con la caja lista para escribir.
    pub(crate) fn attach_from_pill(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.take_files(paths, cx);
        self.focus_composer(window, cx);
    }

    fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn select_chat(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        // Una que ya está a la vista en otro panel: ese panel pasa a ser el activo.
        if let Some(pane) = self.panes.pane_of(key.clone()).filter(|pane| *pane != self.panes.focused) {
            self.focus_pane(pane, window, cx);
            return;
        }
        let mut workspace = None;
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.unread = false;
            chat.used_at = std::time::Instant::now();
            workspace = Some(chat.workspace);
        }
        // Su proyecto pasa a ser el activo: la cabecera, el título de la ventana y los paneles
        // de Cambios y Archivos son los de la conversación que se ve, no los del último elegido.
        if let Some(id) = workspace.filter(|id| *id != LOOSE && self.workspaces.get(*id).is_some()) {
            self.workspaces.select(id);
        }
        self.active = Some(key.clone());
        self.sync_panel_owner(cx);
        // Su borrador vuelve a la caja.
        self.sync_draft(cx);
        // La rama y los cambios pasan enseguida a los de esta conversación (o a nada, sin proyecto).
        self.refresh_changes(cx);
        let focused = self.panes.focused;
        self.panes.put(focused, Some(key.clone()));
        self.limit_live(cx);
        self.sync_chat_settings(&key, cx);
        self.refresh_elsewhere(&key, cx);
        self.scroll_to_end(&key);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Abre una conversación guardada: su historial ahora, la sesión al escribir.
    fn open_session(&mut self, workspace: u64, info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.attach_session(workspace, info, None, cx) {
            self.select_chat(key, window, cx);
        }
    }

    /// Lo de `open_session` sin mirarla: la conversación guardada queda en la barra con
    /// su historial (o se usa la que ya está abierta). `after` corre cuando el historial
    /// ya está cargado (o enseguida, si ya estaba abierta). Devuelve su clave.
    pub(crate) fn attach_session(
        &mut self,
        workspace: u64,
        info: SessionInfo,
        after: Option<Box<dyn FnOnce(&mut Self, &mut Context<Self>) + 'static>>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if let Some(chat) = self.chats.iter().find(|c| c.listed_session() == Some(info.session_id.as_str())) {
            let key = chat.key.clone();
            if let Some(after) = after {
                after(self, cx);
            }
            return Some(key);
        }
        let cwd = self.workspace_dir(workspace)?;
        // Desde el Historial con el espacio de los sueltos, una sesión de proyecto se
        // retomaba con esa carpeta: el proceso quedaba con el `cwd` equivocado y su
        // historial vacío. Si es de un proyecto conocido, manda el proyecto.
        let (workspace, cwd) = Self::fixed_session_place(&self.workspaces, &self.history, &self.chats, &cwd, Some(info.session_id.as_str()))
            .unwrap_or_else(|| (workspace, cwd));
        let key = self.new_key();
        let mut chat = Chat::new(key.clone(), workspace, cwd.clone());
        // Quien la abre puede no saber de qué agente es (el menú de la fila, el notch): la lista sí.
        let agent = info.agent.or_else(|| self.history.values().flatten().find(|i| i.session_id == info.session_id).and_then(|i| i.agent));
        match agent {
            // Una de Codex se retoma con su hilo al escribirle (`ensure_live`).
            Some(cli) => {
                chat.acp = Some(cli);
                chat.acp_session = Some(info.session_id.clone());
            }
            None => chat.session_id = Some(info.session_id.clone()),
        }
        chat.title = info.title.clone();
        chat.account = self.saved_account(accounts::AccountProvider::from_cli(chat.acp), &info.session_id);
        self.chats.push(chat);
        // Si es la madre de subagentes que siguieron trabajando tras reiniciar la pill, vuelven a ella.
        for child in delegate::relink_children(&mut self.chats) {
            self.sync_tag(&child);
        }
        let opened = key.clone();
        let session_id = info.session_id.clone();
        // El nombre de una de agente ACP es el de la lista (el de Atic o el del primer mensaje).
        let listed_title = Some(info.title.clone()).filter(|t| agent.is_some() && !t.trim().is_empty());
        let params = json!({ "sessionId": info.session_id, "dir": cwd, "agent": agent, "key": key.clone() });
        // Retoma el modelo y el esfuerzo con los que terminó (`adoptSessionSettings` de la referencia).
        let settings_key = key.clone();
        self.request("sessionSettings", params.clone(), cx, move |view, reply, cx| {
            let Ok(last) = reply else {
                return;
            };
            let Some(model) = last.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) else {
                return;
            };
            let Some(chat) = view.chats.iter_mut().find(|c| c.key == settings_key) else {
                return;
            };
            if chat.acp.is_some() {
                return;
            }
            chat.want_model = Some(model.to_string());
            if let Some(effort) = last.get("effort").and_then(Value::as_str).filter(|e| !e.is_empty()) {
                chat.want_effort = Some(effort.to_string());
            }
            chat.sent_model = Some(model.to_string());
            view.sync_chat_settings(&settings_key, cx);
            cx.notify();
        });
        // La cadena del traspaso, si se guardó: las sesiones previas se leen
        // primero en una cabecera y lo actual se carga después delante de ella.
        let mut records: Vec<transfer::TransferRecord> = transfer::chain_for(&session_id)
            .into_iter()
            .filter(|r| r.prev_session.as_deref().is_some_and(|s| !s.is_empty()))
            .collect();
        records.sort_by_key(|r| r.at_ms);
        if records.is_empty() {
            self.request("sessionMessages", params, cx, move |view, reply, cx| {
                view.finish_attach(key, session_id, listed_title, None, after, reply, cx);
            });
            return Some(opened);
        }
        let head = Chat::new(format!("{opened}-prev"), workspace, cwd.clone());
        let params_current = params.clone();
        self.load_transfer_head(opened.clone(), head, records, cx, move |view, key, head, cx| {
            view.request("sessionMessages", params_current, cx, move |view, reply, cx| {
                view.finish_attach(key, session_id, listed_title, Some(head), after, reply, cx);
            });
        });
        Some(opened)
    }

    /// Lo actual ya leído (`sessionMessages`): las miniaturas fuera del hilo,
    /// el historial, la cabecera previa del traspaso si la hay y el resto como
    /// siempre. `head` trae las sesiones previas ya leídas con sus separadores.
    fn finish_attach(
        &mut self,
        key: String,
        session_id: String,
        listed_title: Option<String>,
        head: Option<Chat>,
        after: Option<Box<dyn FnOnce(&mut Self, &mut Context<Self>) + 'static>>,
        reply: sidecar::Reply,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_spawn(async move {
                    if let Ok(messages) = &reply {
                        chat::warm_thumbnails(messages.as_array().map(Vec::as_slice).unwrap_or_default());
                    }
                    reply
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) else {
                    return;
                };
                match reply {
                    Ok(messages) => {
                        chat.load_history(&view.models, messages.as_array().map(Vec::as_slice).unwrap_or_default(), None);
                        // Las sesiones previas del traspaso, delante de lo actual.
                        if let Some(head) = head {
                            chat.prepend_history(head);
                        }
                        // El nombre que le puso el usuario: `load_history` lo pisó con el primer mensaje.
                        if let Some(title) = listed_title {
                            chat.title = title;
                        } else {
                            let cwd = chat.cwd.clone();
                            view.adopt_custom_title(&key, &session_id, &cwd, cx);
                        }
                    }
                    Err(error) => chat.notice(tf("pill.code.mod.readFailed", &[("error", &error)]), true),
                }
                view.note_saved_subagents(&key);
                view.recover(cx);
                if view.panes.pane_of(key.clone()).is_some() {
                    view.scroll_to_end(&key);
                }
                if let Some(after) = after {
                    after(view, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lee las sesiones previas de un traspaso, en orden, en la cabecera `head`:
    /// sus mensajes más el separador de cada registro. Si una no se puede
    /// cargar (su proveedor no la trae), el separador queda igual con el enlace
    /// para abrirla. `done` recibe la cabecera lista.
    fn load_transfer_head(
        &mut self,
        key: String,
        head: Chat,
        records: Vec<transfer::TransferRecord>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, String, Chat, &mut Context<Self>) + 'static,
    ) {
        let Some(record) = records.first().cloned() else {
            done(self, key, head, cx);
            return;
        };
        let rest = records[1..].to_vec();
        // Un relevo no rehidrata la anterior, que es otra conversación: solo va el enlace.
        if record.handoff {
            let mut head = head;
            head.items.push(chat::Item::Transfer(transfer::TransferMark::from_record(&record, false)));
            self.load_transfer_head(key, head, rest, cx, done);
            return;
        }
        let session = record.prev_session.clone().unwrap_or_default();
        let dir = record.prev_cwd.clone().map(PathBuf::from).unwrap_or_else(|| head.cwd.clone());
        let origin = (!record.from_provider.is_empty()).then_some(record.from_provider.as_str()).or(record.prev_agent.as_deref());
        let agent = origin.and_then(|cli| (cli != "claude").then(|| acp::agent(cli)).flatten().map(|a| a.cli));
        // Claude y Codex las lee el sidecar en la carpeta de la cuenta con que se abrió la
        // sesión previa, no la del chat actual: sin `key`, `request` no pone la de este chat.
        let provider = accounts::AccountProvider::from_cli(agent);
        let account = self.saved_account(provider, &session).unwrap_or_default();
        let params = match agent {
            None => json!({ "sessionId": session, "dir": dir, "agent": agent, "configDir": self.account_dir_for(accounts::AccountProvider::Claude, &account) }),
            Some("codex") => json!({ "sessionId": session, "dir": dir, "agent": agent, "codexHome": self.account_dir_for(accounts::AccountProvider::Codex, &account) }),
            Some(_) => json!({ "sessionId": session, "dir": dir, "agent": agent, "key": key.clone() }),
        };
        let next_key = key.clone();
        self.request("sessionMessages", params, cx, move |view, reply, cx| {
            let mut head = head;
            match reply {
                Ok(messages) => {
                    let mut seg = Chat::new(format!("{next_key}-seg"), head.workspace, head.cwd.clone());
                    seg.load_history(&view.models, messages.as_array().map(Vec::as_slice).unwrap_or_default(), None);
                    head.append_loaded(seg);
                    head.items.push(chat::Item::Transfer(transfer::TransferMark::from_record(&record, false)));
                }
                Err(_) => {
                    head.items.push(chat::Item::Transfer(transfer::TransferMark::from_record(&record, true)));
                }
            }
            view.load_transfer_head(next_key, head, rest, cx, done);
        });
    }

    /// Rehidrata la cadena del traspaso del chat `key` (del tag, al retomar del
    /// proceso): las sesiones previas delante de lo actual, con separadores.
    /// Sin marcas todavía: no repite lo ya rehidratado.
    fn rehydrate_chain(&mut self, key: &str, records: Vec<transfer::TransferRecord>, cx: &mut Context<Self>) {
        let has = self.chats.iter().find(|c| c.key == key).is_some_and(|c| c.items.iter().any(|i| matches!(i, chat::Item::Transfer(_))));
        if has {
            return;
        };
        let mut records: Vec<transfer::TransferRecord> =
            records.into_iter().filter(|r| r.prev_session.as_deref().is_some_and(|s| !s.is_empty())).collect();
        if records.is_empty() {
            return;
        }
        records.sort_by_key(|r| r.at_ms);
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let head = Chat::new(format!("{key}-prev"), chat.workspace, chat.cwd.clone());
        let owned = key.to_string();
        self.load_transfer_head(owned.clone(), head, records, cx, move |view, key, head, cx| {
            let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) else {
                return;
            };
            chat.prepend_history(head);
            view.sync_tag(&key);
            if view.panes.pane_of(key.clone()).is_some() {
                view.scroll_to_end(&key);
            }
            cx.notify();
        });
    }

    /// «Abrir» en el separador de un traspaso: la sesión anterior en su propio
    /// chat, para seguirla o revisarla (la continuada sigue en este).
    fn open_prev_session(&mut self, key: &str, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((workspace, session, title, agent)) = self.chats.iter().find(|c| c.key == key).and_then(|chat| match chat.items.get(index) {
            Some(chat::Item::Transfer(mark)) => mark.prev_session.clone().map(|session| {
                let title = mark.handoff.then(|| mark.from_label.clone()).or_else(|| mark.prev_account.clone());
                let title = title.unwrap_or_else(|| crate::i18n::t("pill.code.transfer.prevFallback").to_string());
                let agent = (mark.from_provider != "claude").then(|| acp::agent(&mark.from_provider)).flatten().map(|a| a.cli);
                (chat.workspace, session, title, agent)
            }),
            _ => None,
        }) else {
            return;
        };
        let info = SessionInfo { session_id: session, title, modified: None, branch: None, agent };
        self.open_session(workspace, info, window, cx);
    }

    /// Deja como mucho `MAX_LIVE` procesos de Claude abiertos: cierra los de
    /// las conversaciones inactivas, que siguen en la lista y se retoman al
    /// escribirles.
    fn limit_live(&mut self, cx: &mut Context<Self>) {
        let live = self.live_chats();
        for key in idle_to_close(&live, self.active.as_deref(), MAX_LIVE) {
            self.retire_idle(&key, cx);
        }
    }

    /// Las abiertas: su clave, su último uso y si se pueden cerrar (no
    /// trabajan, no esperan un permiso ni tienen tareas en segundo plano, y
    /// tienen sesión para retomarlas).
    fn live_chats(&self) -> Vec<(String, std::time::Instant, bool)> {
        self.chats
            .iter()
            .filter(|c| c.live)
            .map(|c| (c.key.clone(), c.used_at, !c.in_use() && !c.just_finished() && !gate::occupies_slot(c) && c.session_id.is_some()))
            .collect()
    }

    /// Cierra el proceso de una conversación solo si está libre de verdad. La pill puede creerlo y
    /// que Claude Code esté abriendo un turno (terminó una tarea en segundo plano): ahí el proceso
    /// del agente se niega, y la conversación sigue como estaba.
    fn retire_idle(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.chats.iter().any(|c| c.key == key && c.acp.is_some()) {
            self.retire(key, cx);
            return;
        }
        let owned = key.to_string();
        self.request("close", json!({ "key": key, "idle": true }), cx, move |view, reply, cx| {
            let Ok(reply) = reply else {
                return;
            };
            if reply.get("busy").and_then(Value::as_bool).unwrap_or(false) {
                if let Some(chat) = view.chats.iter_mut().find(|c| c.key == owned) {
                    chat.live = true;
                    chat.busy |= reply.get("turn").and_then(Value::as_bool).unwrap_or(false);
                }
                cx.notify();
            }
        });
        self.mark_retired(key);
    }

    /// Cierra el proceso de una conversación; queda en la lista para retomarla.
    fn retire(&mut self, key: &str, cx: &mut Context<Self>) {
        self.fire("close", json!({ "key": key }), cx);
        self.mark_retired(key);
    }

    fn mark_retired(&mut self, key: &str) {
        // Su proceso se fue: el pid anotado deja de valer hasta que se reanude.
        hub::forget_agent_pid(key);
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.live = false;
            chat.busy = false;
            chat.starting = false;
            chat.applied = None;
        }
    }

    /// Cierra las que llevan `IDLE_CLOSE` sin usarse (ni a la vista).
    fn close_idle(&mut self, cx: &mut Context<Self>) {
        let live = self.live_chats();
        let shown = self.panes.shown();
        let expired = idle_expired(&live, &shown, std::time::Instant::now(), IDLE_CLOSE);
        for key in &expired {
            self.retire_idle(key, cx);
        }
        if !expired.is_empty() {
            tracing::info!(cerradas = expired.len(), "atic code: procesos de conversaciones inactivas cerrados");
            cx.notify();
        }
    }

    /// Compacta las conversaciones grandes que llevan `compact_idle_after()` sin
    /// uso, con el caché de prompts todavía tibio. Corre antes que `close_idle`:
    /// el cierre es a los 15 minutos, así que no mata el proceso antes. La
    /// compactación cuenta como uso al terminar (`used_at`), de modo que el cierre
    /// por tiempo corre desde ahí.
    fn compact_idle(&mut self, cx: &mut Context<Self>) {
        let after = compact_idle_after();
        let now = std::time::Instant::now();
        let due: Vec<String> = self
            .chats
            .iter()
            .filter(|c| {
                let probe = CompactProbe {
                    enabled: self.configs.get(c.workspace).compact_idle,
                    claude: c.acp.is_none(),
                    live: c.live,
                    in_use: c.in_use(),
                    queued: c.queued.len(),
                    context: c.context,
                    idle: now.saturating_duration_since(c.used_at),
                    done: c.idle_compacted,
                    ends_compacted: ends_compacted(&c.items),
                    closing: self.closing,
                };
                compact_when_idle(&probe, after)
            })
            .map(|c| c.key.clone())
            .collect();
        for key in due {
            let text = crate::i18n::t("pill.code.mod.compactIdle").to_string();
            self.compact_quietly(&key, text, true, cx);
        }
    }

    /// Compacta las conversaciones de Claude quietas cuyo contexto pasó el umbral que el
    /// usuario eligió («Autocompactar al llegar a»). Corre con el mismo reloj que la
    /// compactación por inactividad, entre un turno y el siguiente.
    fn compact_over_limit(&mut self, cx: &mut Context<Self>) {
        let due: Vec<(String, u64)> = self
            .chats
            .iter()
            .filter_map(|c| {
                let threshold = self.configs.get(c.workspace).auto_compact_tokens;
                let probe = AutoCompactProbe {
                    threshold,
                    claude: c.acp.is_none(),
                    live: c.live,
                    in_use: c.in_use(),
                    queued: c.queued.len(),
                    used: c.context.map(|(used, _)| used),
                    ends_compacted: ends_compacted(&c.items),
                    closing: self.closing,
                };
                compact_over_threshold(&probe).then(|| (c.key.clone(), threshold))
            })
            .collect();
        for (key, threshold) in due {
            let text = tf("pill.code.mod.compactAuto", &[("tokens", &format!("{}k", threshold / 1000))]);
            self.compact_quietly(&key, text, false, cx);
        }
    }

    /// Manda `/compact` a una conversación sin tocar el borrador ni dibujar una
    /// burbuja del usuario (su eco, `isReplay`, se descarta solo). Deja un aviso.
    fn compact_quietly(&mut self, key: &str, notice: String, idle: bool, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        chat.idle_compacted |= idle;
        chat.busy = true;
        chat.auto_turn = false;
        chat.notice(notice, false);
        tracing::info!(key, idle, "atic code: compactando una conversación sin que lo pida el usuario");
        let failed_key = key.to_string();
        self.request("send", json!({ "key": key, "text": "/compact", "images": [] }), cx, move |view, reply, _| {
            if let Err(error) = reply {
                if let Some(chat) = view.chats.iter_mut().find(|c| c.key == failed_key) {
                    chat.busy = false;
                    chat.notice(tf("pill.code.mod.sendFailed", &[("error", &error)]), true);
                }
            }
        });
        cx.notify();
    }

    fn watch_idle(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(IDLE_CHECK).await;
            if this
                .update(cx, |view, cx| {
                    view.compact_idle(cx);
                    view.compact_over_limit(cx);
                    view.close_idle(cx);
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    fn close_chat(&mut self, key: &str, cx: &mut Context<Self>) {
        // Un hijo aislado se lleva su worktree solo si ya no tiene trabajo sin fusionar; si no,
        // se conserva y se avisa. Es git: se revisa fuera del hilo, ya cerrada.
        let work = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).and_then(delegate::Delegation::worktree_to_clean);
        match self.chats.iter().find(|c| c.key == key).and_then(close_request) {
            Some(Close::Session) => self.fire("close", json!({ "key": key }), cx),
            // Sin la sesión enganchada, el proceso del agente se lo pide directo: si no, al
            // volver a conectarse lo devolvería en el saludo y reaparecería en la barra.
            Some(Close::Agent) => {
                let _ = self.sidecar.call("procKill", json!({ "key": key }));
            }
            None => {}
        }
        self.gate_cancel(key, gate::CancelBy::Closed);
        self.forget_delegation(key);
        self.chats.retain(|c| c.key != key);
        self.handoff_drafts.remove(key);
        self.elsewhere.remove(key);
        // Su token y su pid dejan de valer: ningún proceso huérfano sigue entrando como ella.
        hub::forget_session_token(key);
        hub::forget_agent_pid(key);
        app_view::close(key);
        self.drop_list(key);
        if self.active.as_deref() == Some(key) {
            self.active = None;
            self.sync_draft(cx);
        }
        self.forget_in_panes(key);
        if let Some(work) = work {
            self.clean_closed_worktree(work, cx);
        }
        cx.notify();
    }

    /// Una conversación sin mensajes ni sesión cuyo proceso sigue abierto: se puede
    /// reiniciar sin perder nada (`refreshIdleChat` de la referencia).
    fn is_idle_chat(chat: &Chat) -> bool {
        chat.live && chat.items.is_empty() && chat.session_id.is_none() && chat.fork.is_none() && !chat.busy
    }

    /// Cierra el proceso de la conversación visible si está vacía: la próxima vez que
    /// se escriba se abre otro con la configuración y la versión de Claude de ahora.
    /// Devuelve si lo reinició.
    pub(super) fn restart_idle_chat(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(key) = self.active.clone().filter(|key| self.chats.iter().any(|c| &c.key == key && Self::is_idle_chat(c))) else {
            return false;
        };
        self.fire("close", json!({ "key": key }), cx);
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.live = false;
            chat.starting = false;
            chat.applied = None;
        }
        cx.notify();
        true
    }

    /// Abre la sesión en el sidecar si no está abierta (nueva o retomada).
    fn ensure_live(&mut self, key: &str, cx: &mut Context<Self>) {
        // Una sesión de Claude, un solo proceso: si otro chat de la misma sesión tiene el suyo
        // abierto y libre, se cierra antes de retomarla aquí. Si trabaja, el proceso del agente
        // rechaza abrir el segundo (no se le corta el turno).
        if let Some((twin, in_use)) = live_twin(&self.chats, key) {
            tracing::info!(key, twin, in_use, "atic code: otro chat tiene abierta esta sesión");
            if !in_use {
                self.retire(&twin, cx);
            }
        }
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        if chat.live {
            return;
        }
        let account_before = self.pin_account(key);
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let workspace = self.workspaces.get(chat.workspace);
        // Un hijo aislado solo ve su worktree: ni las demás carpetas del
        // proyecto llegan a sus directorios adicionales.
        // Un revisor solo ve su copia (`delegate/reviewer.rs`).
        let reviewer = review::review_of_cwd(&chat.cwd).is_some();
        let isolated = reviewer || chat.delegation.as_ref().is_some_and(|d| d.worktree.is_some());
        let extras = if isolated { vec![chat.cwd.clone()] } else { workspace.map(|w| w.extras(&chat.cwd)).unwrap_or_default() };
        let names: Vec<String> = workspace.map(|w| w.folders.iter().map(|f| f.display().to_string()).collect()).unwrap_or_default();
        let mut params = json!({ "key": key, "cwd": chat.cwd });
        // Lo que se suma al prompt de sistema de Claude, junto.
        let mut system = Vec::new();
        if chat.workspace == LOOSE {
            // La carpeta propia se crea con la primera sesión.
            params["createCwd"] = json!(true);
            system.push(LOOSE_CONTEXT.to_string());
        }
        let mut extras = extras;
        // Los pegados largos se guardan fuera del proyecto: así Claude los lee sin pedir permiso.
        if let Some(root) = pasted_dir_for_agent() {
            extras.push(root);
        }
        if !extras.is_empty() {
            params["additionalDirectories"] = json!(extras);
        }
        if names.len() > 1 {
            system.push(format!("Este proyecto tiene varias carpetas; puedes leer y editar en todas:\n{}", names.join("\n")));
        }
        // Las herramientas para delegar en otros agentes (`atic-mcp --delegate`), con quién es
        // esta conversación.
        let delegate_mcp = delegate::mcp_servers(key, chat.delegation.as_ref()).filter(|_| !reviewer);
        if let Some(session) = &chat.session_id {
            params["resume"] = json!(session);
        } else if let Some((session, at)) = &chat.fork {
            // Una rama del Rewind: sigue desde ese mensaje en una sesión nueva.
            params["resume"] = json!(session);
            params["resumeSessionAt"] = json!(at);
            params["forkSession"] = json!(true);
        }
        self.configs.get(chat.workspace).start_params(&mut params);
        // Con el modelo y el esfuerzo de esta conversación, no los del espacio.
        for (field, want) in [("model", &chat.want_model), ("effort", &chat.want_effort)] {
            match want.as_deref() {
                Some("") => {
                    if let Some(params) = params.as_object_mut() {
                        params.remove(field);
                    }
                }
                Some(value) => params[field] = json!(value),
                None => {}
            }
        }
        // Un subagente de Claude no tiene más permisos que su padre (`delegate::capped_mode`).
        if let Some(mode) = chat.delegation.as_ref().and_then(|d| d.permission_mode.as_ref()) {
            params["permissionMode"] = json!(mode);
        }
        // «Permitir todo» de esta conversación sigue valiendo si su sesión se reabre.
        if permissions::allows_all(key) {
            params["permissionMode"] = json!("bypassPermissions");
        }
        if let Some((servers, _)) = &delegate_mcp {
            delegate::add_claude_mcp(&mut params, servers);
            system.push(delegate::DELEGATION_GUIDE.to_string());
        }
        if let Some(prompt) = delegate::join_prompts(&system) {
            params["appendSystemPrompt"] = json!(prompt);
        }
        // ACP no tiene prompt de sistema: lo que necesita saber (cómo delegar, qué carpetas
        // tiene el proyecto) va delante del primer mensaje de una sesión nueva.
        let guide = (chat.acp.is_some() && chat.acp_session.is_none())
            .then(|| delegate::acp_instructions(delegate_mcp.is_some(), if isolated { &[] } else { &names }))
            .flatten();
        let project_dirs = params.get("additionalDirectories").cloned();
        // Un agente ACP solo necesita la carpeta, cuál es y su sesión anterior.
        if let Some(cli) = chat.acp {
            let resume = chat.acp_session.clone();
            // Una conversación nueva (no un subagente) parte sin preguntar si el usuario lo
            // pidió; sin un modo así en el agente, Atic contesta «sí» a cada permiso.
            if self.configs.bypass_by_default && chat.acp_session.is_none() && chat.delegation.is_none() && !chat.relay {
                let modes = if chat.acp_cfg.is_empty() { self.acp_drafts.get(cli).map(|d| &d.modes) } else { Some(&chat.acp_cfg.modes) };
                let offered: Vec<&str> = modes.into_iter().flatten().map(|(id, _, _)| id.as_str()).collect();
                if config::acp_bypass_mode(cli, &offered).is_none() {
                    permissions::mark_allow_all(key);
                }
            }
            // Lo elegido (en la conversación o, antes del primer mensaje, en el borrador).
            // Al retomar una sesión manda lo que ella traía: el borrador del próximo chat la pisaba.
            let wanted = if !chat.acp_cfg.is_empty() {
                Some(chat.acp_cfg.wanted())
            } else if chat.acp_session.is_some() {
                None
            } else {
                self.acp_drafts.get(cli).map(|d| d.wanted())
            };
            params = json!({ "key": key, "cwd": chat.cwd, "agent": cli, "createCwd": chat.workspace == LOOSE, "want": wanted });
            if let Some(resume) = resume {
                params["resume"] = json!(resume);
            }
            if let Some((_, servers)) = &delegate_mcp {
                params["mcpServers"] = servers.clone();
            }
            if let Some(dirs) = project_dirs {
                params["additionalDirectories"] = dirs;
            }
        }
        // El entorno preparado del worktree del hijo (`.atic/worktree.json`, `CARGO_TARGET_DIR`
        // compartido): llega al proceso del agente, sea Claude o ACP.
        let mut worktree_env = delegate::worktree_session_env(chat.delegation.as_ref());
        // Al agente ACP, además, quién es esta conversación: un `atic-mcp` de su configuración
        // global (Antigravity le da prioridad sobre el de la sesión) se identifica con eso.
        if chat.acp.is_some() {
            if let Some(vars) = worktree_env.as_object_mut() {
                for (name, value) in delegate::caller_env(key, chat.delegation.as_ref()) {
                    vars.insert(name, Value::String(value));
                }
            }
        }
        if worktree_env.as_object().is_some_and(|vars| !vars.is_empty()) {
            params["env"] = worktree_env;
        }
        // La cuenta del chat (fase A: `Chat::account`, proyecto o predeterminada):
        // su env se junta con el del worktree, sin pisarlo.
        if let Some(chat) = self.chats.iter().find(|c| c.key == key) {
            let provider = accounts::AccountProvider::from_cli(chat.acp);
            let scoped = self.configs.get(chat.workspace);
            let project = scoped.accounts.get(provider.id()).map(String::as_str).map(str::to_string);
            let env = accounts::env_for_chat(provider, chat.account.as_deref(), project.as_deref(), &self.configs.accounts);
            if !env.is_empty() {
                let mut merged: Vec<(String, String)> = params
                    .get("env")
                    .and_then(|v| v.as_object())
                    .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
                    .unwrap_or_default();
                merged = accounts::merge_env_vec(merged, &env);
                params["env"] = serde_json::Value::Object(merged.into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect());
            }
        }
        // Claude va en el proceso del agente, que sobrevive a la pill: pudo arrancar antes
        // de que se instalaran Node o Claude Code. Lo resuelto al abrir el chat vale ahora
        // (el sidecar lo aplica con `setPath` en `start`).
        if chat.acp.is_none() {
            // «Traer aquí»: se le quita al otro Atic aunque esté trabajando.
            if self.elsewhere.get_mut(key).is_some_and(elsewhere::Elsewhere::claim_take_over) {
                params["takeOver"] = json!(true);
            }
            if let Some(path) = atic_agents::exe::refresh_path().map(|p| p.to_string_lossy().into_owned()) {
                params["path"] = json!(path);
            }
            if let Some(claude) = sidecar::claude_path().map(|p| p.to_string_lossy().into_owned()) {
                params["claude"] = json!(claude);
            }
        }
        if reviewer {
            self.restrict_reviewer(key, &mut params);
        }
        let text = |field: &str| params.get(field).and_then(Value::as_str).unwrap_or_default().to_string();
        let started = Applied { model: text("model"), effort: text("effort") };
        let key = key.to_string();
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.live = true;
            chat.starting = true;
            chat.applied = None;
            chat.guide_pending = guide;
        }
        let open_agent = self.chats.iter().find(|c| c.key == key).and_then(|chat| chat.acp);
        self.request("start", params, cx, move |view, reply, cx| {
            let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) else {
                return;
            };
            match reply {
                Ok(reply) => {
                    // Una sesión que seguía abierta no vuelve a mandar `meta`.
                    if reply.get("reused").and_then(Value::as_bool).unwrap_or(false) {
                        chat.starting = false;
                    }
                    if chat.acp.is_some() {
                        chat.acp_session = reply.get("sessionId").and_then(Value::as_str).map(str::to_string).or(chat.acp_session.take());
                    }
                    // La sesión (Claude o ACP) queda anotada con su cuenta.
                    if let Some(session) = chat.listed_session().map(str::to_string) {
                        let account = chat.account.clone();
                        view.configs.set_session_account(&session, account.as_deref());
                        view.holdings.forget(&session);
                    }
                    // OpenCode, Cursor y Grok no tienen cómo listar sus conversaciones: las anota Atic.
                    if let (Some(cli), Some(session)) = (chat.acp.filter(|cli| *cli != "codex"), chat.acp_session.as_deref()) {
                        acp_sessions::record(session, cli, &chat.cwd, &chat.title);
                    }
                    chat.applied = Some(started);
                    // Si se eligió otro modelo mientras abría, se le aplica ahora.
                    view.sync_chat_settings(&key, cx);
                    // La sesión nueva ya se sabe: la cadena del traspaso se guarda
                    // bajo ella (además del tag) para rehidratarla al reabrir.
                    let _ = view.note_transfer_session(&key);
                    // Un subagente ACP recién tiene sesión: queda anotado bajo su madre.
                    view.note_delegation(&key);
                    view.note_subagents();
                    view.note_subagents();
                    // Ya es de este Atic.
                    if !view.elsewhere.get(&key).is_some_and(elsewhere::Elsewhere::holding) {
                        view.elsewhere.remove(&key);
                    }
                    // La sesión abrió: su sesión vale y se olvida lo anotado.
                    view.clear_provider_note(open_agent);
                }
                // Trabaja en otro Atic: sin tarjeta de fallo y con la cola intacta.
                Err(error) if sidecar::is_elsewhere(&error) => view.blocked_elsewhere(&key, None, cx),
                Err(error) => {
                    chat.live = false;
                    chat.busy = false;
                    chat.starting = false;
                    // Sin sesión todavía, el próximo intento vuelve a elegir la cuenta: quien
                    // cambió la predeterminada por un «sin sesión» no queda pegado a la vieja.
                    if chat.listed_session().is_none() {
                        chat.account = account_before;
                    }
                    // Una tarjeta con el paso siguiente, no el texto crudo: el
                    // turno que la esperaba falla con la misma causa y se fusiona.
                    let agent = chat.acp;
                    let retry = chat.last_user_text();
                    chat.push_provider_failure(provider_error::ProviderFailureCard::new(agent, &error, retry));
                    chat.discard_queued();
                    // Si el agente pidió entrar, queda anotado para los selectores.
                    view.record_provider_note(agent, provider_error::classify_provider_error(agent, &error));
                }
            }
        });
    }

    fn send(&mut self, _: &Send, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(false, window, cx);
    }

    /// ⌘W / Ctrl+W: cierra la consola con el foco o, si no, la pestaña de archivo o de
    /// diff a la vista en el panel derecho (con cambios sin guardar, pregunta). Archivos y
    /// Cambios no se cierran: sin nada que cerrar, la tecla sigue su camino.
    fn close_tab_key(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.terminals.read(cx).focused_tab(window, cx) {
            self.close_panel_tab(panel::Key::Term(id), window, cx);
            return;
        }
        match self.shown_panel_key(cx).filter(panel::Key::closable) {
            Some(key) => self.close_panel_tab(key, window, cx),
            None => cx.propagate(),
        }
    }

    /// Tab con la caja vacía: escribe en ella lo que el agente sugirió como siguiente
    /// mensaje (sin enviarlo). Sin sugerencia, Tab hace lo de siempre.
    fn accept_suggestion(&mut self, _: &AcceptSuggestion, _: &mut Window, cx: &mut Context<Self>) {
        let suggestion = self.active_chat().and_then(|chat| chat.suggestion.clone());
        let Some(suggestion) = suggestion.filter(|_| self.composer.read(cx).text().is_empty()) else {
            cx.propagate();
            return;
        };
        if let Some(key) = self.active.clone() {
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.suggestion = None;
            }
        }
        self.composer.update(cx, |area, cx| area.set_text(&suggestion, cx));
        cx.notify();
    }

    /// El envío alterno (Alt+Enter): con un turno en curso hace lo contrario del ajuste,
    /// dirigir si lo normal es encolar y encolar si lo normal es dirigir.
    fn send_alt(&mut self, _: &SendAlt, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(true, window, cx);
    }

    /// El mensaje que hay en la caja, armado como se envía (texto, nota del editor, archivos,
    /// pegados e imágenes); `None` si no hay nada escrito ni adjunto.
    #[allow(clippy::type_complexity)]
    fn compose_draft(&mut self, cx: &mut Context<Self>) -> Option<(String, Vec<Value>, Vec<std::sync::Arc<gpui::Image>>)> {
        let typed = self.composer.read(cx).text().trim().to_string();
        if typed.is_empty() && self.attachments.is_empty() {
            return None;
        }
        // En un chat suelto los adjuntos van con su ruta completa.
        let roots = match self.active_chat() {
            Some(chat) if chat.workspace == LOOSE => Vec::new(),
            chat => chat
                .and_then(|c| self.workspaces.get(c.workspace))
                .or_else(|| self.workspaces.active())
                .map(|w| w.folders.clone())
                .unwrap_or_default(),
        };
        let mut images = Vec::new();
        let mut thumbs = Vec::new();
        let mut files = Vec::new();
        let mut pasted = Vec::new();
        let mut saved = Vec::new();
        let mut quotes: Vec<String> = Vec::new();
        // Los pegados largos, como archivos en la carpeta de esta conversación.
        let folder = self
            .active_chat()
            .map(|chat| chat.session_id.clone().unwrap_or_else(|| chat.key.clone()))
            .unwrap_or_else(|| "nuevo".into());
        let stamp = pasted_stamp();
        for attachment in &self.attachments {
            match attachment {
                Attachment::Image { media_type, data, image, .. } => {
                    images.push(json!({ "mediaType": media_type, "data": data }));
                    thumbs.push(image.clone());
                }
                Attachment::File(path) => files.push(relative_to(path, &roots)),
                Attachment::Quote(text) => quotes.push(thread_list::quote_of(text).unwrap_or_default()),
                Attachment::Pasted { text, lines } => {
                    match save_long_paste(&folder, &stamp, saved.len() + 1, text) {
                        Some(path) => saved.push((path.display().to_string(), *lines)),
                        None => {
                            tracing::warn!("atic code: no se pudo guardar un pegado largo; va dentro del mensaje");
                            pasted.push(text.clone());
                        }
                    }
                }
            }
        }
        let known = self.known_models();
        let note = self
            .editor_context(cx)
            .and_then(|ctx| editor::context_note(&typed, &relative_to(&ctx.path, &roots), ctx.lines, &known));
        let text = compose_message_with(&typed, note.as_deref(), &files, !images.is_empty() && saved.is_empty(), &pasted);
        let text = with_quotes(&quotes, text);
        let text = with_pasted_refs(text, &saved);
        self.prompt_nav = None;
        Some((text, images, thumbs))
    }

    fn submit(&mut self, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Sin proveedor listo la caja está deshabilitada: se explica en vez de mandar.
        if Self::composer_blocked_reason(self.no_provider_ready(cx)).is_some() {
            self.show_toast(crate::i18n::t("pill.code.view.connectToWrite"), cx);
            return;
        }
        let Some((text, images, thumbs)) = self.compose_draft(cx) else {
            // Con la caja vacía, Enter responde la solicitud de permiso pendiente.
            self.permission_keypress(permissions::PermKey::Enter, permissions::PermAt::Composer, None, cx);
            return;
        };
        // Con un turno en curso, el mensaje queda en la cola del sidecar y se
        // responde al terminar (como en la referencia).
        // La animación de despegue del botón de enviar.
        self.sends += 1;
        let key = match self.active.clone() {
            Some(key) => key,
            None => {
                // Sin conversación a la vista se crea en el proyecto activo o, sin proyecto,
                // en un chat suelto: el inicio siempre deja escribir.
                if let Some(workspace) = self.workspaces.active() {
                    let Some(cwd) = workspace.main().cloned() else {
                        return;
                    };
                    let workspace = workspace.id;
                    let key = self.new_key();
                    let mut chat = Chat::new(key.clone(), workspace, cwd);
                    chat.acp = self.next_agent;
                    chat.account = self.new_chat_account();
                    if let Some(draft) = self.next_agent.and_then(|cli| self.acp_drafts.get(cli)) {
                        chat.acp_cfg = draft.clone();
                    }
                    self.chats.push(chat);
                    self.active = Some(key.clone());
                    self.shelf.adopt(&key);
                    key
                } else {
                    if let Some(chat) = self.chats.iter().find(|c| c.workspace == LOOSE && c.items.is_empty() && c.session_id.is_none()) {
                        chat.key.clone()
                    } else {
                        let Some(dir) = loose_dir() else {
                            return;
                        };
                        let key = self.new_key();
                        let mut chat = Chat::new(key.clone(), LOOSE, dir);
                        chat.acp = self.next_agent;
                        chat.account = self.new_chat_account();
                        if let Some(draft) = self.next_agent.and_then(|cli| self.acp_drafts.get(cli)) {
                            chat.acp_cfg = draft.clone();
                        }
                        self.chats.push(chat);
                        self.active = Some(key.clone());
                        self.shelf.adopt(&key);
                        key
                    }
                }
            }
        };
        // Con un turno en curso, el mensaje queda en la cola local y sale solo al
        // terminar, sin pisar lo que Claude está haciendo; su chip ofrece «Enviar
        // ahora» (interrumpe), «Dirigir» o quitarlo. Con el ajuste «Dirigir» (o Alt+Enter),
        // va directo al turno en curso, sin detenerlo. En Codex entra con `turn/steer`
        // (su burbuja llega con el eco); si no entra, cae a la cola sin perderse.
        let busy = self.chats.iter().any(|c| c.key == key && c.busy);
        if busy {
            let mode = self.chats.iter().find(|c| c.key == key).map_or(chat::SteerMode::None, |chat| {
                let wants = self.configs.get(chat.workspace).follow_up_steer != alternate;
                if wants {
                    chat.steer_mode(self.acp.codex_turn(&chat.key).is_some())
                } else {
                    chat::SteerMode::None
                }
            });
            match mode {
                chat::SteerMode::Native if self.chats.iter().any(|c| c.key == key && c.acp == Some("codex")) => {
                    self.dispatch_steer(key, text, images, thumbs, cx);
                }
                chat::SteerMode::Native => self.dispatch_message(key, text, images, thumbs, cx),
                chat::SteerMode::CancelResend => {
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                        chat.cancel_and_resend(text, images, thumbs);
                    }
                    self.fire("interrupt", json!({ "key": key }), cx);
                }
                chat::SteerMode::None => {
                    if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                        chat.enqueue(text, images, thumbs);
                    }
                }
            }
        } else {
            self.dispatch_message(key, text, images, thumbs, cx);
        }
        self.attachments.clear();
        self.composer.update(cx, |area, cx| area.set_text("", cx));
        // Lo enviado ya no es borrador, ni en disco.
        self.save_drafts(cx);
        self.close_mention(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// «Enviar a varios modelos»: el mensaje de la caja abre una conversación nueva por cada
    /// modelo elegido, todas en la carpeta de ahora, y cada una responde por su lado. No
    /// toca la conversación que se está viendo.
    pub(super) fn send_multi(&mut self, cx: &mut Context<Self>) {
        let models: Vec<String> = self.models.iter().filter(|(id, _)| self.multi_pick.contains(id)).map(|(id, _)| id.clone()).collect();
        if models.len() < 2 {
            self.show_toast(crate::i18n::t("pill.code.multi.pickTwo"), cx);
            return;
        }
        let place = match self.active_chat() {
            Some(chat) => Some((chat.workspace, chat.cwd.clone())),
            None => self.workspaces.active().and_then(|w| w.main().cloned().map(|cwd| (w.id, cwd))),
        };
        let Some((workspace, cwd)) = place else {
            return;
        };
        let Some((text, images, thumbs)) = self.compose_draft(cx) else {
            self.show_toast(crate::i18n::t("pill.code.multi.empty"), cx);
            return;
        };
        self.close_menus(cx);
        for id in &models {
            let key = self.new_key();
            let mut chat = Chat::new(key.clone(), workspace, cwd.clone());
            chat.account = self.new_chat_account();
            // El modelo vacío es el predeterminado: no se fija.
            chat.want_model = (!id.is_empty()).then(|| id.clone());
            self.chats.push(chat);
            self.dispatch_message(key, text.clone(), images.clone(), thumbs.clone(), cx);
        }
        self.attachments.clear();
        self.composer.update(cx, |area, cx| area.set_text("", cx));
        self.save_drafts(cx);
        self.multi_pick.clear();
        self.show_toast(tf("pill.code.multi.sent", &[("n", &models.len())]), cx);
        cx.notify();
    }

    /// Manda un mensaje ya armado: la marca de modelo, la sesión, la burbuja local
    /// y el pedido al sidecar. Lo usan «enviar» y la cola al despacharse.
    fn dispatch_message(&mut self, key: String, text: String, images: Vec<Value>, thumbs: Vec<std::sync::Arc<gpui::Image>>, cx: &mut Context<Self>) {
        // `/clear` con un agente ACP lo hace Atic (Claude Code lo hace solo): se cierra su
        // sesión, que queda en la lista, y el próximo mensaje abre una nueva.
        if self.chats.iter().any(|c| c.key == key && c.acp.is_some()) && chat::starts_new_session(&text) {
            self.fire("close", json!({ "key": key }), cx);
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.clear_acp();
            }
            if let Some(workspace) = self.chats.iter().find(|c| c.key == key).map(|c| c.workspace) {
                self.load_history_for(workspace, cx);
            }
            cx.notify();
            return;
        }
        // Si se cambió de modelo desde el último mensaje, la marca queda en la conversación.
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            let config = self.configs.get(chat.workspace);
            chat.note_turn_model(&self.models, &config);
        }
        self.ensure_live(&key, cx);
        let mut guide: Option<String> = None;
        // El contexto traspasado pendiente viaja oculto pegado a este mensaje:
        // la burbuja muestra solo lo escrito y el eco lo confirma sin duplicar.
        // Se toma una sola vez (`take_pending_transfer`).
        let mut pending: Option<String> = None;
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            pending = chat.take_pending_transfer();
            chat.push_user(&text, thumbs);
            chat.used_at = std::time::Instant::now();
            // Hay actividad nueva: si vuelve a quedar inactiva, puede compactarse otra vez.
            chat.idle_compacted = false;
            guide = chat.guide_pending.take().filter(|_| chat.acp.is_some());
            // Su última actividad, para el orden de la lista.
            if let (Some(cli), Some(session)) = (chat.acp.filter(|cli| *cli != "codex"), chat.acp_session.as_deref()) {
                acp_sessions::record(session, cli, &chat.cwd, &chat.title);
            }
        }
        // El primer mensaje tras `/clear` le da título a la sesión nueva: se guarda en su
        // archivo, que traía el de la conversación anterior.
        let rename = self.chats.iter_mut().find(|c| c.key == key).and_then(|chat| chat.take_rename().map(|r| (chat.workspace, r)));
        if let Some((workspace, (session_id, title))) = rename {
            if let Some(dir) = self.workspace_dir(workspace) {
                let config_dir = self.config_dir_for_key(&key);
                self.request("renameSession", json!({ "sessionId": session_id, "title": title, "dir": dir, "configDir": config_dir }), cx, move |view, _, cx| {
                    view.load_history_for(workspace, cx);
                });
            }
        }
        // La burbuja muestra lo escrito; al agente le llega delante el contexto
        // traspasado (oculto) y al ACP además las instrucciones de delegación.
        let had_pending = pending.as_ref().is_some_and(|hidden| !hidden.trim().is_empty());
        let mut text = match pending {
            Some(hidden) if !hidden.trim().is_empty() => transfer::wrap_hidden(&hidden, &text),
            _ => text,
        };
        if let Some(guide) = &guide {
            text = delegate::with_instructions(guide, &text);
        }
        if had_pending {
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.transfer_armed = true;
            }
            self.sync_tag(&key);
        }
        // Escribirle a una conversación «hecha» la devuelve a las activas.
        let session = self.chats.iter().find(|c| c.key == key).and_then(|c| c.session_id.clone());
        if let Some(session) = session {
            self.marks.unsettle(&session);
        }
        self.limit_live(cx);
        let mut params = json!({ "key": key, "text": text, "images": images });
        // Las carpetas donde buscar los archivos que nombra con @ (van al agente ACP como enlaces).
        if let Some(chat) = self.chats.iter().find(|c| c.key == key && c.acp.is_some()) {
            // Un hijo aislado solo ve su worktree: el padre no le suma sus carpetas.
            let isolated = chat.delegation.as_ref().is_some_and(|d| d.worktree.is_some());
            let mut roots = vec![chat.cwd.clone()];
            if !isolated && chat.workspace != LOOSE {
                roots.extend(self.workspaces.get(chat.workspace).map(|w| w.folders.clone()).unwrap_or_default());
            }
            params["roots"] = json!(roots);
        }
        // Con mensajes esperando a otro Atic, este se suma y salen todos en orden.
        match self.elsewhere.get_mut(&key).filter(|state| state.holding()) {
            Some(state) => {
                state.block(Some(params));
                self.retry_elsewhere(&key, false, cx);
            }
            None => self.request_send(key.clone(), params, cx),
        }
        self.scroll_to_end(&key);
    }

    /// El `send` de un mensaje ya armado y qué hacer si no entra.
    fn request_send(&mut self, key: String, params: Value, cx: &mut Context<Self>) {
        // Por si trabaja en otro Atic (solo las de Claude): no se pierde, espera.
        let sent = self.chats.iter().any(|c| c.key == key && c.acp.is_none()).then(|| params.clone());
        self.request("send", params, cx, move |view, reply, cx| {
            let Err(error) = reply else {
                return;
            };
            if sidecar::is_elsewhere(&error) {
                view.blocked_elsewhere(&key, sent, cx);
                return;
            }
            if view.retry_transfer_if_too_large(&key, &error, cx) {
                return;
            }
            if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                chat.busy = false;
                // Si la apertura ya dejó su tarjeta, esta se fusiona con ella.
                let agent = chat.acp;
                let retry = chat.last_user_text();
                chat.push_provider_failure(provider_error::ProviderFailureCard::new(agent, &error, retry));
                if chat.listed_session().is_none() {
                    chat.rearm_handoff();
                }
                // Si el agente pidió entrar, queda anotado para los selectores.
                view.record_provider_note(agent, provider_error::classify_provider_error(agent, &error));
            }
        });
    }

    /// «Dirigir» a Codex en pleno turno: el mensaje va con `turn/steer` al turno en
    /// curso (su burbuja llega con el eco del agente, como en Claude); si no entra,
    /// cae a la cola sin perderse. Sin turno conocido, sale como cualquier mensaje.
    fn dispatch_steer(&mut self, key: String, text: String, images: Vec<Value>, thumbs: Vec<std::sync::Arc<gpui::Image>>, cx: &mut Context<Self>) {
        // `/clear` con un agente ACP lo hace Atic, también en pleno turno.
        if chat::starts_new_session(&text) {
            return self.dispatch_message(key, text, images, thumbs, cx);
        }
        let params = json!({ "key": key, "text": text, "images": images });
        let failed_key = key.clone();
        self.request("steer", params, cx, move |view, reply, _| {
            // Sin sesión ya no hay a dónde dirigirlo: a la cola, sin perderse.
            if reply.is_err() {
                if text.trim().is_empty() && images.is_empty() {
                    return;
                }
                if let Some(chat) = view.chats.iter_mut().find(|c| c.key == failed_key) {
                    chat.enqueue(text, images, thumbs);
                }
            }
        });
        self.scroll_to_end(&key);
    }

    /// Lo que no entró al turno de Codex con `turn/steer`: a la cola si el turno
    /// sigue (sale solo al terminar) o ya si terminó. El turno no dirigible
    /// (una revisión) se avisa.
    fn on_steer_failed(&mut self, key: &str, data: &Value, cx: &mut Context<Self>) {
        let text = data.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
        let images: Vec<Value> = data.get("images").and_then(Value::as_array).cloned().unwrap_or_default();
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        let busy = self.chats.iter().any(|c| c.key == key && c.busy);
        if busy {
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.enqueue(text, images, Vec::new());
                if data.get("notSteerable").and_then(Value::as_bool) == Some(true) {
                    chat.notice(crate::i18n::t("pill.code.chat.notSteerable"), true);
                }
            }
        } else {
            self.dispatch_message(key.to_string(), text, images, Vec::new(), cx);
        }
    }

    /// Manda el contexto traspasado solo, sin burbuja de usuario: el hilo
    /// muestra el separador y la respuesta que llegue. Como `dispatch_message`
    /// pero sin `push_user` (el eco del contexto se descarta en `Chat::user`).
    fn dispatch_hidden(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(hidden) = self.chats.iter_mut().find(|c| c.key == key).and_then(|chat| chat.take_pending_transfer()) else {
            return;
        };
        if hidden.trim().is_empty() {
            return;
        }
        self.send_hidden(key, hidden, false, cx);
    }

    /// `hidden` solo, sin burbuja: el contexto traspasado o, con `summary`, el pedido del
    /// resumen de un relevo (que no se reintenta más chico ni deja tarjeta de reintento).
    fn send_hidden(&mut self, key: String, hidden: String, summary: bool, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            let config = self.configs.get(chat.workspace);
            chat.note_turn_model(&self.models, &config);
        }
        self.ensure_live(&key, cx);
        let guide = self.chats.iter_mut().find(|c| c.key == key).map(|chat| {
            chat.used_at = std::time::Instant::now();
            chat.idle_compacted = false;
            chat.suggestion = None;
            chat.busy = true;
            chat.auto_turn = false;
            chat.transfer_armed = !summary;
            chat.guide_pending.take().filter(|_| chat.acp.is_some())
        }).flatten();
        let mut text = transfer::wrap_hidden(&hidden, "");
        if let Some(guide) = &guide {
            text = delegate::with_instructions(guide, &text);
        }
        self.limit_live(cx);
        let mut params = json!({ "key": key, "text": text, "images": Vec::<Value>::new() });
        // Las carpetas donde buscar los archivos que nombra con @ (como al enviar).
        if let Some(chat) = self.chats.iter().find(|c| c.key == key && c.acp.is_some()) {
            let isolated = chat.delegation.as_ref().is_some_and(|d| d.worktree.is_some());
            let mut roots = vec![chat.cwd.clone()];
            if !isolated && chat.workspace != LOOSE {
                roots.extend(self.workspaces.get(chat.workspace).map(|w| w.folders.clone()).unwrap_or_default());
            }
            params["roots"] = json!(roots);
        }
        if !summary {
            self.request_send(key.clone(), params, cx);
        } else {
            let failed_key = key.clone();
            self.request("send", params, cx, move |view, reply, cx| {
                if let Err(error) = reply {
                    // Trabaja en otro Atic: el pedido no se guarda, que al releer el hilo se
                    // pierde su marca y el resumen quedaría mal.
                    if sidecar::is_elsewhere(&error) {
                        if let Some(chat) = view.chats.iter_mut().find(|c| c.key == failed_key) {
                            chat.handoff = None;
                        }
                        view.blocked_elsewhere(&failed_key, None, cx);
                        return;
                    }
                    if view.retry_transfer_if_too_large(&failed_key, &error, cx) {
                        return;
                    }
                    if let Some(chat) = view.chats.iter_mut().find(|c| c.key == failed_key) {
                        chat.busy = false;
                        let agent = chat.acp;
                        chat.lose_handoff();
                        chat.notice(error.clone(), true);
                        view.record_provider_note(agent, provider_error::classify_provider_error(agent, &error));
                    }
                }
            });
        }
        self.scroll_to_end(&key);
        self.sync_tag(&key);
        cx.notify();
    }

    /// Reenvía un texto ya armado, sin burbuja nueva: lo usa el reintento del
    /// traspaso (el contexto más chico pegado al mismo mensaje). Como la cola
    /// de `dispatch_message` pero sin `push_user` ni título.
    fn resend_text_only(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        self.ensure_live(&key, cx);
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.used_at = std::time::Instant::now();
            chat.idle_compacted = false;
            chat.busy = true;
            chat.auto_turn = false;
        }
        self.limit_live(cx);
        let mut params = json!({ "key": key, "text": text, "images": Vec::<Value>::new() });
        if let Some(chat) = self.chats.iter().find(|c| c.key == key && c.acp.is_some()) {
            let isolated = chat.delegation.as_ref().is_some_and(|d| d.worktree.is_some());
            let mut roots = vec![chat.cwd.clone()];
            if !isolated && chat.workspace != LOOSE {
                roots.extend(self.workspaces.get(chat.workspace).map(|w| w.folders.clone()).unwrap_or_default());
            }
            params["roots"] = json!(roots);
        }
        self.request_send(key.clone(), params, cx);
        self.scroll_to_end(&key);
    }

    /// El destino rechazó el envío por tamaño y llevaba contexto traspasado:
    /// rearma el paquete con la mitad de presupuesto y lo reenvía (sin burbuja
    /// nueva), hasta `MAX_TRANSFER_TRIES` veces. `true` si reintentó (el turno
    /// sigue en curso, sin tarjeta de fallo).
    fn retry_transfer_if_too_large(&mut self, key: &str, error: &str, cx: &mut Context<Self>) -> bool {
        if !migrate::is_too_large_error(error) {
            return false;
        }
        let Some(at) = self.chats.iter().position(|c| c.key == key) else {
            return false;
        };
        if !self.chats[at].transfer_armed {
            return false;
        }
        let Some(mark_at) = self.chats[at].items.iter().rposition(|i| matches!(i, chat::Item::Transfer(_))) else {
            return false;
        };
        let (from_label, to_label, budget, tries) = match &self.chats[at].items[mark_at] {
            chat::Item::Transfer(mark) if mark.retry_tries < migrate::MAX_TRANSFER_TRIES && mark.retry_budget > 0 => {
                (mark.from_label.clone(), mark.to_label.clone(), mark.retry_budget, mark.retry_tries)
            }
            _ => return false,
        };
        let budget = (budget / 2).max(migrate::MIN_BUDGET_CHARS);
        // El contexto se rearma desde el hilo actual (el separador no cuenta).
        let snapshot = self.chats[at].snapshot_for_transfer(&from_label);
        let package = migrate::build_transfer(&snapshot, &to_label, budget);
        let hidden = format!(
            "{}\n\n{}",
            tf("pill.code.migrate.movedFrom", &[("origen", &from_label)]),
            migrate::render_prompt(&package)
        );
        // ¿Hay burbuja del usuario después del separador? El envío original la
        // llevaba pegada: se reenvía igual, sin duplicarla.
        let user_after = self.chats[at].items[mark_at + 1..].iter().rev().find_map(|item| match item {
            chat::Item::User { text, .. } => Some(text.clone()),
            _ => None,
        });
        let text = match user_after.filter(|text| !text.trim().is_empty()) {
            Some(user) => transfer::wrap_hidden(&hidden, &user),
            None => transfer::wrap_hidden(&hidden, ""),
        };
        if let Some(chat::Item::Transfer(mark)) = self.chats[at].items.get_mut(mark_at) {
            mark.prompt = hidden;
            mark.retry_budget = budget;
            mark.retry_tries = tries + 1;
            mark.sent = true;
        }
        self.chats[at].transfer_armed = true;
        self.sync_tag(key);
        self.show_toast(tf("pill.code.transfer.retried", &[("n", &budget)]), cx);
        self.resend_text_only(key.to_string(), text, cx);
        true
    }

    /// El nombre de una cuenta en palabras, para los chips del separador.
    fn account_display_name(&self, provider: accounts::AccountProvider, id: &str) -> String {
        self.configs.accounts.iter().find(|a| a.provider == provider && a.id == id).map(|a| a.name.clone()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| id.to_string())
    }

    /// Traspasa `key` en el mismo chat: la conversación conserva clave, título
    /// y mensajes a la vista; por dentro se cierra la sesión vieja, cambian
    /// cuenta y agente/modelo y el contexto de `seed` queda pendiente (oculto)
    /// hasta el próximo mensaje. Deja el separador en el punto del cambio y
    /// guarda la cadena para reabrirla. `send_now`: con texto lo manda ya
    /// (pegado al contexto); vacío manda el contexto solo; `None` lo deja
    /// pendiente hasta que el usuario escriba.
    fn transfer_in_place(&mut self, key: &str, dest: TransferDest, seed: Option<TransferSeed>, send_now: Option<String>, cx: &mut Context<Self>) {
        let Some(at) = self.chats.iter().position(|c| c.key == key) else {
            return;
        };
        // Lo necesario de la original, en owned: el préstamo se suelta antes de mutar.
        let prev_session = self.chats[at].listed_session().map(str::to_string);
        if let Some(seed) = seed.filter(|s| !s.prompt.trim().is_empty()) {
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.items.push(chat::Item::Transfer(transfer::TransferMark {
                    from_provider: seed.from_provider,
                    from_label: seed.from_label,
                    to_provider: seed.to_provider,
                    to_label: seed.to_label,
                    turns: seed.turns,
                    prompt: seed.prompt,
                    at_ms: transfer::now_ms(),
                    prev_session: seed.prev_session.clone(),
                    prev_account: seed.prev_account,
                    sent: false,
                    handoff: false,
                    unavailable: false,
                    retry_budget: seed.budget,
                    retry_tries: 0,
                    at: std::time::Instant::now(),
                }));
            }
        }
        // Lo que esperaba a otro Atic era de la sesión vieja (el traspaso lleva el hilo).
        self.elsewhere.remove(key);
        // La sesión vieja se cierra; la próxima abre sin `resume` (sesión nueva).
        if self.chats.iter().any(|c| c.key == key && c.live) {
            self.retire(key, cx);
        }
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.session_id = None;
            chat.acp_session = None;
            chat.starting = false;
            chat.busy = false;
            chat.applied = None;
            chat.sent_model = None;
            chat.sent_effort = None;
            chat.acp = dest.acp;
            chat.acp_cfg = dest.acp_cfg.unwrap_or_default();
            chat.want_model = dest.want_model;
            chat.want_effort = dest.want_effort;
            chat.account = dest.account;
            chat.used_at = std::time::Instant::now();
            if dest.acp.is_none() {
                chat.mark_rename_pending();
            }
        }
        // La cadena se guarda bajo la sesión previa (y bajo la nueva cuando se
        // sepa, en `note_transfer_session`): así se rehidrata al reabrir.
        if let Some(chat) = self.chats.iter().find(|c| c.key == key) {
            let records = chat.transfer_records();
            if !records.is_empty() {
                transfer::save_chain(None, prev_session.as_deref(), &records);
            }
        }
        self.sync_tag(key);
        match send_now {
            Some(text) if !text.trim().is_empty() => self.dispatch_message(key.to_string(), text, Vec::new(), Vec::new(), cx),
            Some(_) => self.dispatch_hidden(key.to_string(), cx),
            None => cx.notify(),
        }
    }

    /// La sesión nueva ya se sabe (al abrir): la cadena del traspaso se guarda
    /// bajo ella para rehidratarla al reabrir, hereda sus marcas/carpeta y el
    /// tag lleva lo mismo. Devuelve `true` si guardó y sincronizó el tag.
    fn note_transfer_session(&mut self, key: &str) -> bool {
        let (session, records, acp, cwd, title) = match self.chats.iter().find(|c| c.key == key) {
            Some(chat) => (
                chat.listed_session().map(str::to_string),
                chat.transfer_records(),
                chat.acp,
                chat.cwd.clone(),
                chat.title.clone(),
            ),
            None => return false,
        };
        if records.is_empty() {
            return false;
        }
        // La anterior de un relevo sigue siendo su propia conversación: no hereda ni pierde nada.
        let prev = records.iter().rev().filter(|r| !r.handoff).filter_map(|r| r.prev_session.clone()).find(|s| !s.is_empty());
        // La primera vez que se ve la sesión de un relevo, va a la carpeta de la anterior.
        let fresh = session.as_deref().filter(|s| !s.is_empty() && transfer::chain_for(s).is_empty());
        let folder = records.iter().rev().find(|r| r.handoff).and_then(|r| r.prev_session.as_deref()).and_then(|s| self.configs.group_of_session(s));
        if let (Some(new_id), Some(folder)) = (fresh, folder) {
            if self.configs.group_of_session(new_id).is_none() {
                self.configs.move_session_to_group(new_id, Some(folder));
            }
        }
        transfer::save_chain(session.as_deref(), prev.as_deref(), &records);
        if let Some(new_id) = session.as_deref().filter(|s| !s.is_empty()) {
            if let Some(prev_id) = prev.as_deref().filter(|s| *s != new_id) {
                self.marks.carry_over(prev_id, new_id);
                if self.configs.group_of_session(new_id).is_none() {
                    if let Some(folder) = self.configs.group_of_session(prev_id) {
                        self.configs.move_session_to_group(new_id, Some(folder));
                    }
                }
            }
            if acp == Some("codex") && !chat::is_default_title(&title) {
                acp_sessions::rename(new_id, "codex", &cwd, &title);
            }
        }
        self.sync_tag(key);
        true
    }

    // --- Migrar a otro proveedor/modelo (paso 4) -------------------------------
    //
    // Traspasa en el MISMO chat (`transfer_in_place`): la conversación sigue
    // con su clave y sus mensajes a la vista; por dentro cambian la sesión y
    // el destino, y el contexto reconstruido viaja oculto (se manda al
    // confirmar). La vista (paso posterior) llama a este API.

    /// Lo que impide migrar la conversación `key` ahora (puro/barato: para
    /// habilitar o no el botón). `SameTarget` lo suma `migrate_chat`.
    pub(super) fn migrate_blockers(&self, key: &str) -> Vec<migrate::MigrateBlock> {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return vec![migrate::MigrateBlock::NoMessages];
        };
        chat.migrate_blockers(&self.chats)
    }

    /// El motivo de un bloqueo, en el idioma de la app.
    pub(super) fn migrate_block_reason(block: &migrate::MigrateBlock) -> String {
        crate::i18n::t(block.reason_key()).to_string()
    }

    /// Lo que mostrará la vista previa antes de migrar. `None` si no existe
    /// la conversación.
    pub(super) fn migrate_preview(
        &self,
        key: &str,
        target: &migrate::MigrateTarget,
        mode: migrate::TransferMode,
    ) -> Option<migrate::MigratePreview> {
        let chat = self.chats.iter().find(|c| c.key == key)?;
        let origin_label = self.migrate_origin_label(chat);
        let snapshot = chat.snapshot_for_transfer(&origin_label);
        let package =
            migrate::build_transfer(&snapshot, &self.migrate_target_label(target), migrate::budget_for(&target.agent, &target.model, mode));
        let prompt = migrate::render_prompt(&package);
        let images: usize = snapshot.turns.iter().map(|turn| turn.images).sum();
        Some(migrate::MigratePreview {
            literal_turns: package.recent.len(),
            summarized_turns: snapshot.turns.len().saturating_sub(package.recent.len()),
            files: package.files.len(),
            images_omitted: images,
            // No se sabe qué acepta cada destino: si hay omitidas, «posiblemente».
            images_maybe_unsupported: images > 0,
            chars: prompt.len(),
            prompt,
        })
    }

    /// Migra `key` al destino: valida bloqueos, arma el paquete, crea la
    /// conversación nueva (misma `workspace`/`cwd`, título heredado con
    /// «(migrado)»), encola el contexto como primer mensaje y la arranca sin
    /// `resume`, deja un aviso en la original y la marca como hecha.
    /// Devuelve la key nueva. Con `stop_and_migrate` primero detiene lo que
    /// corre (turno propio e hijos); los permisos pendientes, la falta de
    /// mensajes y el mismo destino siguen bloqueando.
    pub(super) fn migrate_chat(
        &mut self,
        key: &str,
        target: migrate::MigrateTarget,
        mode: migrate::TransferMode,
        stop_and_migrate: bool,
        cx: &mut Context<Self>,
    ) -> Result<String, Vec<migrate::MigrateBlock>> {
        let Some(origin_idx) = self.chats.iter().position(|c| c.key == key) else {
            return Err(Vec::new());
        };
        // Destino desconocido: la vista solo ofrece los conocidos; sin él no se crea nada.
        // Con `CODE_MIGRATE_HANDOFF=1` el destino «demo» crea la conversación sin
        // mandar nada, para revisar el traspaso sin gastar cuota (paso 6).
        let dry_demo = target.agent == "demo" && std::env::var_os("CODE_MIGRATE_HANDOFF").is_some();
        let Some(agent) =
            (if dry_demo { Some(migrate::MigrateAgent::Claude) } else { migrate::migrate_agent(&target.agent) })
        else {
            return Err(Vec::new());
        };
        let mut blockers = self.migrate_blockers(key);
        if self.migrate_is_same_target(&self.chats[origin_idx], &target) {
            blockers.push(migrate::MigrateBlock::SameTarget);
        }
        if stop_and_migrate
            && blockers.iter().any(|b| {
                matches!(b, migrate::MigrateBlock::Busy | migrate::MigrateBlock::Starting | migrate::MigrateBlock::LiveSubagents)
            })
        {
            // Lo mejor sin esperar: el turno propio y los hijos se interrumpen;
            // sus resultados llegan después a la original, que queda intacta.
            self.interrupt_chat(key, cx);
            self.interrupt_children(key, cx);
            blockers.retain(|b| {
                !matches!(b, migrate::MigrateBlock::Busy | migrate::MigrateBlock::Starting | migrate::MigrateBlock::LiveSubagents)
            });
        }
        if !blockers.is_empty() {
            return Err(blockers);
        }
        // Lo necesario de la original, en owned: el préstamo se suelta antes de
        // mutar (el traspaso pide `&mut self`).
        let origin = &self.chats[origin_idx];
        let (origin_acp, origin_account, origin_listed) =
            (origin.acp, origin.account.clone(), origin.listed_session().map(str::to_string));
        let origin_label = self.migrate_origin_label(origin);
        let snapshot = origin.snapshot_for_transfer(&origin_label);
        let (origin_mode, origin_allows_all) = self.migrate_origin_mode(origin);
        let target_label = self.migrate_target_label(&target);
        let target_modes: Vec<(String, String)> = match agent {
            migrate::MigrateAgent::Acp(cli) => self
                .acp_drafts
                .get(cli)
                .map(|draft| draft.modes.iter().map(|(id, name, _)| (id.clone(), name.clone())).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let suggestion =
            migrate::suggest_permission_mode(origin_mode.as_deref(), origin_allows_all, &target.agent, &target_modes);
        let budget = migrate::budget_for(&target.agent, &target.model, mode);
        let package = migrate::build_transfer(&snapshot, &target_label, budget);
        let prompt = format!(
            "{}\n\n{}",
            tf("pill.code.migrate.movedFrom", &[("origen", &origin_label)]),
            migrate::render_prompt(&package)
        );
        // La cuenta solo se hereda con el mismo proveedor: los ids son por proveedor.
        let target_cli: Option<&str> = match agent {
            migrate::MigrateAgent::Claude => None,
            migrate::MigrateAgent::Acp(cli) => Some(cli),
        };
        let mut dest = TransferDest {
            acp: target_cli,
            acp_cfg: None,
            want_model: None,
            want_effort: None,
            account: (origin_acp == target_cli).then(|| origin_account.clone()).flatten(),
        };
        match agent {
            migrate::MigrateAgent::Claude => {
                // En la demo no se pide ningún modelo.
                if !dry_demo {
                    if !target.model.trim().is_empty() {
                        dest.want_model = Some(target.model.clone());
                    }
                    if !target.effort.trim().is_empty() {
                        dest.want_effort = Some(target.effort.clone());
                    }
                }
                // El modo de Claude es por espacio, no por conversación: con el
                // mismo espacio la sugerencia exacta ya rige, y `bypassPermissions`
                // nunca se hereda (queda para que lo confirme la vista).
            }
            migrate::MigrateAgent::Acp(cli) => {
                let mut cfg = self.acp_drafts.get(cli).cloned().unwrap_or_default();
                Self::migrate_apply_acp_model(&mut cfg, &target.model);
                Self::migrate_apply_acp_effort(&mut cfg, &target.effort);
                // El modo explícito de la vista (ya confirmado por el usuario)
                // gana; si no, el equivalente exacto. Lo aproximado o lo que no
                // pregunta queda para que lo confirme la vista después.
                if let Some(explicit) = target.mode.as_deref().filter(|m| !m.trim().is_empty()) {
                    Self::migrate_apply_acp_mode(&mut cfg, explicit);
                } else if suggestion.exact && !suggestion.was_bypass {
                    if let Some(suggested) = suggestion.mode.as_deref() {
                        Self::migrate_apply_acp_mode(&mut cfg, suggested);
                    }
                }
                dest.acp_cfg = Some(cfg);
            }
        }
        let from_provider = origin_acp.unwrap_or("claude").to_string();
        let to_provider = target_cli.unwrap_or("claude").to_string();
        let prev_account = origin_account.as_deref().filter(|id| *id != "default").map(|id| self.account_display_name(accounts::AccountProvider::from_cli(origin_acp), id));
        let seed = TransferSeed {
            from_provider,
            from_label: origin_label,
            to_provider,
            to_label: target_label,
            turns: snapshot.turns.len(),
            prompt,
            budget,
            prev_session: origin_listed,
            prev_account,
        };
        // En el mismo chat: la clave y el título se conservan. En la demo no se
        // manda nada (se revisa el traspaso sin gastar cuota): el contexto queda
        // pendiente hasta el próximo mensaje.
        let send_now = (!dry_demo).then(String::new);
        self.transfer_in_place(key, dest, Some(seed), send_now, cx);
        Ok(key.to_string())
    }

    /// «Claude Opus 4.5», «Codex GPT-5»…: quién responde y con qué modelo.
    fn migrate_origin_label(&self, chat: &Chat) -> String {
        let model = match chat.acp {
            None => {
                let config = self.configs.get(chat.workspace);
                config::model_name(&self.models, &chat.chosen_model(&config))
            }
            Some(_) => chat.acp_cfg.model_label(),
        };
        if model.trim().is_empty() {
            chat.agent_name().to_string()
        } else {
            format!("{} {model}", chat.agent_name())
        }
    }

    /// Sigue en el mismo chat con otra cuenta del mismo proveedor («Seguir con
    /// otra cuenta», fase B2): cierra la sesión, cambia la cuenta y el contexto
    /// viaja oculto (se manda al seguir). `None` si no se puede (avisa con el motivo).
    pub(super) fn continue_with_account(&mut self, key: &str, account: &str, cx: &mut Context<Self>) -> Option<String> {
        let origin_idx = self.chats.iter().position(|c| c.key == key)?;
        if let Some(block) = self.migrate_blockers(key).into_iter().next() {
            self.show_toast(Self::migrate_block_reason(&block), cx);
            return None;
        }
        // Lo necesario de la original, en owned: el préstamo se suelta antes de
        // mutar (el traspaso pide `&mut self`).
        let origin = &self.chats[origin_idx];
        let provider = accounts::AccountProvider::from_cli(origin.acp);
        let same = origin.account.as_deref() == Some(account);
        let known = accounts::account_known(provider, account, &self.configs.accounts);
        let (origin_acp, origin_cfg, origin_want_model, origin_want_effort, origin_agent, origin_listed, origin_account) = (
            origin.acp,
            origin.acp_cfg.clone(),
            origin.want_model.clone(),
            origin.want_effort.clone(),
            origin.agent_name(),
            origin.listed_session().map(str::to_string),
            origin.account.clone(),
        );
        let origin_label = self.migrate_origin_label(&self.chats[origin_idx]);
        let snapshot = self.chats[origin_idx].snapshot_for_transfer(&origin_label);
        let last_user = self.chats[origin_idx].last_user_text();
        if same {
            return None;
        }
        if !known {
            self.show_toast(crate::i18n::t("pill.code.account.unknownAccount"), cx);
            return None;
        }
        let account_name = self.account_display_name(provider, account);
        let dest = TransferDest {
            acp: origin_acp,
            acp_cfg: Some(origin_cfg),
            want_model: origin_want_model,
            want_effort: origin_want_effort,
            account: Some(account.to_string()),
        };
        let target_label = format!("{origin_agent} ({account_name})");
        let budget = migrate::budget_for(origin_acp.unwrap_or("claude"), "", migrate::TransferMode::Summary);
        let prompt = if snapshot.turns.is_empty() {
            match last_user.filter(|t| !t.trim().is_empty()) {
                Some(text) => format!(
                    "{}\n\n{}\n\n{}",
                    tf("pill.code.account.continuedFrom", &[("origen", &origin_label), ("cuenta", &account_name)]),
                    text,
                    tf("pill.code.account.firstMessageNote", &[("titulo", &self.chats[origin_idx].title.clone())])
                ),
                None => String::new(),
            }
        } else {
            let package = migrate::build_transfer(&snapshot, &target_label, budget);
            format!("{}\n\n{}", tf("pill.code.account.continuedFrom", &[("origen", &origin_label), ("cuenta", &account_name)]), migrate::render_prompt(&package))
        };
        // Sin nada que llevar, solo cambia la cuenta y resetea la sesión.
        if prompt.trim().is_empty() {
            self.transfer_in_place(key, dest, None, None, cx);
            return Some(key.to_string());
        }
        let from_provider = origin_acp.unwrap_or("claude").to_string();
        let prev_account = origin_account.as_deref().filter(|id| *id != "default").map(|id| self.account_display_name(provider, id));
        let seed = TransferSeed {
            from_provider: from_provider.clone(),
            from_label: origin_label,
            to_provider: from_provider,
            to_label: target_label,
            turns: snapshot.turns.len(),
            prompt,
            budget,
            prev_session: origin_listed,
            prev_account,
        };
        // Seguir es continuar ahora: el contexto se manda solo, sin burbuja.
        self.transfer_in_place(key, dest, Some(seed), Some(String::new()), cx);
        Some(key.to_string())
    }

    /// El destino en palabras, para el aviso y la cabecera del paquete.
    fn migrate_target_label(&self, target: &migrate::MigrateTarget) -> String {
        let agent = migrate::migrate_agent(&target.agent);
        let name = match agent {
            Some(migrate::MigrateAgent::Claude) => "Claude".to_string(),
            Some(migrate::MigrateAgent::Acp(cli)) => {
                acp::agent(cli).map(|info| info.name.to_string()).unwrap_or_else(|| cli.to_string())
            }
            // Solo existe con `CODE_MIGRATE_HANDOFF=1` (paso 6, revisar sin cuota).
            None if target.agent == "demo" => "Demo".to_string(),
            None => target.agent.clone(),
        };
        if target.model.trim().is_empty() {
            return name;
        }
        let model = match agent {
            Some(migrate::MigrateAgent::Claude) => config::model_name(&self.models, &target.model),
            Some(migrate::MigrateAgent::Acp(cli)) => self
                .acp_drafts
                .get(cli)
                .and_then(|draft| draft.options.iter().find(|o| o.category == "model"))
                .and_then(|o| {
                    o.choices
                        .iter()
                        .find(|c| c.value == target.model || c.name.eq_ignore_ascii_case(&target.model))
                        .map(|c| c.name.clone())
                })
                .unwrap_or_else(|| target.model.clone()),
            None => target.model.clone(),
        };
        format!("{name} {model}")
    }

    /// El modo del origen y si está en «Permitir todo». En Claude es el de la
    /// delegación o el del espacio; en ACP, el de su sesión.
    fn migrate_origin_mode(&self, chat: &Chat) -> (Option<String>, bool) {
        match chat.acp {
            Some(_) => (chat.acp_cfg.mode.clone(), false),
            None => {
                let mode = chat
                    .delegation
                    .as_ref()
                    .and_then(|d| d.permission_mode.clone())
                    .unwrap_or_else(|| self.configs.get(chat.workspace).permission_mode.clone());
                (Some(mode), permissions::allows_all(&chat.key))
            }
        }
    }

    /// El modelo y el esfuerzo efectivos del origen, para `SameTarget`. En
    /// Claude, los elegidos (o los del espacio); en ACP, los de su sesión.
    fn migrate_origin_model_effort(&self, chat: &Chat) -> (String, String) {
        match chat.acp {
            None => {
                let config = self.configs.get(chat.workspace);
                (chat.chosen_model(&config), chat.chosen_effort(&config))
            }
            Some(_) => {
                let at = |category: &str| {
                    chat.acp_cfg
                        .options
                        .iter()
                        .find(|o| o.category == category)
                        .map(|o| o.current.clone())
                        .unwrap_or_default()
                };
                (at("model"), at("thought_level"))
            }
        }
    }

    /// El destino es donde ya está el origen (mismo proveedor, modelo y esfuerzo).
    fn migrate_is_same_target(&self, chat: &Chat, target: &migrate::MigrateTarget) -> bool {
        let origin_cli: Option<&str> = chat.acp;
        let target_cli: Option<&str> = match migrate::migrate_agent(&target.agent) {
            Some(migrate::MigrateAgent::Claude) => None,
            Some(migrate::MigrateAgent::Acp(cli)) => Some(cli),
            None => return false,
        };
        if origin_cli != target_cli {
            return false;
        }
        let (model, effort) = self.migrate_origin_model_effort(chat);
        target.model == model && target.effort == effort
    }

    /// El modo en la configuración ACP, solo si el agente lo ofrece.
    fn migrate_apply_acp_mode(cfg: &mut chat::AcpConfig, mode: &str) {
        if !cfg.modes.iter().any(|(id, _, _)| id == mode) {
            return;
        }
        match cfg.mode_config.clone() {
            Some(id) => cfg.set(&id, mode),
            None => cfg.mode = Some(mode.to_string()),
        }
    }

    /// El modelo elegido en la opción de modelo; si el agente no lo ofrece se
    /// deja el suyo (sin lista, vale igual para pedirlo al abrir la sesión).
    fn migrate_apply_acp_model(cfg: &mut chat::AcpConfig, model: &str) {
        if model.trim().is_empty() {
            return;
        }
        match cfg.options.iter_mut().find(|o| o.category == "model") {
            Some(option) if option.choices.is_empty() => option.current = model.to_string(),
            Some(option) => {
                if let Some(choice) =
                    option.choices.iter().find(|c| c.value == model || c.name.eq_ignore_ascii_case(model))
                {
                    option.current = choice.value.clone();
                }
            }
            None => cfg.options.push(chat::AcpOption {
                id: "model".into(),
                name: "Modelo".into(),
                category: "model".into(),
                current: model.to_string(),
                choices: Vec::new(),
            }),
        }
    }

    /// El esfuerzo en `thought_level`, solo si el agente lo tiene y lo ofrece.
    fn migrate_apply_acp_effort(cfg: &mut chat::AcpConfig, effort: &str) {
        if effort.trim().is_empty() {
            return;
        }
        if let Some(option) = cfg.options.iter_mut().find(|o| o.category == "thought_level") {
            if let Some(choice) =
                option.choices.iter().find(|c| c.value.eq_ignore_ascii_case(effort) || c.name.eq_ignore_ascii_case(effort))
            {
                option.current = choice.value.clone();
            }
        }
    }

    /// Manda el siguiente mensaje en cola de `key`, si el turno ya terminó
    /// (`Chat::next_queued`: tras un «Detener» la cola espera).
    fn flush_queue(&mut self, key: &str, interrupted: bool, cx: &mut Context<Self>) {
        // Un subagente que aún guarda su trabajo: la cola sale al terminar (`deliver_turn`), para
        // que el turno siguiente no escriba dentro de su commit.
        if self.delegate_defers_queue(key, interrupted) {
            return;
        }
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        if let Some(next) = chat.next_queued(interrupted) {
            self.dispatch_message(key.to_string(), next.text, next.images, next.thumbs, cx);
        }
    }

    /// «Reenviar» en el aviso de un mensaje que quedó sin respuesta: sale otra vez, o a la
    /// cola si hay un turno en curso. Solo el texto: las imágenes no se guardan.
    fn resend_unanswered(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        let Some(text) = chat.take_unanswered() else {
            return;
        };
        if chat.busy {
            chat.enqueue(text, Vec::new(), Vec::new());
        } else {
            self.dispatch_message(key.to_string(), text, Vec::new(), Vec::new(), cx);
        }
        cx.notify();
    }

    /// «Reintentar» en la tarjeta de un fallo del proveedor: vuelve a mandar el
    /// mismo mensaje. La tarjeta queda como historial del turno que falló.
    fn retry_provider_failure(&mut self, key: &str, cx: &mut Context<Self>) {
        let text = self.chats.iter().find(|c| c.key == key).and_then(|chat| {
            chat.items
                .iter()
                .rev()
                .find_map(|item| match item {
                    chat::Item::ProviderFailure(card) => card.retry.clone(),
                    _ => None,
                })
                .or_else(|| chat.last_user_text())
        });
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
            return;
        };
        self.dispatch_message(key.to_string(), text, Vec::new(), Vec::new(), cx);
        cx.notify();
    }

    /// El selector de «Elegir otro proveedor» de una tarjeta de fallo: lo abre
    /// o lo cierra. Al abrirse se vuelve a mirar en segundo plano (nunca en
    /// `render`): lo instalado o iniciado fuera aparece sin reiniciar.
    pub(super) fn toggle_failover(&mut self, key: &str, index: usize, cx: &mut Context<Self>) {
        if self.failover_open == Some((key.to_string(), index)) {
            self.failover_open = None;
        } else {
            self.failover_open = Some((key.to_string(), index));
            self.refresh_provider_presence(cx);
        }
        cx.notify();
    }

    /// Seguir con otro proveedor tras un fallo, en el MISMO chat: se cierra la
    /// sesión, cambia el agente y el contexto viaja oculto pegado al mensaje
    /// que falló (que se reenvía). El hilo conserva lo anterior con el
    /// separador del traspaso; la tarjeta de fallo queda como historial.
    fn failover_to(&mut self, provider: config::Provider, from_key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.chats.iter().position(|c| c.key == from_key) else {
            return;
        };
        let origin = &self.chats[at];
        let origin_label = self.migrate_origin_label(origin);
        let snapshot = origin.snapshot_for_transfer(&origin_label);
        let retry = origin.items
            .iter()
            .rev()
            .find_map(|item| match item {
                chat::Item::ProviderFailure(card) => card.retry.clone(),
                _ => None,
            })
            .or_else(|| origin.last_user_text());
        let (origin_acp, origin_listed, origin_account) =
            (origin.acp, origin.listed_session().map(str::to_string), origin.account.clone());
        let cli = provider.cli();
        self.failover_open = None;
        self.close_menus(cx);
        let name = provider_error::provider_label(provider);
        // La cuenta solo se hereda con el mismo proveedor: los ids son por proveedor.
        let dest = TransferDest {
            acp: cli,
            acp_cfg: cli.and_then(|cli| self.acp_drafts.get(cli)).cloned(),
            want_model: None,
            want_effort: None,
            account: (origin_acp == cli).then(|| origin_account.clone()).flatten(),
        };
        let budget = migrate::budget_for(cli.unwrap_or("claude"), "", migrate::TransferMode::Summary);
        let package = migrate::build_transfer(&snapshot, &name, budget);
        let prompt = format!(
            "{}\n\n{}",
            tf("pill.code.migrate.movedFrom", &[("origen", &origin_label)]),
            migrate::render_prompt(&package)
        );
        let from_provider = origin_acp.unwrap_or("claude").to_string();
        let prev_account = origin_account.as_deref().filter(|id| *id != "default").map(|id| self.account_display_name(accounts::AccountProvider::from_cli(origin_acp), id));
        let seed = TransferSeed {
            from_provider: from_provider.clone(),
            from_label: origin_label,
            to_provider: cli.unwrap_or("claude").to_string(),
            to_label: name.to_string(),
            turns: snapshot.turns.len(),
            prompt,
            budget,
            prev_session: origin_listed,
            prev_account,
        };
        self.show_toast(crate::i18n::tf("pill.code.providerError.movedTo", &[("name", &name)]), cx);
        // El reintento sale pegado al contexto (oculto); sin nada que reintentar,
        // el contexto queda pendiente hasta el próximo mensaje.
        let send_now = retry.filter(|text| !text.trim().is_empty()).or(Some(String::new()));
        let key = from_key.to_string();
        self.transfer_in_place(&key.clone(), dest, Some(seed), send_now, cx);
        self.sync_draft(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Abre o cierra el «N en cola» de esa conversación.
    fn toggle_queue(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.queue_open.remove(&key) {
            self.queue_open.insert(key);
        }
        cx.notify();
    }

    /// Quita de la cola el mensaje `id` (la «×» de su chip).
    fn dequeue(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(key) = self.active.clone() else {
            return;
        };
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.remove_queued(id);
        }
        cx.notify();
    }

    /// «Enviar ahora» en un chip de la cola: con el turno en curso lo interrumpe y el
    /// mensaje sale al llegar el resultado; si no hay turno, sale de inmediato.
    fn send_queued_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(key) = self.active.clone() else {
            return;
        };
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        chat.release_dead_turn();
        if chat.busy {
            if chat.live && chat.send_first_after_stop(id) {
                // El resultado se mostrará como «Detenido.», no como un error.
                chat.interrupted = true;
                self.fire("interrupt", json!({ "key": key }), cx);
            }
        } else if let Some(message) = chat.remove_queued(id) {
            self.dispatch_message(key, message.text, message.images, message.thumbs, cx);
        }
        cx.notify();
    }

    /// «Dirigir» en un chip de la cola: el mensaje entra en el turno en curso, sin
    /// detenerlo. Sin turno, sale como cualquier mensaje. En Codex entra con
    /// `turn/steer` (o sale solo al terminar, si ya no entra). Los demás agentes ACP
    /// detienen el turno y lo mandan al llegar el resultado, como «Enviar ahora».
    fn steer_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(key) = self.active.clone() else {
            return;
        };
        let mode = self.chats.iter().find(|c| c.key == key).map_or(chat::SteerMode::None, |chat| chat.steer_mode(self.acp.codex_turn(&key).is_some()));
        if mode == chat::SteerMode::CancelResend {
            self.send_queued_now(id, cx);
            return;
        }
        let removed = self.chats.iter_mut().find(|c| c.key == key).and_then(|chat| chat.remove_queued(id));
        let Some(message) = removed else {
            cx.notify();
            return;
        };
        if mode == chat::SteerMode::Native && self.chats.iter().any(|c| c.key == key && c.acp == Some("codex")) {
            self.dispatch_steer(key, message.text, message.images, message.thumbs, cx);
        } else {
            self.dispatch_message(key, message.text, message.images, message.thumbs, cx);
        }
        cx.notify();
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.active.clone() {
            self.interrupt_chat(&key, cx);
        }
    }

    /// Detiene el turno en curso de esa conversación, y el de sus subagentes que trabajan
    /// (`interrupt_children`). `false` si no había uno.
    pub(crate) fn interrupt_chat(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        // Lo que pidió comprobar con `atic_check` también se corta.
        gate::cancel_check(key);
        // Sin proceso no hay turno que cortar: se suelta, y lo que esperaba en la cola sale.
        if self.chats.iter_mut().find(|c| c.key == key).is_some_and(Chat::release_dead_turn) {
            self.flush_queue(key, false, cx);
            cx.notify();
            return true;
        }
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key && c.live && c.busy) else {
            return false;
        };
        // El resultado se mostrará como «Detenido.», no como un error.
        chat.interrupted = true;
        self.fire("interrupt", json!({ "key": key }), cx);
        self.interrupt_children(key, cx);
        true
    }

    /// Deja cerrar la ventana; si hay archivos sin guardar, pregunta primero. Los agentes
    /// trabajando no lo impiden: siguen en su proceso y vuelven al abrir otra vez.
    fn confirm_close(&mut self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        // El borrador de la caja queda en disco sin esperar al guardado diferido.
        self.save_drafts(cx);
        if self.closing {
            return true;
        }
        if self.tabs_dirty(cx) == 0 {
            return true;
        }
        self.close_confirm = true;
        cx.notify();
        false
    }

    /// Las conversaciones con un turno, un permiso o una tarea en segundo
    /// plano en curso.
    pub(super) fn working_chats(&self) -> usize {
        self.chats.iter().filter(|c| c.live && c.in_use()).count()
    }

    /// [Descartar y cerrar] del aviso de cierre.
    fn close_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closing = true;
        window.remove_window();
        cx.notify();
    }

    /// [Guardar todo y cerrar]: guarda lo que se pueda; si algo falla, no cierra.
    fn close_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_all_dirty(cx) {
            self.closing = true;
            window.remove_window();
        }
        cx.notify();
    }

    // --- Borradores guardados -------------------------------------------------------

    /// Lo que hay en la caja (texto y adjuntos) como borrador; `None` si está vacía.
    fn current_draft(&self, cx: &gpui::App) -> Option<stash::StashEntry> {
        let text = self.composer.read(cx).text().trim_end().to_string();
        if text.trim().is_empty() && self.attachments.is_empty() {
            return None;
        }
        let mut entry = stash::StashEntry { text, ..Default::default() };
        for attachment in &self.attachments {
            match attachment {
                Attachment::Image { name, media_type, data, .. } => {
                    entry.images.push(stash::StashImage { name: name.clone(), media_type: (*media_type).into(), data: data.clone() })
                }
                Attachment::File(path) => entry.files.push(path.to_string_lossy().into_owned()),
                Attachment::Pasted { text, .. } => entry.pasted.push(text.clone()),
                Attachment::Quote(text) => entry.quotes.push(text.clone()),
            }
        }
        Some(entry)
    }

    /// Los adjuntos de un borrador guardado, listos para la caja. Las imágenes que ya no
    /// se pueden leer se omiten.
    fn attachments_of(entry: &stash::StashEntry) -> Vec<Attachment> {
        let mut out = Vec::new();
        for image in &entry.images {
            let media_type = match image.media_type.as_str() {
                "image/png" => "image/png",
                "image/jpeg" => "image/jpeg",
                "image/gif" => "image/gif",
                "image/webp" => "image/webp",
                _ => continue,
            };
            let Some(bytes) = base64::engine::general_purpose::STANDARD.decode(&image.data).ok() else {
                continue;
            };
            let Some(decoded) = chat::image_from(media_type, bytes) else {
                continue;
            };
            let size = chat::image_size(&decoded).unwrap_or((1., 1.));
            out.push(Attachment::Image { name: image.name.clone(), media_type, data: image.data.clone(), image: decoded, size });
        }
        out.extend(entry.files.iter().map(|path| Attachment::File(PathBuf::from(path))));
        out.extend(entry.quotes.iter().map(|text| Attachment::Quote(text.clone())));
        out.extend(entry.pasted.iter().map(|text| Attachment::Pasted { text: text.clone(), lines: text.lines().count() }));
        out
    }

    /// Aparta lo que se está escribiendo para retomarlo después.
    fn stash_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.current_draft(cx) else {
            self.show_toast(crate::i18n::t("pill.code.stash.nothing"), cx);
            return;
        };
        self.stash.push(entry);
        self.stash.save();
        self.attachments.clear();
        self.composer.update(cx, |area, cx| area.set_text("", cx));
        self.save_drafts(cx);
        self.focus_composer(window, cx);
        self.show_toast(crate::i18n::t("pill.code.stash.saved"), cx);
        cx.notify();
    }

    /// Vuelve a poner el borrador `id` en la caja. Si la caja tenía algo, eso no se
    /// pierde: pasa a la pila en su lugar.
    fn restore_stash(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menus(cx);
        let Some(entry) = self.stash.take(id) else {
            return;
        };
        if let Some(current) = self.current_draft(cx) {
            self.stash.push(current);
        }
        self.stash.save();
        self.attachments = Self::attachments_of(&entry);
        self.composer.update(cx, |area, cx| area.set_text(&entry.text, cx));
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Descarta el borrador guardado `id`, acordándose de él para deshacer.
    fn drop_stash(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.stash.drop_with_undo(id) {
            self.stash.save();
        }
        cx.notify();
    }

    // --- Adjuntos y menús -----------------------------------------------------------

    fn attach_paths(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            let image = image_type(&path).and_then(|media_type| {
                let bytes = std::fs::read(&path).ok()?;
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                let image = chat::image_from(media_type, bytes)?;
                let size = chat::image_size(&image).unwrap_or((1., 1.));
                Some(Attachment::Image {
                    name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    media_type,
                    data,
                    image,
                    size,
                })
            });
            let attachment = image.unwrap_or(Attachment::File(path));
            match &attachment {
                Attachment::File(path) => {
                    if self.attachments.iter().any(|a| matches!(a, Attachment::File(p) if p == path)) {
                        continue;
                    }
                }
                Attachment::Image { .. } => {
                    if self.image_count() >= MAX_IMAGES {
                        continue;
                    }
                }
                Attachment::Pasted { .. } | Attachment::Quote(_) => {}
            }
            self.attachments.push(attachment);
        }
    }

    /// Archivos pegados o soltados sobre la caja: las imágenes van como
    /// imagen (hasta `MAX_IMAGES`) y el resto como ruta (`takeFiles` de la referencia).
    fn take_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let before = self.image_count();
        let images = files.iter().filter(|p| image_type(p).is_some()).count();
        self.attach_paths(files);
        if before + images > MAX_IMAGES {
            self.show_toast(tf("pill.code.mod.maxImages", &[("max", &MAX_IMAGES)]), cx);
        }
        cx.notify();
    }

    fn image_count(&self) -> usize {
        self.attachments.iter().filter(|a| matches!(a, Attachment::Image { .. })).count()
    }

    fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(crate::i18n::t("pill.code.mod.attach").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.attach_paths(paths);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ctrl+V en la caja: una imagen se adjunta; el texto se pega.
    fn paste(&mut self, _: &PasteAttach, window: &mut Window, cx: &mut Context<Self>) {
        // Archivos copiados en el Explorador: las imágenes van como imagen y el
        // resto como ruta (el `savePasted` de la referencia, que en Windows trae la ruta).
        let files = crate::clip_image::read_files();
        if !files.is_empty() {
            self.take_files(files, cx);
            return;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        for entry in item.entries() {
            if let ClipboardEntry::Image(image) = entry {
                let media_type = match image.format() {
                    ImageFormat::Png => "image/png",
                    ImageFormat::Jpeg => "image/jpeg",
                    ImageFormat::Gif => "image/gif",
                    ImageFormat::Webp => "image/webp",
                    _ => continue,
                };
                let n = self.image_count() + 1;
                if n > MAX_IMAGES {
                    self.show_toast(tf("pill.code.mod.maxImages", &[("max", &MAX_IMAGES)]), cx);
                    return;
                }
                let Some(thumb) = chat::image_from(media_type, image.bytes().to_vec()) else {
                    continue;
                };
                let size = chat::image_size(&thumb).unwrap_or((1., 1.));
                self.attachments.push(Attachment::Image {
                    name: tf("pill.code.mod.image", &[("n", &n)]),
                    media_type,
                    data: base64::engine::general_purpose::STANDARD.encode(image.bytes()),
                    image: thumb,
                    size,
                });
                cx.notify();
                return;
            }
        }
        if let Some(text) = item.text() {
            self.take_text(&text, window, cx);
        }
    }

    /// Texto pegado o soltado: entra donde está el cursor de la caja.
    fn take_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\n");
        // Un texto largo no se pega en la caja: va como adjunto, dentro del mensaje.
        if is_long_paste(&text) {
            let lines = text.lines().count();
            self.attachments.push(Attachment::Pasted { text, lines });
            cx.notify();
            return;
        }
        self.composer.update(cx, |area, cx| area.replace_text_in_range(None, &text, window, cx));
    }

    /// Texto arrastrado desde otra app y soltado en la ventana: va a la consola si cayó en
    /// ella; si no, a la caja de texto.
    fn drop_external_text(&mut self, text: &gpui::ExternalText, window: &mut Window, cx: &mut Context<Self>) {
        let point = window.mouse_position();
        if self.terminals.update(cx, |terminals, cx| terminals.drop_text_at(point, &text.0, window, cx)) {
            return;
        }
        self.take_text(&text.0, window, cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            cx.notify();
        }
    }

    fn toggle_menu(&mut self, menu: Menu, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.was_dismissed(Dismissed::Menu(menu)) {
            return;
        }
        self.menu = match self.menu {
            Some((open, _)) if open == menu => None,
            _ => Some((menu, at)),
        };
        // El menú de acciones abre siempre en su raíz y sin filtro.
        self.menu_sub = None;
        self.menu_filter.update(cx, |field, cx| field.set_text("", cx));
        self.model_filter.update(cx, |field, cx| field.set_text("", cx));
        self.sub_filter.update(cx, |field, cx| field.set_text("", cx));
        self.project_filter.update(cx, |field, cx| field.set_text("", cx));
        cx.notify();
    }

    /// Esc: cierra lo que esté abierto; si no, rechaza el permiso pendiente
    /// (como en la referencia), detiene la respuesta o, dos seguidos, abre el Rewind.
    fn close_menu(&mut self, _: &CloseMenu, _: &mut Window, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        let double = self.last_esc.is_some_and(|last| now.duration_since(last) < DOUBLE_ESC);
        self.last_esc = Some(now);
        if self.diagram.take().is_some() {
            self.last_esc = None;
            cx.notify();
            return;
        }
        if self.menu.take().is_some() || self.failover_open.take().is_some() || self.pop.take().is_some() || self.profile_card.take().is_some() || self.style_menu.take().is_some() || self.perm_split.take().is_some() || self.settings_open {
            self.settings_open = false;
            self.model_pref_filter.update(cx, |field, cx| field.set_text("", cx));
            self.last_esc = None;
            cx.notify();
            return;
        }
        if self.permission_keypress(permissions::PermKey::Escape, permissions::PermAt::Composer, None, cx) {
            self.last_esc = None;
            return;
        }
        let Some(chat) = self.active_chat() else {
            return;
        };
        if chat.live && chat.busy {
            self.last_esc = None;
            self.interrupt(cx);
        } else if double && !chat.items.is_empty() {
            self.last_esc = None;
            self.open_rewind(cx);
        }
    }

    fn submit_answers_action(&mut self, _: &SubmitAnswers, _: &mut Window, cx: &mut Context<Self>) {
        self.permission_keypress(permissions::PermKey::CtrlEnter, permissions::PermAt::Composer, None, cx);
    }

    fn open_palette_action(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(window, cx);
    }

    fn new_conversation_action(&mut self, _: &NewConversation, window: &mut Window, cx: &mut Context<Self>) {
        self.new_conversation(window, cx);
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        cx.notify();
    }

    fn toggle_settings(&mut self, _: &ToggleSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = !self.settings_open;
        if self.settings_open {
            self.settings_focus_search = true;
            self.settings_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        } else {
            self.model_pref_filter.update(cx, |field, cx| field.set_text("", cx));
        }
        cx.notify();
    }

    fn attach_action(&mut self, _: &Attach, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_attachments(cx);
    }

    fn show_files_action(&mut self, _: &ShowFiles, _: &mut Window, cx: &mut Context<Self>) {
        if self.workspaces.active().is_some() {
            self.toggle_side(Side::Files, cx);
        }
    }

    fn show_changes_action(&mut self, _: &ShowChanges, _: &mut Window, cx: &mut Context<Self>) {
        if self.workspaces.active().is_some() {
            self.toggle_side(Side::Changes, cx);
        }
    }

    fn open_folder_action(&mut self, _: &OpenFolder, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_folders(None, cx);
    }

    /// Ctrl+L: nueva conversación. No hay editor ni terminal dentro de Atic Code
    /// todavía; cuando lleguen, ahí no debe actuar (Decisiones del traspaso).
    fn clear_conversation_action(&mut self, _: &ClearConversation, window: &mut Window, cx: &mut Context<Self>) {
        self.new_conversation(window, cx);
    }

    /// El chip del modo pasa al siguiente: Preguntar, Editar automáticamente,
    /// Plan, Omitir permisos.
    /// Abre un menú nativo de macOS (`NSMenu`) con `entries`: cada una con lo que
    /// hace al elegirla (los títulos y separadores, sin acción).
    #[cfg(target_os = "macos")]
    pub(super) fn pop_native_menu(&mut self, at: Point<Pixels>, entries: Vec<(crate::platform::popup_menu::Item, Option<NativeAction>)>, window: &mut Window, cx: &mut Context<Self>) {
        let (items, mut actions): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
        let chosen = crate::platform::popup_menu::pop_up(window, at, items, style::t().light);
        cx.spawn_in(window, async move |view, cx| {
            let Some(Some(action)) = chosen.await.ok().flatten().and_then(|index| actions.get_mut(index).map(Option::take)) else {
                return;
            };
            let _ = view.update_in(cx, |view, window, cx| {
                action(view, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Hace `action` después de confirmarla con el aviso nativo de macOS.
    #[cfg(target_os = "macos")]
    pub(super) fn confirm_native(&mut self, message: &str, info: &str, button: &str, action: NativeAction, window: &mut Window, cx: &mut Context<Self>) {
        let confirmed = crate::platform::popup_menu::confirm(message, info, button, style::t().light);
        cx.spawn_in(window, async move |view, cx| {
            if confirmed.await.unwrap_or(false) {
                let _ = view.update_in(cx, |view, window, cx| {
                    action(view, window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// El menú de permisos como menú nativo de macOS (`NSMenu`): el modo de
    /// ahora queda bajo el cursor, con su marca y su ayuda.
    #[cfg(target_os = "macos")]
    pub(super) fn native_mode_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::platform::popup_menu::{pop_up, Entry, Item};
        let now = self.config().permission_mode.clone();
        let mut items = vec![Item::Header(crate::i18n::t("pill.code.mod.permissions").into())];
        items.extend(config::MODES.iter().map(|(id, _)| {
            Item::Entry(Entry { subtitle: Some(config::mode_hint(id).to_string()), checked: now == *id, ..Entry::new(config::mode_name(id)) })
        }));
        let chosen = pop_up(window, at, items, style::t().light);
        cx.spawn(async move |view, cx| {
            // El 0 es el título: los modos van desde el 1.
            let Some(mode) = chosen.await.ok().flatten().and_then(|index| config::MODES.get(index.wrapping_sub(1))) else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                view.set_config(|c| c.permission_mode = mode.0.into(), cx);
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn native_mode_menu(&mut self, at: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_menu(Menu::Mode, at, cx);
    }

    /// El selector de proyecto («atic ⌄») como menú nativo de macOS: todos los
    /// proyectos menos el actual, por carpeta y en el orden de la barra lateral,
    /// el chat sin proyecto (o volver al proyecto) y abrir carpeta, colgando bajo
    /// el botón. Si son muchos, el menú se desplaza solo.
    #[cfg(target_os = "macos")]
    pub(super) fn native_project_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::platform::popup_menu::{pop_up, Entry, Item};
        enum Pick {
            Workspace(u64),
            Back,
            Loose,
            Open,
        }
        let active = self.workspaces.active_id();
        let named = |ids: &[u64]| -> Vec<(u64, String)> {
            ids.iter().filter(|id| Some(**id) != active).filter_map(|id| self.workspaces.get(*id)).map(|w| (w.id, w.name.clone())).collect()
        };
        let layout = self.configs.layout(&self.sidebar_ids());
        let mut sections: Vec<(String, Vec<(u64, String)>)> = layout
            .groups
            .iter()
            .filter_map(|(id, members)| self.configs.groups.iter().find(|g| g.id == *id).map(|g| (g.name.clone(), named(members))))
            .collect();
        sections.push((crate::i18n::t("pill.code.sidebar.projects").to_string(), named(&layout.loose)));
        sections.retain(|(_, projects)| !projects.is_empty());
        let mut items = Vec::new();
        let mut picks = Vec::new();
        let mut push = |item: Item, pick: Option<Pick>| {
            items.push(item);
            picks.push(pick);
        };
        for (heading, projects) in sections {
            push(Item::Header(heading), None);
            for (id, name) in projects {
                push(Item::Entry(Entry { symbol: Some("folder"), ..Entry::new(name) }), Some(Pick::Workspace(id)));
            }
            push(Item::Separator, None);
        }
        // El chat sin proyecto, o volver al proyecto desde uno (como el menú dibujado).
        match self.workspaces.active().filter(|_| self.in_loose_chat()) {
            Some(workspace) => push(Item::Entry(Entry { symbol: Some("folder"), ..Entry::new(workspace.name.clone()) }), Some(Pick::Back)),
            None => push(Item::Entry(Entry { symbol: Some("bubble.left"), ..Entry::new(crate::i18n::t("pill.code.mod.looseChat")) }), Some(Pick::Loose)),
        }
        push(Item::Entry(Entry { symbol: Some("folder.badge.plus"), ..Entry::new(crate::i18n::t("pill.code.mod.openFolder")) }), Some(Pick::Open));
        // Bajo el botón, como el menú dibujado.
        let chosen = pop_up(window, gpui::point(at.x - px(20.), at.y + px(22.)), items, style::t().light);
        cx.spawn_in(window, async move |view, cx| {
            let Some(Some(pick)) = chosen.await.ok().flatten().and_then(|index| picks.into_iter().nth(index)) else {
                return;
            };
            let _ = view.update_in(cx, |view, window, cx| match pick {
                Pick::Workspace(id) => view.select_workspace(id, cx),
                Pick::Back => view.new_conversation(window, cx),
                Pick::Loose => view.new_loose_chat(window, cx),
                Pick::Open => view.pick_folders(None, cx),
            });
        })
        .detach();
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn native_project_menu(&mut self, at: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_menu(Menu::Project, at, cx);
    }

    fn cycle_mode(&mut self, cx: &mut Context<Self>) {
        if let Some(cfg) = self.acp_cfg().filter(|cfg| !cfg.modes.is_empty()) {
            let index = cfg.modes.iter().position(|m| Some(m.0.as_str()) == cfg.mode.as_deref()).map_or(0, |i| (i + 1) % cfg.modes.len());
            let next = cfg.modes[index].0.clone();
            // Como en el menú: queda para el próximo chat y termina «Permitir todo».
            self.remember_acp_choice(None, &next);
            self.set_acp_mode(next, cx);
            if let Some(key) = self.active.clone() {
                self.end_allow_all(Some(&key), cx);
            }
            return;
        }
        if self.current_agent().is_some() {
            return;
        }
        let current = self.config().permission_mode;
        let index = config::MODES.iter().position(|(id, _)| *id == current).map_or(0, |index| (index + 1) % config::MODES.len());
        let next = config::MODES[index].0.to_string();
        self.set_config(|c| c.permission_mode = next, cx);
    }

    /// Deja un texto en la caja, listo para seguir escribiendo (las sugerencias del inicio).
    fn prefill(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |area, cx| area.set_text(text, cx));
        self.close_mention(cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Un «/» al comienzo de una palabra abre el menú de acciones con el filtro en «/»: se
    /// sigue escribiendo ahí y aparecen los comandos y skills, aunque ya haya texto escrito.
    fn composer_changed(&mut self, area: Entity<TextArea>, _: &crate::text_input::Changed, cx: &mut Context<Self>) {
        // Escribir saca del historial de mensajes (recuperar uno no avisa `Changed`).
        self.prompt_nav = None;
        self.mic.text_changed();
        self.save_drafts_soon(cx);
        if let Some(rest) = slash_opens_menu(area.read(cx).text()) {
            let rest = rest.to_string();
            area.update(cx, |area, cx| area.set_text(&rest, cx));
            if self.menu.is_none_or(|(open, _)| open != Menu::Actions) {
                self.toggle_menu(Menu::Actions, Point::default(), cx);
            }
            self.menu_filter.update(cx, |field, cx| field.set_text("/", cx));
            self.focus_menu_filter = true;
            cx.notify();
            return;
        }
        self.update_mention(cx);
    }

    /// ↑ en la primera fila de la caja (o ↓ en la última) recorre los mensajes enviados en
    /// esta conversación: ↑ trae el anterior, ↓ el siguiente y, pasado el más nuevo, vuelve
    /// lo que se estaba escribiendo.
    fn composer_edge(&mut self, area: Entity<TextArea>, edge: &crate::text_area::Edge, cx: &mut Context<Self>) {
        if self.mention.is_some() || self.menu.is_some() {
            return;
        }
        let Some(current) = self.active_chat() else {
            return;
        };
        let key = current.key.clone();
        // Del más nuevo al más viejo, sin repetir uno tras otro.
        let mut prompts: Vec<String> = Vec::new();
        for item in current.items.iter().rev() {
            if let chat::Item::User { text, .. } = item {
                let typed = typed_prompt(text);
                if !typed.is_empty() && prompts.last() != Some(&typed) {
                    prompts.push(typed);
                }
            }
        }
        let nav = self.prompt_nav.take().filter(|nav| nav.key == key);
        let Some(next) = recall_step(nav.as_ref().map(|nav| nav.pos), prompts.len(), edge.up) else {
            self.prompt_nav = nav;
            return;
        };
        let draft = nav.map(|nav| nav.draft).unwrap_or_else(|| area.read(cx).text().to_string());
        let shown = match next {
            Some(pos) => {
                let shown = prompts[pos].clone();
                self.prompt_nav = Some(PromptNav { key, pos, draft });
                shown
            }
            None => draft,
        };
        area.update(cx, |area, cx| area.set_text(&shown, cx));
        cx.notify();
    }

    /// Escribe `/comando ` al final de la caja, listo para completar o mandar.
    fn insert_command(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.insert(&format!("/{name} "), window, cx);
    }

    /// Agrega un texto al final del borrador, con un espacio si hace falta
    /// (`insert` de la referencia): subagentes, comandos y Claude Design.
    fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = append_draft(self.composer.read(cx).text(), text);
        self.composer.update(cx, |area, cx| area.set_text(&draft, cx));
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn set_glass_opacity(&mut self, opacity: u8, cx: &mut Context<Self>) {
        if self.configs.glass_opacity.unwrap_or(style::DEFAULT_GLASS_OPACITY) == opacity {
            return;
        }
        self.configs.glass_opacity = Some(opacity);
        self.configs.save();
        crate::appearance::follow_code_opacity(opacity);
        style::set_glass_opacity(opacity);
        style::apply_m3(cx);
        cx.notify();
    }

    /// Texto arrastrado desde el portapapeles de Atic y soltado en esta ventana
    /// (`window` y `point` en píxeles físicos de su área cliente): va a la consola si
    /// cayó en ella; si no, a la caja de texto. `false` si es otra ventana.
    pub fn drop_text(&mut self, text: &str, target: isize, point: (i32, i32), window: &mut Window, cx: &mut Context<Self>) -> bool {
        if own_hwnd(window) != Some(target) {
            return false;
        }
        let scale = window.scale_factor();
        let point = gpui::point(px(point.0 as f32 / scale), px(point.1 as f32 / scale));
        if self.terminals.update(cx, |terminals, cx| terminals.drop_text_at(point, text, window, cx)) {
            return true;
        }
        self.composer.update(cx, |area, cx| {
            let cursor = area.cursor();
            let mut current = area.text().to_string();
            let at = (0..=cursor.min(current.len())).rev().find(|i| current.is_char_boundary(*i)).unwrap_or(0);
            current.insert_str(at, text);
            area.set_text_at(&current, at + text.len(), cx);
        });
        self.focus_composer(window, cx);
        cx.notify();
        true
    }

    /// El agente de la conversación que empieza: Claude (`None`) o uno ACP. Una
    /// conversación ya empezada sigue con el suyo.
    pub(super) fn choose_agent(&mut self, agent: Option<&'static str>, cx: &mut Context<Self>) {
        self.next_agent = agent;
        // La cuenta elegida era de otro proveedor: no se arrastra.
        self.next_account = None;
        let active = self.active.clone();
        if let Some(chat) = active.and_then(|key| self.chats.iter_mut().find(|c| c.key == key)).filter(|c| c.items.is_empty() && !c.live && c.session_id.is_none()) {
            chat.acp = agent;
            chat.acp_cfg = chat::AcpConfig::default();
        }
        if let Some(cli) = agent {
            self.probe_agent(cli, cx);
        }
        cx.notify();
    }

    /// La cuenta de la próxima conversación (`None` es la de siempre). Con la
    /// conversación empezada ya no se cambia: queda la que fijó al empezar.
    pub(super) fn choose_account(&mut self, provider: accounts::AccountProvider, account: Option<String>, cx: &mut Context<Self>) {
        self.next_account = account.clone().map(|id| (provider, id));
        let active = self.active.clone();
        if let Some(chat) = active.and_then(|key| self.chats.iter_mut().find(|c| c.key == key)).filter(|c| c.items.is_empty() && !c.live && c.session_id.is_none() && c.acp_session.is_none()) {
            chat.account = account;
        }
        cx.notify();
    }

    /// La cuenta con que parte un chat nuevo del proveedor elegido: la elegida si
    /// existe para él; si no, la de siempre (el proyecto o la predeterminada
    /// resuelven solas al lanzar).
    fn new_chat_account(&self) -> Option<String> {
        let provider = accounts::AccountProvider::from_cli(self.next_agent);
        self.next_account.clone().filter(|(p, _)| *p == provider).map(|(_, id)| id).filter(|id| id != "default").filter(|id| accounts::account_known(provider, id, &self.configs.accounts))
    }

    /// La cuenta que rige el proveedor de la conversación a la vista (o de la
    /// próxima): la fijada al empezar, la elegida, o la del proyecto o la
    /// predeterminada. `None` es la de siempre (no se muestra).
    pub(super) fn current_account(&self) -> Option<(accounts::AccountProvider, String)> {
        let (provider, chosen, workspace) = match self.active_chat() {
            Some(chat) => (accounts::AccountProvider::from_cli(chat.acp), chat.account.clone(), chat.workspace),
            None => {
                let provider = accounts::AccountProvider::from_cli(self.next_agent);
                let chosen = self.next_account.clone().filter(|(p, _)| *p == provider).map(|(_, id)| id);
                (provider, chosen, self.active_workspace().unwrap_or(LOOSE))
            }
        };
        let project = self.configs.get(workspace).accounts.get(provider.id()).cloned();
        accounts::resolve(provider, None, chosen.as_deref(), project.as_deref(), &self.configs.accounts)
            .filter(|id| id != "default")
            .map(|id| (provider, id))
    }

    /// Las cuentas del proveedor en la lista guardada, ordenadas (sin tocar el disco).
    pub(super) fn saved_accounts(&self, provider: accounts::AccountProvider) -> Vec<accounts::AgentAccount> {
        let mut out: Vec<_> = self.configs.accounts.iter().filter(|a| a.provider == provider).cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// La cuenta predeterminada del proyecto para el proveedor, si se fijó una.
    pub(super) fn project_account(&self, provider: accounts::AccountProvider) -> Option<String> {
        let workspace = self.config_workspace()?;
        self.configs.get(workspace).accounts.get(provider.id()).cloned()
    }

    /// Fija (o quita, si ya es esa) la cuenta predeterminada del proyecto.
    pub(super) fn toggle_project_account(&mut self, provider: accounts::AccountProvider, account: &str, cx: &mut Context<Self>) {
        let key = provider.id().to_string();
        self.set_config(
            |c| {
                if c.accounts.get(&key).is_some_and(|current| current == account) {
                    c.accounts.remove(&key);
                } else {
                    c.accounts.insert(key.clone(), account.to_string());
                }
            },
            cx,
        );
    }

    /// El nombre de la cuenta a la vista, para el encabezado y el menú.
    pub(super) fn current_account_name(&self) -> Option<String> {
        let (provider, id) = self.current_account()?;
        let name = self.configs.accounts.iter().find(|a| a.provider == provider && a.id == id).map(|a| a.name.clone()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| id.clone());
        Some(name)
    }

    /// Lee lo que el agente deja elegir (modelos, esfuerzo, modos, comandos) con una
    /// sesión de prueba que no manda nada, para poder elegir antes del primer mensaje.
    /// Una vez por agente mientras la ventana esté abierta.
    pub(super) fn probe_agent(&mut self, cli: &'static str, cx: &mut Context<Self>) {
        if self.acp_drafts.contains_key(cli) {
            return;
        }
        self.refresh_agent(cli, cx);
    }

    /// Los agentes ACP instalados que el usuario no ocultó.
    pub(super) fn visible_acp(&self) -> Vec<&'static str> {
        self.acp_installed.iter().copied().filter(|cli| !self.configs.agent_hidden(cli)).collect()
    }

    /// Vuelve a mirar qué agentes están instalados, en segundo plano (nunca en `render`):
    /// lo que se instaló con Atic abierta aparece en el selector sin reiniciar. Al abrir
    /// un chat nuevo y al abrir el selector de proveedor.
    pub(super) fn refresh_provider_presence(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (acp, claude) = cx
                .background_spawn(async move {
                    let acp = acp::AGENTS.iter().filter(|agent| crate::agents::on_path(agent.cli)).map(|agent| agent.cli).collect::<Vec<_>>();
                    (acp, sidecar::claude_path())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.apply_installed(acp, claude, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Aplica lo detectado: la lista del chat, la ruta de Claude y las marcas de
    /// «instalado» de cada reporte; sondea lo recién visible (sus modelos en el
    /// selector) y le pasa el PATH fresco al proceso del agente. Si algo se instaló
    /// con consolas abiertas, un aviso con «Nueva consola» (una vez por agente).
    fn apply_installed(&mut self, acp: Vec<&'static str>, claude: Option<PathBuf>, cx: &mut Context<Self>) {
        let prev = self.seen_agents.clone();
        self.acp_installed = acp;
        self.claude_path = claude;
        let mut present: HashSet<&'static str> = self.acp_installed.iter().copied().collect();
        if self.claude_path.is_some() {
            present.insert("claude");
        }
        // Las marcas de «instalado» siguen a lo detectado, sin tocar la sesión sabida.
        for cli in crate::agents::AGENTS.iter().map(|agent| agent.cli) {
            self.setup_reports.entry(cli).or_default().cli = present.contains(cli);
        }
        let ordered: Vec<&'static str> =
            crate::agents::AGENTS.iter().map(|agent| agent.cli).filter(|cli| present.contains(cli)).collect();
        if prev.as_ref() != Some(&present) {
            // Sus modelos en el selector y el PATH fresco en el proceso del agente.
            for cli in self.acp_installed.clone() {
                if prev.as_ref().is_none_or(|seen| !seen.contains(cli)) {
                    self.refresh_agent(cli, cx);
                }
            }
            self.sidecar.refresh_path();
        }
        let fresh = agent_setup::became_available(prev.as_ref(), &ordered, &self.announced_agents);
        if !fresh.is_empty() && self.terminals.read(cx).count() > 0 {
            self.announced_agents.extend(fresh.iter().copied());
            let text = if fresh.len() == 1 {
                tf("pill.code.setup.installedToast", &[("name", &agent_setup::agent_name(fresh[0]))])
            } else {
                tf("pill.code.setup.installedToastMany", &[("n", &fresh.len())])
            };
            self.show_toast_for(text, 8000, cx);
            self.toast_console = Some(self.toast_gen);
        }
        self.seen_agents = Some(present);
        self.reconcile_default_provider(cx);
    }

    /// Abre una consola nueva (con el PATH fresco): el botón del aviso cuando se
    /// instala un agente con consolas abiertas.
    fn open_fresh_console(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toast_console = None;
        if let Err(error) = self.terminals.update(cx, |terminals, cx| terminals.open(None, None, window, cx)) {
            self.show_toast(error, cx);
        }
        cx.notify();
    }

    /// Vuelve a leer las opciones del agente (aunque ya haya unas guardadas), conservando
    /// lo que el usuario eligió si sigue existiendo.
    pub(super) fn refresh_agent(&mut self, cli: &'static str, cx: &mut Context<Self>) {
        if !self.acp_probing.insert(cli) {
            return;
        }
        let cwd = self.terminal_dir().or_else(|| crate::paths::home().map(std::ffi::OsString::from).map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
        let cwd_string = cwd.display().to_string();
        let reply = self.acp.probe(cli, cwd);
        cx.spawn(async move |this, cx| {
            let reply = reply.await.unwrap_or_else(|_| Err(crate::i18n::t("pill.code.mod.noAnswer").into()));
            let _ = this.update(cx, |view, cx| {
                view.acp_probing.remove(cli);
                match reply {
                    Ok(data) => {
                        // El agente respondió: su sesión vale y se olvida lo anotado.
                        view.clear_provider_note(Some(cli));
                        let mut draft = chat::AcpConfig::default();
                        draft.read(&data);
                        draft.read_commands(data.get("commands").unwrap_or(&Value::Null));
                        if let Some(old) = view.acp_drafts.get(cli) {
                            draft.keep_choices(old);
                        }
                        view.acp_drafts.insert(cli, draft);
                        view.acp_raw.insert(cli, data);
                        save_acp_catalog(&view.acp_raw);
                    }
                    Err(error) => {
                        // Si el agente pidió entrar (o no arrancó), queda anotado:
                        // los selectores lo muestran sin sesión. Sin red no se
                        // anota nada; el selector sigue con lo que haya y el
                        // aviso útil llega al enviar, como tarjeta.
                        view.record_provider_note(Some(cli), provider_error::classify_provider_error(Some(cli), &error));
                        tracing::warn!(cli, cwd = %cwd_string, %error, "code: no se pudieron leer las opciones del agente");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lo que deja elegir el agente ACP de la conversación a la vista: lo de su sesión
    /// o, si todavía no abre, el borrador (lo leído antes de escribir y lo elegido).
    pub(super) fn acp_cfg(&self) -> Option<&chat::AcpConfig> {
        let agent = self.current_agent()?;
        match self.active_chat().filter(|c| c.acp.is_some() && !c.acp_cfg.is_empty()) {
            Some(chat) => Some(&chat.acp_cfg),
            None => self.acp_drafts.get(agent),
        }
    }

    /// La sesión de prueba del agente a la vista está en curso.
    pub(super) fn acp_loading(&self) -> bool {
        self.current_agent().is_some_and(|cli| self.acp_probing.contains(cli))
    }

    /// Elige `value` en la opción `config` (o el modo): en la sesión, si está abierta (y
    /// se le avisa al agente); si no, en lo que se aplicará al abrirla.
    fn acp_choose(&mut self, config: Option<String>, value: String, cx: &mut Context<Self>) {
        let Some(agent) = self.current_agent() else {
            return;
        };
        let key = self.active.clone();
        let chat = key.as_ref().and_then(|key| self.chats.iter_mut().find(|c| &c.key == key)).filter(|c| c.acp.is_some() && !c.acp_cfg.is_empty());
        let (live, cfg) = match chat {
            Some(chat) => (chat.live, &mut chat.acp_cfg),
            None => match self.acp_drafts.get_mut(agent) {
                Some(draft) => (false, draft),
                None => return,
            },
        };
        // `None`: el modo cuando no es una opción.
        let as_option = config.clone().or_else(|| cfg.mode_config.clone());
        match &as_option {
            Some(id) => cfg.set(id, &value),
            None => cfg.mode = Some(value.clone()),
        }
        if live {
            if let Some(key) = key {
                match as_option {
                    Some(id) => self.fire("setConfig", json!({ "key": key, "configId": id, "value": value }), cx),
                    None => self.fire("setMode", json!({ "key": key, "modeId": value }), cx),
                }
            }
        }
        cx.notify();
    }

    /// Cambia una opción del agente ACP (su modelo, el razonamiento…), en la sesión o,
    /// antes del primer mensaje, en lo que se aplicará al abrirla.
    pub(super) fn set_acp_option(&mut self, config: String, value: String, cx: &mut Context<Self>) {
        self.acp_choose(Some(config), value, cx);
    }

    /// Cambia el modo del agente ACP (Build, Plan…).
    pub(super) fn set_acp_mode(&mut self, mode: String, cx: &mut Context<Self>) {
        self.acp_choose(None, mode, cx);
    }

    /// El modo de la conversación a la vista: el del agente ACP o el de permisos de Claude.
    pub(super) fn mode_id(&self) -> String {
        match self.current_agent() {
            Some(_) => self.acp_cfg().and_then(|cfg| cfg.mode.clone()).unwrap_or_default(),
            None => self.config().permission_mode,
        }
    }

    /// El nombre del modo para la píldora.
    pub(super) fn mode_label_now(&self, config: &ClaudeConfig) -> String {
        if self.current_agent().is_none() {
            return config.mode_label().to_string();
        }
        let cfg = self.acp_cfg();
        let current = cfg.and_then(|cfg| cfg.mode.as_deref().and_then(|id| cfg.modes.iter().find(|m| m.0 == id)));
        match current {
            Some((id, name, description)) => acp::mode_text(id, name, description).0,
            None if self.acp_loading() => crate::i18n::t("pill.code.mod.loading").into(),
            None => crate::i18n::t("pill.code.mod.mode").into(),
        }
    }

    /// El agente de la conversación a la vista, o el elegido para la próxima.
    pub(super) fn current_agent(&self) -> Option<&'static str> {
        match self.active_chat() {
            Some(chat) => chat.acp,
            None => self.next_agent,
        }
    }

    /// La conversación a la vista ya empezó: su agente no se cambia.
    pub(super) fn agent_fixed(&self) -> bool {
        self.active_chat().is_some_and(|c| !c.items.is_empty() || c.live || c.session_id.is_some())
    }

    fn set_chat_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.configs.chat_width == width {
            return;
        }
        self.configs.chat_width = width;
        self.configs.save();
        style::set_chat_width(width);
        cx.notify();
    }

    /// El estilo y la opacidad del vidrio son los mismos de Ajustes ›
    /// Apariencia (`appearance.rs`), y el modo claro u oscuro es el de Ajustes › General ›
    /// «Tema de las ventanas» (`theme::code_mode`): si allá cambiaron, Atic Code los sigue,
    /// sin el círculo (no se eligió aquí).
    fn follow_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Una ventana para capturas con `CODE_MODE` muestra ese modo.
        if std::env::var_os("CODE_MODE").is_none() {
            let mode = crate::theme::code_mode().filter(|mode| *mode != self.configs.mode && self.pending_look.is_none());
            if let Some(mode) = mode {
                self.configs.mode = mode;
                self.configs.save();
                style::set(self.configs.style, mode);
                cx.notify();
            }
        }
        // Una ventana para capturas con `CODE_STYLE` muestra ese estilo, no el de la apariencia.
        if std::env::var_os("CODE_STYLE").is_some() {
            return;
        }
        let look = crate::appearance::current();
        let opacity = crate::appearance::code_opacity(look.glass_opacity);
        if self.configs.glass_opacity.unwrap_or(style::DEFAULT_GLASS_OPACITY) != opacity {
            self.set_glass_opacity(opacity, cx);
        }
        let style = look.windows.linked_code_style();
        if self.configs.style == style || self.pending_look.is_some() {
            return;
        }
        self.configs.style = style;
        self.configs.save();
        self.skip_blend = true;
        style::set(style, self.configs.mode);
        set_background(style, window);
        cx.notify();
    }

    /// Cambia la letra (Apariencia): vale para Atic Code y los componentes de gpui-m3 de
    /// todas las ventanas, por eso se redibujan todas.
    fn set_code_font(&mut self, font: config::CodeFont, _: &mut Window, cx: &mut Context<Self>) {
        if self.configs.font == font {
            return;
        }
        self.configs.set_font(font);
        cx.refresh_windows();
        cx.notify();
    }

    fn set_appearance(&mut self, style: style::Style, mode: style::Mode, window: &mut Window, cx: &mut Context<Self>) {
        let shown = style::settled();
        let target = style::resolved(style, mode);
        self.configs.style = style;
        self.configs.mode = mode;
        self.configs.save();
        crate::appearance::follow_code_style(style);
        follow_code_mode(mode);
        // Cambiar de estilo o de modo se revela con un círculo desde el puntero (`theme.ts:137`
        // en Expressive; aquí, hacia cualquier estilo): Atic cambia sus colores cuando el
        // círculo cubre la ventana. Si ya hay un revelado en curso, el nuevo lo reemplaza para
        // que no aplique uno viejo.
        let changes_look = (shown.style, shown.light) != (target.style, target.light);
        let reveal = !gpui_m3::MotionSettings::get(cx).reduced && (changes_look || self.pending_look.is_some());
        if reveal {
            let scheme = style::m3_scheme(&target);
            self.pending_look = Some((style, mode, scheme));
            gpui_m3::theme_reveal(scheme, !target.light, window, cx);
        } else {
            self.pending_look = None;
            self.skip_blend = false;
            style::set(style, mode);
            set_background(style, window);
        }
        cx.notify();
    }

    /// Cuando el revelado circular ya cambió el esquema de gpui-m3, Atic cambia sus colores.
    fn apply_pending_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((style, mode, scheme)) = self.pending_look else {
            return;
        };
        if gpui_m3::Theme::get(cx).scheme != scheme {
            return;
        }
        self.pending_look = None;
        self.skip_blend = true;
        style::set(style, mode);
        set_background(style, window);
    }

    /// Si cambió el estilo, el modo o el acento, la caja de texto se rehace con sus colores
    /// (conserva lo escrito y el foco). En Expressive, un cambio de acento o de modo sin
    /// revelado mezcla los colores del anterior al nuevo (`animate_scheme` en gpui-m3 y
    /// `style::begin_blend` en los colores propios de Atic).
    fn sync_style(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_appearance(window, cx);
        self.apply_pending_look(window, cx);
        let shown = style::t();
        style::set_accent(self.configs.active_accent(self.config_workspace()));
        let t = style::settled();
        if self.composer_style == (t.style, t.light, style::accent()) {
            if style::blending() {
                gpui_m3::motion::request_animation_frame(window);
            }
            return;
        }
        self.composer_style = (t.style, t.light, style::accent());
        let motion = gpui_m3::MotionSettings::get(cx);
        let animate = !self.skip_blend && !motion.reduced && self.pending_look.is_none() && t.style == style::Style::Expressive && shown.style == t.style;
        self.skip_blend = false;
        if animate {
            style::begin_blend(shown, gpui_m3::SCHEME_BLEND * motion.time_scale);
            gpui_m3::animate_scheme(style::m3_scheme(&t), !t.light, cx);
            gpui_m3::motion::request_animation_frame(window);
        } else {
            style::end_blend();
            style::apply_m3(cx);
        }
        self.refresh_editor_colors(cx);
        self.recolor_handoff_drafts(cx);
        let text = self.composer.read(cx).text().to_string();
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        self.composer = new_composer(&text, cx);
        if focused {
            self.focus_composer(window, cx);
        }
    }

    /// Cambia el acento del espacio (o del chat suelto) en el estilo de ahora;
    /// `None` vuelve al del estilo.
    fn set_accent_color(&mut self, color: Option<u32>, cx: &mut Context<Self>) {
        let Some(workspace) = self.config_workspace() else {
            return;
        };
        if self.configs.accent(workspace, self.configs.style) != color {
            self.configs.set_accent(workspace, self.configs.style, color);
        }
        cx.notify();
    }

    // --- Configuración -------------------------------------------------------------

    fn config(&self) -> ClaudeConfig {
        let mut config = self.config_workspace().map(|id| self.configs.get(id)).unwrap_or_default();
        // «Permitir todo» vale solo para la conversación a la vista y no se guarda (`permissions.rs`).
        if self.active.as_deref().is_some_and(permissions::allows_all) {
            config.permission_mode = "bypassPermissions".into();
        }
        config
    }

    /// De quién es la configuración que se ve y se cambia: del chat suelto
    /// visible (los chats sueltos tienen la suya) o del espacio activo.
    fn config_workspace(&self) -> Option<u64> {
        if self.in_loose_chat() {
            return Some(LOOSE);
        }
        self.active_workspace()
    }

    /// El modelo de la conversación visible (cada una tiene el suyo); sin
    /// conversación, el predeterminado del espacio.
    fn chat_model(&self) -> String {
        match self.active_chat() {
            Some(chat) => chat.chosen_model(&self.configs.get(chat.workspace)),
            None => self.config().model,
        }
    }

    /// El esfuerzo de la conversación visible o, sin conversación, el del espacio.
    fn chat_effort(&self) -> String {
        match self.active_chat() {
            Some(chat) => chat.chosen_effort(&self.configs.get(chat.workspace)),
            None => self.config().effort,
        }
    }

    /// Aplica al proceso de una conversación abierta su modelo y su esfuerzo si
    /// tiene otros (`syncChatSettings` de la referencia). Se marca como aplicado antes
    /// de pedirlo y se revierte si falla.
    fn sync_chat_settings(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        let Some(before) = chat.applied.clone().filter(|_| chat.live) else {
            return;
        };
        let config = self.configs.get(chat.workspace);
        let want = Applied { model: chat.chosen_model(&config), effort: chat.chosen_effort(&config) };
        let model = !config::same_model(&self.models, &want.model, &before.model);
        let effort = !want.effort.is_empty() && want.effort != before.effort;
        if !model && !effort {
            return;
        }
        chat.applied = Some(Applied {
            model: if model { want.model.clone() } else { before.model.clone() },
            effort: if effort { want.effort.clone() } else { before.effort.clone() },
        });
        // Si una petición falla se revierte solo lo que pedía: la otra puede
        // haberse aplicado (`agent.ts:770`).
        let revert = |key: String, before: Applied, field: Setting| {
            move |view: &mut Self, reply: Reply, _: &mut Context<Self>| {
                if let Err(error) = reply {
                    if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                        if let Some(applied) = chat.applied.as_mut() {
                            field.revert(applied, &before);
                        }
                    }
                    view.error = Some(tf("pill.code.mod.applyFailed", &[("error", &error)]));
                }
            }
        };
        if model {
            let id = (!want.model.is_empty()).then(|| want.model.clone());
            self.request("setModel", json!({ "key": key, "model": id }), cx, revert(key.to_string(), before.clone(), Setting::Model));
        }
        if effort {
            let settings = json!({ "effortLevel": want.effort });
            self.request("applyFlags", json!({ "key": key, "settings": settings }), cx, revert(key.to_string(), before, Setting::Effort));
        }
    }

    /// Cambia la configuración desde el chat (menús y composer): el modelo y el
    /// esfuerzo son los de la conversación visible y quedan además como
    /// predeterminados del espacio; lo demás se guarda en el espacio y se aplica
    /// a sus sesiones abiertas.
    fn set_config(&mut self, change: impl FnOnce(&mut ClaudeConfig), cx: &mut Context<Self>) {
        self.update_config(change, true, cx);
    }

    /// Cambia los valores por defecto del espacio (la página de ajustes): el
    /// modelo y el esfuerzo valen para las conversaciones nuevas, no la visible.
    fn set_defaults(&mut self, change: impl FnOnce(&mut ClaudeConfig), cx: &mut Context<Self>) {
        self.update_config(change, false, cx);
    }

    fn update_config(&mut self, change: impl FnOnce(&mut ClaudeConfig), for_chat: bool, cx: &mut Context<Self>) {
        let Some(workspace) = self.config_workspace() else {
            return;
        };
        let before = self.configs.get(workspace);
        let chat = self.active.clone().filter(|_| for_chat).filter(|key| self.chats.iter().any(|c| &c.key == key && c.workspace == workspace));
        // Lo que se ve en los menús: el modelo y el esfuerzo de la conversación.
        let mut shown = before.clone();
        if let Some(chat) = chat.as_ref().and_then(|key| self.chats.iter().find(|c| &c.key == key)) {
            shown.model = chat.chosen_model(&before);
            shown.effort = chat.chosen_effort(&before);
        }
        // «Permitir todo» es de la conversación a la vista y no se guarda: se muestra como su modo.
        let allowing_all = self.active.clone().filter(|key| permissions::allows_all(key));
        if allowing_all.is_some() {
            shown.permission_mode = "bypassPermissions".into();
        }
        let mut after = shown.clone();
        change(&mut after);
        if let Some(key) = allowing_all {
            if after.permission_mode == shown.permission_mode {
                after.permission_mode = before.permission_mode.clone();
            } else {
                // Eligió otro modo: «Permitir todo» termina, aunque sea el que ya estaba guardado.
                self.end_allow_all(Some(key.as_str()), cx);
            }
        }
        let (model, effort) = (after.model != shown.model, after.effort != shown.effort);
        if !model {
            after.model = before.model.clone();
        }
        if !effort {
            after.effort = before.effort.clone();
        }
        if let Some(chat) = chat.as_ref().and_then(|key| self.chats.iter_mut().find(|c| &c.key == key)) {
            if model {
                chat.want_model = Some(after.model.clone());
            }
            if effort {
                chat.want_effort = Some(after.effort.clone());
            }
        }
        if let Some(key) = chat.filter(|_| model || effort) {
            self.sync_chat_settings(&key, cx);
            cx.notify();
        }
        if after == before {
            return;
        }
        self.configs.set(workspace, after.clone());
        // El modo de permisos es uno para todos los proyectos (`Configs::permission_mode`): las
        // conversaciones abiertas de otros proyectos también lo reciben (no los subagentes,
        // que llevan el suyo, acotado).
        if after.permission_mode != before.permission_mode {
            self.end_allow_all(None, cx);
            let others: Vec<String> = self.chats.iter().filter(|c| c.live && c.workspace != workspace && c.acp.is_none() && c.delegation.is_none()).map(|c| c.key.clone()).collect();
            for key in others {
                self.fire("setPermissionMode", json!({ "key": key, "mode": after.permission_mode }), cx);
            }
            // A los subagentes, de este proyecto o de otro, el cambio solo les baja el modo.
            self.cap_children(&after.permission_mode, cx);
        }
        let live: Vec<String> = self.chats.iter().filter(|c| c.live && c.workspace == workspace).map(|c| c.key.clone()).collect();
        for key in live {
            let subagent = self.chats.iter().any(|c| c.key == key && c.delegation.is_some());
            if after.permission_mode != before.permission_mode && !subagent {
                self.fire("setPermissionMode", json!({ "key": key, "mode": after.permission_mode }), cx);
            }
            if after.thinking != before.thinking {
                self.fire("setThinking", json!({ "key": key, "on": after.thinking }), cx);
            }
            let flags = after.flags(Some(&before));
            if flags.as_object().is_some_and(|flags| !flags.is_empty()) {
                self.fire("applyFlags", json!({ "key": key, "settings": flags }), cx);
            }
            if after.remote_control != before.remote_control {
                let title = self.chats.iter().find(|c| c.key == key).map(|c| c.title.clone()).filter(|t| !chat::is_default_title(t));
                self.fire("remoteControl", json!({ "key": key, "enabled": after.remote_control, "name": title }), cx);
            }
        }
        cx.notify();
    }

    fn model_label(&self, id: &str) -> String {
        config::model_name(&self.models, id)
    }

    /// El modelo de la lista que corresponde a `current` (para el radio de los menús).
    fn current_model(&self, current: &str) -> Option<&str> {
        config::current_model(&self.models, current)
    }

    // --- Archivos y cambios -----------------------------------------------------------

    fn changed_files(&self) -> usize {
        self.repos.iter().map(|r| r.files.len()).sum()
    }

    /// Los botones Cambios y Archivos (y sus atajos): saltan a su pestaña del panel
    /// derecho y lo abren; si ya está a la vista, lo cierran.
    fn toggle_side(&mut self, side: Side, cx: &mut Context<Self>) {
        self.set_side(panel::toggled(self.side, side), cx);
    }

    /// Abre un archivo: en el editor, o su diff en el visor si se pide y git lo tiene.
    /// Si git falló en su repositorio, avisa con un aviso en vez de caer al editor en silencio.
    fn open_doc(&mut self, path: PathBuf, show_diff: bool, cx: &mut Context<Self>) {
        if show_diff {
            if let Some(error) = self.git_error_for(&path) {
                self.show_toast(tf("pill.code.view.gitDiffFailed", &[("error", &error)]), cx);
            }
            self.next_doc += 1;
            let doc = Doc::load(self.next_doc, &path, true);
            if doc.show_diff {
                self.sync_panel_owner(cx);
                self.doc = Some(doc);
                self.set_side(Some(Side::Diff), cx);
                self.active_file = Some(path);
                cx.notify();
                return;
            }
        }
        self.open_file(path, cx);
    }

    /// Por qué git no leyó el repositorio que contiene a `path`, si falló.
    fn git_error_for(&self, path: &Path) -> Option<String> {
        self.repos
            .iter()
            .filter(|r| r.is_repo && r.error.is_some() && path.starts_with(&r.root))
            .max_by_key(|r| r.root.as_os_str().len())
            .and_then(|r| r.error.clone())
    }

    /// Las carpetas contra las que se leen las rutas que escribe Claude: las del espacio de
    /// la conversación visible (o la carpeta de los chats sueltos).
    fn ref_roots(&self) -> Vec<PathBuf> {
        let workspace = self.active_chat().map(|c| c.workspace).or_else(|| self.workspaces.active().map(|w| w.id));
        match workspace {
            Some(LOOSE) => loose_dir().into_iter().collect(),
            Some(id) => self.workspaces.get(id).map(|w| w.folders.clone()).unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// Abre en el visor el `código` en línea de una respuesta (`src/x.rs:42`).
    /// Un archivo adjunto de un mensaje enviado: se ve en el panel si es texto o imagen y,
    /// si no (un PDF, un Word), lo abre su app.
    fn open_attached(&mut self, text: &str, cx: &mut Context<Self>) {
        match files::resolve_ref(text, &self.ref_roots()) {
            Some(path) if editor::is_image(&path) || editor::read_text(&path).is_ok() => self.open_file(path, cx),
            Some(path) => {
                if let Err(error) = crate::paths::open(&path) {
                    self.show_toast(tf("pill.code.fileMenu.openFailed", &[("error", &error)]), cx);
                }
            }
            None => self.show_toast(tf("pill.code.mod.notFound", &[("path", &text)]), cx),
        }
    }

    /// Abre en el visor el `código` en línea de una respuesta (`src/x.rs:42`): el texto
    /// y las imágenes van al panel; las carpetas y lo que el visor no muestra (un PDF,
    /// un binario), a su app. La línea se respeta cuando hay visor.
    fn open_ref(&mut self, text: &str, cx: &mut Context<Self>) {
        // Se copia a `String`: `split_path_col` presta de `text` y `cx` se usa mutable después.
        let (path, line, _) = files::split_path_col(text.trim());
        let path = path.to_string();
        match files::resolve_path(&path, &self.ref_roots()) {
            Some(resolved) if resolved.is_dir() => {
                if let Err(error) = crate::paths::open(&resolved) {
                    self.show_toast(tf("pill.code.fileMenu.openFailed", &[("error", &error)]), cx);
                }
            }
            Some(resolved) if editor::is_image(&resolved) || editor::read_text(&resolved).is_ok() => match line {
                Some(line) => self.open_file_at(resolved, line, cx),
                None => self.open_file(resolved, cx),
            },
            Some(resolved) => {
                if let Err(error) = crate::paths::open(&resolved) {
                    self.show_toast(tf("pill.code.fileMenu.openFailed", &[("error", &error)]), cx);
                }
            }
            None => self.show_toast(tf("pill.code.mod.notFound", &[("path", &path)]), cx),
        }
    }

    fn watch_changes(&mut self, cx: &mut Context<Self>) {
        self.refresh_changes(cx);
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(CHANGES_EVERY).await;
            let alive = this.update(cx, |view, cx| {
                if view.window_active {
                    view.refresh_changes(cx);
                }
                view.recheck_claude(cx);
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    /// Actualiza git ya, con el spinner del panel (el botón y el fin de cada respuesta).
    fn refresh_changes_now(&mut self, cx: &mut Context<Self>) {
        self.refreshing = true;
        self.refresh_changes(cx);
        cx.notify();
    }

    fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        // En un chat sin proyecto no hay cambios que mostrar (ni los del proyecto de la barra).
        if self.in_loose_chat() {
            self.repos.clear();
            self.refreshing = false;
            return;
        }
        let Some(workspace) = self.workspaces.active() else {
            self.refreshing = false;
            return;
        };
        let folders = workspace.folders.clone();
        let id = workspace.id;
        let scan = cx.background_executor().spawn(async move { git::status(&folders) });
        cx.spawn(async move |this, cx| {
            let repos = scan.await;
            let _ = this.update(cx, |view, cx| {
                // Sin cambios no se redibuja: el sondeo no despierta la ventana entera.
                let mut changed = std::mem::take(&mut view.refreshing);
                if view.active_workspace() == Some(id) && !view.in_loose_chat() && view.repos != repos {
                    view.repos = repos;
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Arma el índice de archivos del espacio si no está o es de otras carpetas.
    fn ensure_index(&mut self, cx: &mut Context<Self>) {
        let Some(roots) = self.workspaces.active().map(|w| w.folders.clone()) else {
            return;
        };
        if self.indexing || self.file_index.as_ref().is_some_and(|(of, _)| *of == roots) {
            return;
        }
        self.indexing = true;
        let scan_roots = roots.clone();
        let scan = cx.background_executor().spawn(async move { files::index(&scan_roots) });
        cx.spawn(async move |this, cx| {
            let found = scan.await;
            let _ = this.update(cx, |view, cx| {
                view.indexing = false;
                if view.workspaces.active().is_some_and(|w| w.folders == roots) {
                    view.file_index = Some((roots, Arc::new(found)));
                    // Una @ escrita mientras se armaba el índice ya puede mostrar archivos.
                    if view.mention.is_some() {
                        view.update_mention(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Qué parte de lo aplicado pide una petición de `sync_chat_settings`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Setting {
    Model,
    Effort,
}

impl Setting {
    /// Devuelve a `applied` solo el valor de esta parte.
    fn revert(self, applied: &mut Applied, before: &Applied) {
        match self {
            Setting::Model => applied.model = before.model.clone(),
            Setting::Effort => applied.effort = before.effort.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn de_sesion(key: &str, session: &str, live: bool, busy: bool) -> Chat {
        let mut chat = Chat::new(key.into(), 1, PathBuf::new());
        chat.session_id = Some(session.into());
        chat.live = live;
        chat.busy = busy;
        chat
    }

    #[test]
    fn lo_que_el_usuario_espera_se_dibuja_al_tiro_aunque_no_se_vea() {
        for event in ["permission", "permission_cancel", "result", "error", "closed", "notice", "session", "turn", "external", "fatal"] {
            assert_eq!(redraw_for(event, Seen::Hidden), Redraw::Now, "{event}");
        }
    }

    #[test]
    fn los_demas_eventos_se_agrupan_segun_se_vean() {
        assert_eq!(redraw_for("assistant", Seen::Shown), Redraw::Soon);
        assert_eq!(redraw_for("assistant", Seen::Kin), Redraw::Later);
        assert_eq!(redraw_for("user", Seen::Hidden), Redraw::Later);
        assert_eq!(redraw_for("stream", Seen::Shown), Redraw::Stream);
        assert_eq!(redraw_for("stream", Seen::Kin), Redraw::Later);
        assert_eq!(redraw_for("stream", Seen::Hidden), Redraw::Skip);
    }

    #[test]
    fn un_subagente_de_lo_que_se_ve_no_cuenta_como_oculto() {
        fn parent_of(key: &str) -> Option<&'static str> {
            match key {
                "nieto" => Some("hijo"),
                "hijo" => Some("padre"),
                "enredado" => Some("enredado"),
                _ => None,
            }
        }
        let shown = ["padre".to_string()];
        assert_eq!(seen_of("padre", &shown, None, parent_of), Seen::Shown);
        assert_eq!(seen_of("otro", &shown, Some("otro"), parent_of), Seen::Shown);
        assert_eq!(seen_of("hijo", &shown, None, parent_of), Seen::Kin);
        assert_eq!(seen_of("nieto", &shown, None, parent_of), Seen::Kin);
        assert_eq!(seen_of("otro", &shown, None, parent_of), Seen::Hidden);
        assert_eq!(seen_of("enredado", &shown, None, parent_of), Seen::Hidden);
    }

    #[test]
    fn un_redibujo_ya_armado_cubre_los_que_llegan_despues() {
        let now = std::time::Instant::now();
        let later = now + Duration::from_millis(500);
        assert!(needs_timer(None, now));
        assert!(!needs_timer(Some(now), now));
        assert!(!needs_timer(Some(now), later));
        // Uno más urgente que el armado sí necesita el suyo.
        assert!(needs_timer(Some(later), now));
    }

    #[test]
    fn avisa_cuando_el_proximo_mensaje_compactara() {
        // Sin umbral o con un agente ACP, nada que avisar.
        assert_eq!(compact_ahead(0, Some(500_000), true, false), None);
        assert_eq!(compact_ahead(300_000, Some(500_000), false, false), None);
        assert_eq!(compact_ahead(300_000, None, true, false), None);
        // Lejos del umbral, tampoco.
        assert_eq!(compact_ahead(300_000, Some(200_000), true, false), None);
        // Al 90 % o más, el próximo mensaje podría cruzarlo.
        assert_eq!(compact_ahead(300_000, Some(270_000), true, false), Some(CompactAhead::Soon { left: 30_000 }));
        // Pasado el umbral, se compacta al terminar el turno; recién compactada, no se repite.
        assert_eq!(compact_ahead(300_000, Some(310_000), true, false), Some(CompactAhead::AfterTurn));
        assert_eq!(compact_ahead(300_000, Some(310_000), true, true), None);
    }

    #[test]
    fn una_sesion_retomada_con_otra_clave_no_queda_sin_chat() {
        // Lo del 2026-11-11: la pill reinició, ya tenía un chat de la sesión (sin proceso) y la
        // que seguía trabajando en el proceso del agente se saltaba. Ahora la retomada lo reemplaza.
        assert_eq!(twin_plan(false, false, true), Twin::Replace);
        assert_eq!(twin_plan(false, false, false), Twin::Replace);
        // Dos procesos de la misma sesión: se cierra el libre, nunca uno que trabaja.
        assert_eq!(twin_plan(true, false, false), Twin::CloseAdopted);
        assert_eq!(twin_plan(true, true, false), Twin::CloseAdopted);
        assert_eq!(twin_plan(true, false, true), Twin::Replace);
        assert_eq!(twin_plan(true, true, true), Twin::Both);
    }

    #[test]
    fn al_enviar_no_se_abre_un_segundo_proceso_de_la_misma_sesion() {
        let mut chats = vec![de_sesion("c3-vieja", "s1", true, true), de_sesion("c1-nueva", "s1", false, false), de_sesion("c2", "s2", true, false)];
        assert_eq!(live_twin(&chats, "c1-nueva"), Some(("c3-vieja".to_string(), true)), "la otra trabaja");
        chats[0].busy = false;
        assert_eq!(live_twin(&chats, "c1-nueva"), Some(("c3-vieja".to_string(), false)), "la otra está libre: se cierra");
        // Ya vivo, u otra sesión, o la otra sin proceso: nada que cerrar.
        assert_eq!(live_twin(&chats, "c3-vieja"), None);
        assert_eq!(live_twin(&chats, "c2"), None);
        chats[0].live = false;
        assert_eq!(live_twin(&chats, "c1-nueva"), None);
    }

    fn espacios_de_prueba() -> (Workspaces, u64, PathBuf, PathBuf) {
        // En tests, guardar espacios escribe en una carpeta temporal, no en los datos reales.
        let mut spaces = Workspaces::default();
        let proyecto = PathBuf::from("/trabajo/dashboard-hvar");
        let id = spaces.create(vec![proyecto.clone()]);
        let suelta = loose_dir().expect("carpeta suelta en tests");
        (spaces, id, proyecto, suelta)
    }

    fn guardada(id: &str, agent: Option<&'static str>) -> SessionInfo {
        SessionInfo { session_id: id.into(), title: "Rama actual y estado".into(), modified: None, branch: None, agent }
    }

    #[test]
    fn una_sesion_de_proyecto_no_se_retoma_como_suelta() {
        // El incidente: el saludo traía la carpeta de los chats sueltos para una sesión de
        // proyecto. Se corrige con el espacio y la carpeta del proyecto.
        let (spaces, proyecto, dir, suelta) = espacios_de_prueba();
        let mut history = HashMap::new();
        history.insert(proyecto, vec![guardada("s1", None)]);
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &suelta, Some("s1")), Some((proyecto, dir)));
    }

    #[test]
    fn con_la_carpeta_buena_no_hay_que_corregir() {
        let (spaces, proyecto, dir, _) = espacios_de_prueba();
        let mut history = HashMap::new();
        history.insert(proyecto, vec![guardada("s1", None)]);
        // La carpeta del proyecto vale tal cual, aunque la sesión sea conocida.
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &dir, Some("s1")), None);
        // Y una sesión suelta sigue suelta con su carpeta.
        let mut history = HashMap::new();
        history.insert(LOOSE, vec![guardada("suelta-1", None)]);
        let suelta = loose_dir().expect("carpeta suelta en tests");
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &suelta, Some("suelta-1")), None);
    }

    #[test]
    fn una_sesion_desconocida_con_carpeta_suelta_no_se_mueve() {
        let (spaces, proyecto, _, suelta) = espacios_de_prueba();
        let mut history = HashMap::new();
        history.insert(proyecto, vec![guardada("s1", None)]);
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &suelta, Some("otra")), None);
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &suelta, None), None);
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &suelta, Some("")), None);
    }

    #[test]
    fn la_abierta_manda_sobre_el_historial() {
        // El gemelo ya abierto en su proyecto gana, aunque el saludo traiga la suelta.
        let (mut spaces, proyecto, dir, suelta) = espacios_de_prueba();
        let otro_dir = PathBuf::from("/trabajo/otro");
        let otro = spaces.create(vec![otro_dir]);
        let mut history = HashMap::new();
        history.insert(otro, vec![guardada("s1", None)]);
        let mut abierto = Chat::new("c1".into(), proyecto, dir.clone());
        abierto.session_id = Some("s1".into());
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, std::slice::from_ref(&abierto), &suelta, Some("s1")), Some((proyecto, dir)));
    }

    #[test]
    fn un_gemelo_suelto_no_tapa_al_proyecto() {
        // El gemelo abierto también vino con la carpeta suelta: manda el historial.
        let (spaces, proyecto, dir, suelta) = espacios_de_prueba();
        let mut history = HashMap::new();
        history.insert(proyecto, vec![guardada("s1", None)]);
        let mut gemelo = Chat::new("c-vieja".into(), LOOSE, suelta.clone());
        gemelo.session_id = Some("s1".into());
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, std::slice::from_ref(&gemelo), &suelta, Some("s1")), Some((proyecto, dir)));
    }

    #[test]
    fn una_sesion_acp_de_proyecto_tambien_se_corrige() {
        let (spaces, proyecto, dir, suelta) = espacios_de_prueba();
        let mut history = HashMap::new();
        history.insert(proyecto, vec![guardada("sc", Some("codex"))]);
        assert_eq!(CodeView::fixed_session_place(&spaces, &history, &[], &suelta, Some("sc")), Some((proyecto, dir)));
    }

    #[test]
    fn las_hijas_siguen_al_chat_que_reemplaza_a_su_madre() {
        let mut chats = vec![de_sesion("c1-nueva", "s1", false, false), de_sesion("c4", "s4", true, true), de_sesion("c5", "s5", true, true)];
        let tag = |parent: &str, root: &str| delegate::Delegation::from_tag(&json!({ "parent": parent, "root": root, "depth": 1, "backend": "claude", "wake": true }));
        chats[1].delegation = tag("c1-nueva", "c1-nueva");
        chats[2].delegation = tag("c4", "c1-nueva");
        assert!(chats[1].delegation.is_some() && chats[2].delegation.is_some());
        assert_eq!(hand_over_children(&mut chats, "c1-nueva", "c3-vieja"), vec!["c4".to_string()]);
        let d4 = chats[1].delegation.as_ref().unwrap();
        assert_eq!((d4.parent.as_str(), d4.root.as_str()), ("c3-vieja", "c3-vieja"));
        let d5 = chats[2].delegation.as_ref().unwrap();
        assert_eq!((d5.parent.as_str(), d5.root.as_str()), ("c4", "c3-vieja"), "la nieta cambia de raíz, no de madre");
    }

    #[test]
    fn cerrar_un_agente_desenganchado_lo_corta_en_el_proceso_del_agente() {
        let mut chat = Chat::new("c7".into(), 1, PathBuf::new());
        chat.acp = Some("opencode");
        chat.live = true;
        assert_eq!(close_request(&chat), Some(Close::Session));
        // Se cortó la conexión: el agente sigue allá y volvería con el próximo saludo.
        chat.live = false;
        assert_eq!(close_request(&chat), Some(Close::Agent));
        // Una de Claude sin proceso no tiene nada que cerrar.
        chat.acp = None;
        assert_eq!(close_request(&chat), None);
    }

    #[test]
    fn ctrl_tab_da_la_vuelta_por_las_conversaciones() {
        let keys: Vec<String> = ["a", "b", "c"].iter().map(|k| k.to_string()).collect();
        assert_eq!(cycled(&keys, Some("a"), true).as_deref(), Some("b"));
        assert_eq!(cycled(&keys, Some("c"), true).as_deref(), Some("a"));
        assert_eq!(cycled(&keys, Some("a"), false).as_deref(), Some("c"));
        // Sin una a la vista, la primera o la última; con una sola, a ninguna.
        assert_eq!(cycled(&keys, None, true).as_deref(), Some("a"));
        assert_eq!(cycled(&keys, Some("x"), false).as_deref(), Some("c"));
        assert_eq!(cycled(&keys[..1], Some("a"), true), None);
        assert_eq!(cycled(&[], None, true), None);
    }

    #[test]
    fn la_barra_abre_el_menu_al_comienzo_de_una_palabra() {
        assert_eq!(slash_opens_menu("/"), Some(""));
        assert_eq!(slash_opens_menu("revisa esto /"), Some("revisa esto "));
        assert_eq!(slash_opens_menu("uno\n/"), Some("uno\n"));
        assert_eq!(slash_opens_menu("src/"), None);
        assert_eq!(slash_opens_menu("hola"), None);
    }

    #[test]
    fn solo_se_reinicia_la_conversacion_vacia_y_abierta() {
        let mut chat = Chat::new("k".into(), 1, PathBuf::new());
        assert!(!CodeView::is_idle_chat(&chat), "sin proceso no hay nada que reiniciar");
        chat.live = true;
        assert!(CodeView::is_idle_chat(&chat));
        chat.session_id = Some("s".into());
        assert!(!CodeView::is_idle_chat(&chat), "una sesión guardada no se pierde");
        chat.session_id = None;
        chat.push_user("hola", Vec::new());
        assert!(!CodeView::is_idle_chat(&chat));
    }

    #[test]
    fn una_peticion_fallida_revierte_solo_su_parte() {
        let before = Applied { model: "opus".into(), effort: "low".into() };
        // El modelo se aplicó y el esfuerzo falló: el modelo nuevo se conserva.
        let mut applied = Applied { model: "sonnet".into(), effort: "high".into() };
        Setting::Effort.revert(&mut applied, &before);
        assert_eq!(applied, Applied { model: "sonnet".into(), effort: "low".into() });
        Setting::Model.revert(&mut applied, &before);
        assert_eq!(applied, before);
    }

    #[test]
    fn el_texto_que_se_manda_con_adjuntos() {
        assert_eq!(compose_message("hola", None, &[], false), "hola");
        // Solo imágenes: el texto por defecto de la referencia.
        assert_eq!(compose_message("", None, &[], true), "Mira la imagen adjunta.");
        assert_eq!(compose_message("", None, &["src/a.rs".into()], true), "Revisa los archivos adjuntos.\n\n(Archivos adjuntos: @src/a.rs)");
        assert_eq!(compose_message("mira", None, &["a.rs".into(), "b.rs".into()], false), "mira\n\n(Archivos adjuntos: @a.rs @b.rs)");
        // El contexto del editor va antes de los adjuntos, y solo con texto escrito.
        let note = Some("(Contexto: @src/a.rs, líneas 3-9)");
        assert_eq!(compose_message("explica", note, &[], false), "explica\n\n(Contexto: @src/a.rs, líneas 3-9)");
        assert_eq!(compose_message("explica", note, &["b.rs".into()], false), "explica\n\n(Contexto: @src/a.rs, líneas 3-9)\n\n(Archivos adjuntos: @b.rs)");
        assert_eq!(compose_message("", note, &[], true), "Mira la imagen adjunta.");
    }

    #[test]
    fn el_texto_pegado_va_en_su_bloque() {
        let big = vec!["a".to_string()];
        assert_eq!(compose_message_with("mira", None, &[], false, &big), "mira\n\n<texto pegado>\na\n</texto pegado>");
        // Sin texto escrito, el mensaje es solo el bloque; los saltos finales no sobran.
        assert_eq!(compose_message_with("", None, &[], false, &["x\ny\n".to_string()]), "<texto pegado>\nx\ny\n</texto pegado>");
        // Con adjuntos, el bloque queda al final; dos pegados, dos bloques.
        let two = vec!["uno".to_string(), "dos".to_string()];
        assert_eq!(
            compose_message_with("ve", None, &["a.rs".into()], false, &two),
            "ve\n\n(Archivos adjuntos: @a.rs)\n\n<texto pegado>\nuno\n</texto pegado>\n\n<texto pegado>\ndos\n</texto pegado>"
        );
        // Sin pegados es igual que `compose_message`.
        assert_eq!(compose_message_with("hola", None, &[], false, &[]), compose_message("hola", None, &[], false));
    }

    #[test]
    fn los_archivos_adjuntos_se_separan_del_mensaje() {
        let files = vec!["docs/Informe final.pdf".to_string(), "/Users/c/b.rs".to_string()];
        let message = compose_message("mira esto", None, &files, false);
        assert_eq!(split_attached_files(&message), ("mira esto", files.clone()));
        // Solo archivos: el texto por defecto no se muestra.
        let only = compose_message("", None, &files[..1], false);
        assert_eq!(split_attached_files(&only), ("", vec!["docs/Informe final.pdf".to_string()]));
        // Un paréntesis del usuario no es una lista, y sin lista el mensaje queda igual.
        assert_eq!(split_attached_files("¿qué es (esto)?"), ("¿qué es (esto)?", Vec::new()));
        // Con un pegado guardado al final, la lista queda antes.
        let saved = with_pasted_refs(message, &[("/tmp/pegado-1.md".to_string(), 30)]);
        let (shown, refs) = split_pasted_refs(&saved);
        assert_eq!((split_attached_files(shown).0, refs.len()), ("mira esto", 1));
    }

    #[test]
    fn una_cita_va_al_comienzo_y_se_separa_del_mensaje() {
        let quotes = vec!["> uno\n> dos".to_string(), "> tres".to_string()];
        let message = with_quotes(&quotes, "¿y esto?".into());
        assert_eq!(message, "> uno\n> dos\n>\n> tres\n\n¿y esto?");
        let (quote, rest) = split_quote(&message);
        assert_eq!((quote.as_deref(), rest), (Some("uno\ndos\n\ntres"), "¿y esto?"));
        // Sin cita, el mensaje queda igual; una cita sola no deja resto.
        assert_eq!(split_quote("hola"), (None, "hola"));
        assert_eq!(split_quote("> solo"), (Some("solo".into()), ""));
        assert_eq!(typed_prompt(&message), "¿y esto?");
    }

    #[test]
    fn lo_escrito_se_recupera_del_mensaje_compuesto() {
        let note = Some("(Contexto: @src/a.rs, líneas 3-9)");
        let pasted = vec!["log\nlargo".to_string()];
        assert_eq!(typed_prompt("hola"), "hola");
        assert_eq!(typed_prompt(&compose_message("mira", None, &["a.rs".into(), "b.rs".into()], false)), "mira");
        assert_eq!(typed_prompt(&compose_message("explica", note, &["b.rs".into()], false)), "explica");
        assert_eq!(typed_prompt(&compose_message_with("analiza", note, &["b.rs".into()], false, &pasted)), "analiza");
        assert_eq!(typed_prompt(&compose_message_with("", None, &[], false, &pasted)), "");
        // Un paréntesis del propio usuario al final no se confunde con la lista de adjuntos.
        assert_eq!(typed_prompt("¿qué es (esto)?"), "¿qué es (esto)?");
    }

    #[test]
    fn el_pegado_largo_se_vuelve_adjunto() {
        assert!(!is_long_paste("una línea corta"));
        assert!(is_long_paste(&"x".repeat(PASTE_MIN_CHARS)));
        assert!(is_long_paste(&"l\n".repeat(PASTE_MIN_LINES)));
        assert!(!is_long_paste(&"l\n".repeat(PASTE_MIN_LINES - 1)));
    }

    #[test]
    fn el_umbral_del_pegado_largo_es_de_20_lineas_o_2000_caracteres() {
        assert_eq!((PASTE_MIN_LINES, PASTE_MIN_CHARS), (20, 2000));
        assert!(is_long_paste(&"l\n".repeat(20)));
        assert!(!is_long_paste(&"l\n".repeat(19)));
        assert!(!is_long_paste(&"x".repeat(1999)));
    }

    #[test]
    fn el_pegado_largo_se_guarda_con_su_nombre_y_sin_pisar_otro() {
        assert_eq!(pasted_file_name("2026-11-17-101500", 2), "pegado-2026-11-17-101500-2.md");
        let dir = std::env::temp_dir().join(format!("atic-pegados-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = save_pasted(&dir, "2026-11-17-101500", 1, "uno").unwrap();
        let second = save_pasted(&dir, "2026-11-17-101500", 1, "dos").unwrap();
        assert!(first.ends_with("pegado-2026-11-17-101500-1.md"));
        assert!(second.ends_with("pegado-2026-11-17-101500-2.md"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "uno");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn el_mensaje_nombra_el_pegado_guardado_en_vez_de_llevarlo() {
        let path = "/datos/Application Support/code-attachments/c1/pegado-x-1.md";
        let saved = vec![(path.to_string(), 120)];
        let text = with_pasted_refs(compose_message_with("analiza", None, &["a.rs".into()], false, &[]), &saved);
        assert_eq!(text, format!("analiza\n\n(Archivos adjuntos: @a.rs)\n\n(Texto pegado adjunto: \"{path}\", 120 líneas)"));
        let (rest, refs) = split_pasted_refs(&text);
        assert_eq!(rest, "analiza\n\n(Archivos adjuntos: @a.rs)");
        assert_eq!(refs, vec![PastedRef { path: PathBuf::from(path), lines: 120 }]);
        assert_eq!(typed_prompt(&text), "analiza");
        // Solo pegados: el mensaje es la referencia, y lo escrito queda vacío.
        let two = vec![("/a/pegado-1.md".to_string(), 20), ("/a/pegado-2.md".to_string(), 30)];
        let only = with_pasted_refs(String::new(), &two);
        let (rest, refs) = split_pasted_refs(&only);
        assert_eq!((rest, refs.len()), ("", 2));
        assert_eq!(refs[1].lines, 30);
        assert_eq!(typed_prompt(&only), "");
        // Un texto que solo se parece no se toma por pegado.
        assert!(split_pasted_refs("(Texto pegado adjunto: sin comillas, 3 líneas)").1.is_empty());
    }

    #[test]
    fn las_flechas_recorren_los_mensajes_enviados() {
        // Sin mensajes, ↑ no hace nada.
        assert_eq!(recall_step(None, 0, true), None);
        assert_eq!(recall_step(None, 3, true), Some(Some(0)));
        assert_eq!(recall_step(Some(0), 3, true), Some(Some(1)));
        // Ya en el más viejo, ↑ se queda.
        assert_eq!(recall_step(Some(2), 3, true), None);
        // ↓ retrocede y, pasado el más nuevo, devuelve lo que se escribía.
        assert_eq!(recall_step(Some(2), 3, false), Some(Some(1)));
        assert_eq!(recall_step(Some(0), 3, false), Some(None));
        // Sin navegar, ↓ no hace nada.
        assert_eq!(recall_step(None, 3, false), None);
    }

    /// GPUI de crates.io solo recibe archivos: el texto de otra app lo agrega `vendor/`.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn el_texto_de_otra_app_llega_a_quien_lo_acepta(cx: &mut gpui::TestAppContext) {
        use gpui::{ExternalText, FileDropEvent};

        struct Target(Vec<String>);
        impl Render for Target {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                gpui::div().size_full().on_drop(cx.listener(|view: &mut Self, text: &ExternalText, _, _| view.0.push(text.0.to_string())))
            }
        }

        let (target, cx) = cx.add_window_view(|_, _| Target(Vec::new()));
        cx.run_until_parked();
        let position = gpui::point(px(20.), px(20.));
        let text = ExternalText("hola\nñandú".into());
        // Salir de la ventana lo cancela.
        cx.simulate_event(FileDropEvent::TextEntered { position, text: text.clone() });
        cx.simulate_event(FileDropEvent::Exited);
        cx.simulate_event(FileDropEvent::Submit { position });
        assert!(target.read_with(cx, |view, _| view.0.is_empty()));
        // Soltado, llega entero y una sola vez.
        cx.simulate_event(FileDropEvent::TextEntered { position, text });
        cx.simulate_event(FileDropEvent::Pending { position });
        cx.simulate_event(FileDropEvent::Submit { position });
        cx.simulate_event(FileDropEvent::Exited);
        assert_eq!(target.read_with(cx, |view, _| view.0.clone()), ["hola\nñandú"]);
    }

    #[test]
    fn insertar_agrega_al_final_del_borrador() {
        assert_eq!(append_draft("", "/review "), "/review ");
        assert_eq!(append_draft("mira esto", "Usa el subagente x para "), "mira esto Usa el subagente x para ");
        assert_eq!(append_draft("hola ", "/design "), "hola /design ");
        assert_eq!(append_draft("dos\n", "/compact"), "dos\n/compact");
    }

    #[test]
    fn la_linea_de_estado_como_en_la_referencia() {
        assert_eq!(status_line("Opus 4.5", Some((50_000, 200_000)), 0.4567, Some(12_340)), "Opus 4.5 · contexto 25% · $0.46 · 12.3 s");
        assert_eq!(status_line("Predeterminado", None, 0., None), "Predeterminado · contexto 0% · $0.00");
    }

    #[test]
    fn las_inactivas_por_mucho_rato_se_cierran() {
        use std::time::{Duration, Instant};
        let now = Instant::now() + Duration::from_secs(3600);
        let ago = |min: u64| now - Duration::from_secs(min * 60);
        let live = vec![
            ("vieja".to_string(), ago(20), true),
            ("reciente".to_string(), ago(5), true),
            ("trabajando".to_string(), ago(40), false),
            ("a-la-vista".to_string(), ago(30), true),
        ];
        let shown = vec!["a-la-vista".to_string()];
        assert_eq!(idle_expired(&live, &shown, now, IDLE_CLOSE), vec!["vieja"]);
    }

    fn lista_para_compactar() -> CompactProbe {
        CompactProbe {
            enabled: true,
            claude: true,
            live: true,
            in_use: false,
            queued: 0,
            context: Some((120_000, 1_000_000)),
            idle: COMPACT_IDLE_AFTER,
            done: false,
            ends_compacted: false,
            closing: false,
        }
    }

    #[test]
    fn una_conversacion_grande_e_inactiva_se_compacta() {
        assert!(compact_when_idle(&lista_para_compactar(), COMPACT_IDLE_AFTER));
        // Aún no pasa el rato: el caché sigue siendo útil para el usuario.
        let reciente = CompactProbe { idle: COMPACT_IDLE_AFTER - Duration::from_secs(1), ..lista_para_compactar() };
        assert!(!compact_when_idle(&reciente, COMPACT_IDLE_AFTER));
    }

    #[test]
    fn no_se_compacta_si_el_ajuste_esta_apagado_ni_en_agentes_acp() {
        assert!(!compact_when_idle(&CompactProbe { enabled: false, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
        assert!(!compact_when_idle(&CompactProbe { claude: false, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
    }

    #[test]
    fn no_se_compacta_con_algo_en_curso_o_sin_sesion_viva() {
        assert!(!compact_when_idle(&CompactProbe { live: false, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
        assert!(!compact_when_idle(&CompactProbe { in_use: true, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
        assert!(!compact_when_idle(&CompactProbe { queued: 1, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
        assert!(!compact_when_idle(&CompactProbe { closing: true, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
    }

    #[test]
    fn se_compacta_una_sola_vez_por_periodo_inactivo() {
        assert!(!compact_when_idle(&CompactProbe { done: true, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
        // Si lo último ya fue una compactación, tampoco.
        assert!(!compact_when_idle(&CompactProbe { ends_compacted: true, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
    }

    #[test]
    fn solo_compensa_compactar_un_contexto_grande() {
        // Por porcentaje del máximo (40 %) o por tokens (80 000).
        assert!(context_is_big(Some((80_000, 1_000_000))));
        assert!(context_is_big(Some((40_000, 100_000))));
        assert!(!context_is_big(Some((39_000, 100_000))));
        assert!(!context_is_big(Some((79_999, 1_000_000))));
        assert!(!context_is_big(None));
        // Un máximo en cero no divide ni compacta por porcentaje.
        assert!(!context_is_big(Some((10, 0))));
        assert!(!compact_when_idle(&CompactProbe { context: Some((10_000, 200_000)), ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
        assert!(!compact_when_idle(&CompactProbe { context: None, ..lista_para_compactar() }, COMPACT_IDLE_AFTER));
    }

    fn pasada_del_umbral() -> AutoCompactProbe {
        AutoCompactProbe { threshold: 200_000, claude: true, live: true, in_use: false, queued: 0, used: Some(210_000), ends_compacted: false, closing: false }
    }

    #[test]
    fn se_compacta_al_pasar_el_umbral_elegido() {
        assert!(compact_over_threshold(&pasada_del_umbral()));
        // Justo en el umbral ya cuenta; por debajo, no.
        assert!(compact_over_threshold(&AutoCompactProbe { used: Some(200_000), ..pasada_del_umbral() }));
        assert!(!compact_over_threshold(&AutoCompactProbe { used: Some(199_999), ..pasada_del_umbral() }));
        // Sin dato de contexto, no se adivina.
        assert!(!compact_over_threshold(&AutoCompactProbe { used: None, ..pasada_del_umbral() }));
    }

    #[test]
    fn no_se_compacta_por_umbral_apagado_en_uso_ni_en_agentes_acp() {
        assert!(!compact_over_threshold(&AutoCompactProbe { threshold: 0, ..pasada_del_umbral() }));
        assert!(!compact_over_threshold(&AutoCompactProbe { claude: false, ..pasada_del_umbral() }));
        assert!(!compact_over_threshold(&AutoCompactProbe { live: false, ..pasada_del_umbral() }));
        assert!(!compact_over_threshold(&AutoCompactProbe { in_use: true, ..pasada_del_umbral() }));
        assert!(!compact_over_threshold(&AutoCompactProbe { queued: 1, ..pasada_del_umbral() }));
        assert!(!compact_over_threshold(&AutoCompactProbe { closing: true, ..pasada_del_umbral() }));
    }

    #[test]
    fn tras_compactar_no_se_repite_hasta_el_siguiente_turno() {
        // Si la compactación no bajó del umbral, espera: no la repite en bucle.
        assert!(!compact_over_threshold(&AutoCompactProbe { ends_compacted: true, ..pasada_del_umbral() }));
    }

    #[test]
    fn la_compactacion_se_reconoce_aunque_el_turno_deje_marcas_despues() {
        use chat::Item;
        assert!(!ends_compacted(&[]));
        assert!(ends_compacted(&[Item::Text("hola".into()), Item::Compact]));
        // El resumen del turno y el aviso de la compactación no cuentan.
        assert!(ends_compacted(&[Item::Compact, Item::Notice { text: "aviso".into(), error: false }, Item::Turn("1.0 s".into())]));
        // Con actividad después, ya no termina en compactación.
        assert!(!ends_compacted(&[Item::Compact, Item::Text("sigue".into()), Item::Turn("1.0 s".into())]));
    }

    #[test]
    fn como_mucho_cuatro_procesos_vivos() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let live = |list: &[(&str, u64, bool)]| list.iter().map(|(k, s, c)| (k.to_string(), at(*s), *c)).collect::<Vec<_>>();
        // Cuatro o menos: no se cierra nada.
        assert!(idle_to_close(&live(&[("a", 1, true), ("b", 2, true), ("c", 3, true), ("d", 4, true)]), Some("d"), MAX_LIVE).is_empty());
        // Una de más: la usada hace más tiempo.
        assert_eq!(idle_to_close(&live(&[("a", 5, true), ("b", 1, true), ("c", 3, true), ("d", 4, true), ("e", 6, true)]), Some("e"), MAX_LIVE), vec!["b"]);
        // Ni la visible ni las que trabajan o esperan permiso, aunque sean las más viejas.
        assert_eq!(
            idle_to_close(&live(&[("a", 1, false), ("b", 2, true), ("c", 3, true), ("d", 4, true), ("e", 5, true), ("f", 0, true)]), Some("f"), MAX_LIVE),
            vec!["b", "c"]
        );
        // Si todas trabajan, se quedan abiertas.
        assert!(idle_to_close(&live(&[("a", 1, false), ("b", 2, false), ("c", 3, false), ("d", 4, false), ("e", 5, false)]), None, MAX_LIVE).is_empty());
    }

    #[cfg(not(windows))]
    #[test]
    fn los_adjuntos_van_relativos_al_proyecto_en_unix() {
        let roots = [PathBuf::from("/Users/x/repo"), PathBuf::from("/tmp/otro")];
        assert_eq!(relative_to(std::path::Path::new("/Users/x/repo/src/main.rs"), &roots), "src/main.rs");
        assert_eq!(relative_to(std::path::Path::new("/tmp/otro/x.md"), &roots), "x.md");
        assert_eq!(relative_to(std::path::Path::new("/fuera/y.txt"), &roots), "/fuera/y.txt");
    }

    #[cfg(windows)]
    #[test]
    fn los_adjuntos_van_relativos_al_proyecto() {
        let roots = [PathBuf::from(r"C:\repo"), PathBuf::from(r"D:\otro")];
        assert_eq!(relative_to(std::path::Path::new(r"C:\repo\src\main.rs"), &roots), "src/main.rs");
        assert_eq!(relative_to(std::path::Path::new(r"D:\otro\x.md"), &roots), "x.md");
        // Fuera del proyecto, la ruta completa.
        assert_eq!(relative_to(std::path::Path::new(r"E:\fuera\y.txt"), &roots), r"E:\fuera\y.txt");
    }

    #[test]
    fn la_misma_ruta_con_otras_barras() {
        assert!(same_path(std::path::Path::new("C:/Repo/a.rs"), std::path::Path::new(r"c:\repo\a.rs")));
        assert!(!same_path(std::path::Path::new(r"C:\repo\a.rs"), std::path::Path::new(r"C:\repo\b.rs")));
    }

    #[test]
    fn las_descripciones_de_modelos_en_espanol() {
        assert_eq!(model_description_es("Sonnet 5.5 · Efficient for routine tasks"), "Sonnet 5.5 · Eficiente para tareas de rutina");
        // Lo que no se conoce queda como viene.
        assert_eq!(model_description_es("Legacy model"), "Legacy model");
    }

    #[test]
    fn la_nueva_conversacion_parte_sin_proyecto_por_defecto() {
        // Con proyecto activo válido, parte con ese; si ya no existe o no hay, suelta.
        assert_eq!(CodeView::initial_workspace(Some(7), |id| id == 7), Some(7));
        assert_eq!(CodeView::initial_workspace(Some(7), |id| id == 9), None);
        assert_eq!(CodeView::initial_workspace(None, |_| true), None);
    }

    #[test]
    fn el_menu_muestra_hasta_cinco_recientes_sin_el_activo() {
        let ids = vec![1, 2, 3, 4, 5, 6, 7];
        assert_eq!(CodeView::recent_workspaces(&ids, Some(2), 5), vec![1, 3, 4, 5, 6]);
        assert_eq!(CodeView::recent_workspaces(&ids, None, 5), vec![1, 2, 3, 4, 5]);
        let empty: Vec<u64> = Vec::new();
        assert!(CodeView::recent_workspaces(&empty, None, 5).is_empty());
    }

    #[test]
    fn el_compositor_avisa_cuando_no_hay_proveedor() {
        assert_eq!(CodeView::composer_blocked_reason(true), Some(ComposerBlocked::NoProvider));
        assert_eq!(CodeView::composer_blocked_reason(false), None);
    }
}
