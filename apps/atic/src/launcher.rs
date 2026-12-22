//! Apps: el lanzador, como notch. La franja es el buscador; sin texto muestra
//! favoritos y recientes, con texto los resultados.
//!
//! Lo de Atic (`launcher.rs`, `LauncherFloat.svelte`): accesos del menú Inicio,
//! apps de Store por AUMID, acciones, el mismo puntaje (prefijo, contiene, un
//! error de tipeo, letras en orden) y la calculadora (`atic-calc`, con las
//! tasas de `fx-rates.json`). Lo que
//! cambia: Atic espera 120 ms por tecla y viaja por IPC; aquí se busca en el
//! mismo cuadro. Además Ctrl+1–9 abre directo y Ctrl+M lo pasa al centro de la
//! pantalla, tipo Spotlight.
//!
//! «:» con la barra vacía entra al modo emoji (el catálogo de Atic).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    actions, div, img, prelude::*, px, rgb, svg, uniform_list, App, ClickEvent, Context, Entity,
    EventEmitter, FocusHandle, Focusable, Hsla, KeyBinding, RenderImage, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window,
};
use serde::{Deserialize, Serialize};

use crate::clipboard::MarkGapExt;
use crate::hover::HoverExt;
use crate::theme::SmallText;
use crate::clipboard::{BAND_H, PANEL_H};
use crate::running::{self, Running};
use crate::emoji;
use crate::i18n::{t, tf};
use crate::text_input::{self, TextInput};

const ROW_H: f32 = 44.0;
/// El radio de la fila elegida: concéntrico con su ícono (8 más el margen de 6
/// que le queda arriba y abajo en `ROW_H`).
const HIT_RADIUS: f32 = 14.0;
const HEADER_H: f32 = 24.0;
const FAVORITES_H: f32 = 52.0;
const FOOTER_H: f32 = 26.0;
const PAD: f32 = 8.0;
const SEARCH_LIMIT: usize = 24;
const RECENTS_SHOWN: usize = 6;
const FAVORITES_MAX: usize = 8;
/// Un índice más viejo que esto se rehace en segundo plano al abrir.
const REINDEX_AFTER: Duration = Duration::from_secs(60);

// --- El índice ----------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Capture,
    Board,
    Color,
    Clipboard,
    Textos,
    Flip,
    Lock,
    Sleep,
    Mute,
    Trash,
    /// Atic Code al frente.
    Code,
    /// Una sesión nueva de Claude Code en el proyecto activo de Atic Code.
    ClaudeSession,
    /// Un chat suelto de Atic Code, sin proyecto.
    LooseChat,
    Meetings,
    /// Empieza o detiene la grabación de una reunión.
    RecordMeeting,
    Settings,
    Agents,
    Media,
    SystemPanel,
    /// La pantalla congelada con su texto listo para elegir y copiar.
    CopyText,
    /// Alterna el modo oscuro del sistema.
    DarkMode,
    /// El Pomodoro y el celular, en el notch.
    Pomodoro,
    Phone,
    /// macOS: el protector de pantalla; cerrar sesión, reiniciar y apagar con la pregunta de
    /// siempre del sistema.
    ScreenSaver,
    LogOut,
    Restart,
    ShutDown,
}

#[derive(Clone, Debug)]
pub enum Target {
    Path(PathBuf),
    Aumid(String),
    Action(Action),
    /// Resultado de la calculadora: se copia.
    Copy(String),
    /// Una sesión nueva de Claude Code en ese espacio de Atic Code.
    CodeWorkspace(u64),
    /// Una carpeta reciente: Enter la abre en el Finder o el Explorador;
    /// ⌘↩ / Ctrl+Enter, en el editor.
    Folder(PathBuf),
    /// Un enlace o un programa del sistema: un panel de Ajustes del Sistema
    /// (`x-apple.systempreferences:`, `ms-settings:`), la web, el Administrador de tareas.
    Open(String),
    /// Un archivo suelto de Spotlight: se abre con su programa.
    File(PathBuf),
    /// Una sección de los Ajustes de Atic.
    AticSettings(crate::settings::Section),
    /// macOS: Spotlight con este texto.
    SystemSearch(String),
}

#[derive(Clone)]
pub struct Item {
    pub id: SharedString,
    pub title: SharedString,
    pub subtitle: SharedString,
    pub target: Target,
    pub is_app: bool,
    /// El `.exe` (en minúsculas) de un acceso directo: así se sabe si está
    /// abierto. Las apps de Store comparten proceso y no lo tienen.
    pub exe: Option<String>,
    /// Otros nombres con que se busca: «claude», «preferencias»…
    pub aliases: &'static [&'static str],
}

struct Index {
    items: Arc<Vec<Item>>,
    built: Option<Instant>,
    building: bool,
    /// El texto de una acción en el idioma con que se armó el índice: si el
    /// idioma cambia, el índice se rehace para que los títulos lo sigan.
    lang: &'static str,
}

fn index() -> &'static Mutex<Index> {
    static INDEX: OnceLock<Mutex<Index>> = OnceLock::new();
    INDEX.get_or_init(|| {
        Mutex::new(Index {
            items: Arc::new(actions_list()),
            built: None,
            building: false,
            lang: t("pill.launcher.settingsTitle"),
        })
    })
}

/// Rehace el índice en otro hilo si nunca se hizo o está viejo.
pub fn refresh_index() {
    {
        let mut guard = index().lock().unwrap();
        let fresh = guard.built.is_some_and(|at| at.elapsed() < REINDEX_AFTER)
            && guard.lang == t("pill.launcher.settingsTitle");
        if fresh || guard.building {
            return;
        }
        guard.building = true;
    }
    let lang = t("pill.launcher.settingsTitle");
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut items = actions_list();
        items.extend(crate::launcher_extra::atic_settings_sections());
        items.extend(crate::launcher_extra::settings_panes());
        items.extend(workspace_items());
        items.extend(folder_items());
        let mut apps = start_menu_apps();
        let extra = crate::app_icon::with_com(apps_folder);
        let mut seen: HashSet<String> = apps.iter().map(|item| fold(&item.title)).collect();
        apps.extend(extra.into_iter().filter(|item| seen.insert(fold(&item.title))));
        apps.sort_by_key(|item| item.title.to_lowercase());
        items.extend(apps);
        let count = items.len();
        let mut guard = index().lock().unwrap();
        guard.items = Arc::new(items);
        guard.built = Some(Instant::now());
        guard.building = false;
        guard.lang = lang;
        println!("lanzador: {count} entradas en {} ms", started.elapsed().as_millis());
    });
}

fn items() -> Arc<Vec<Item>> {
    index().lock().unwrap().items.clone()
}

fn actions_list() -> Vec<Item> {
    [
        ("action:code", "Atic Code", t("pill.launcher.codeSub"), Action::Code, &["claude", "codex", "agentes", "codigo", "agents", "projects", "code"][..]),
        (
            "action:claude",
            t("pill.launcher.claudeTitle"),
            t("pill.launcher.claudeSub"),
            Action::ClaudeSession,
            &["claude code", "claude", "nuevo chat", "nueva sesion", "agente", "new chat", "new session", "agent"][..],
        ),
        ("action:loose-chat", t("pill.launcher.looseTitle"), t("pill.launcher.looseSub"), Action::LooseChat, &["claude chat", "preguntar", "nuevo chat", "ask", "chat"][..]),
        ("action:meetings", t("tools.meetings.label"), t("pill.launcher.meetingsSub"), Action::Meetings, &["transcripciones", "grabaciones", "atic", "meetings", "transcripts", "recordings"][..]),
        ("action:record", t("pill.launcher.recordTitle"), t("pill.launcher.recordSub"), Action::RecordMeeting, &["grabar", "reunion", "detener grabacion", "record", "meeting", "stop recording"][..]),
        ("action:copy-text", t("pill.launcher.copyTextTitle"), t("pill.launcher.copyTextSub"), Action::CopyText, &["ocr", "texto", "leer pantalla", "text", "read screen", "copy text"][..]),
        ("action:capture", t("pill.launcher.captureTitle"), t("pill.launcher.captureSub"), Action::Capture, &["screenshot", "pantallazo", "grabar pantalla", "capture", "screen recording"][..]),
        ("action:board", t("pill.launcher.boardTitle"), t("pill.launcher.boardSub"), Action::Board, &["pizarra", "board", "draw", "annotate"][..]),
        ("action:color", t("tools.color.actionLabel"), t("pill.launcher.colorSub"), Action::Color, &["cuentagotas", "picker", "color", "eyedropper"][..]),
        ("action:clipboard", t("pill.launcher.clipboardTitle"), t("pill.launcher.clipboardSub"), Action::Clipboard, &["portapapeles", "copiado", "clipboard", "history", "copied"][..]),
        ("action:snippets", t("pill.launcher.snippetsTitle"), t("pill.launcher.snippetsSub"), Action::Textos, &["snippets", "texts", "textos"][..]),
        ("action:flip", "Flip", t("pill.launcher.flipSub"), Action::Flip, &["notas", "notes"][..]),
        ("action:agents", t("tools.agents.label"), t("pill.launcher.agentsSub"), Action::Agents, &["sesiones", "bandeja", "agents", "sessions", "tray"][..]),
        ("action:media", t("pill.launcher.mediaTitle"), t("pill.launcher.mediaSub"), Action::Media, &["spotify", "musica", "reproductor", "music", "player", "now playing"][..]),
        ("action:system", t("pill.launcher.systemTitle"), t("pill.launcher.systemSub"), Action::SystemPanel, &["volumen", "brillo", "sistema", "volume", "brightness", "system"][..]),
        ("action:settings", t("pill.launcher.settingsTitle"), t("pill.launcher.settingsSub"), Action::Settings, &["preferencias", "configuracion", "settings", "ajustes", "preferences", "shortcuts", "permissions"][..]),
        ("action:sys-dark", t("pill.launcher.darkTitle"), t("pill.launcher.darkSub"), Action::DarkMode, &["tema", "modo claro", "dark mode", "theme", "light mode"][..]),
        ("action:sys-lock", t("pill.launcher.lockTitle"), t("pill.launcher.lockSub"), Action::Lock, &["lock", "bloquear"][..]),
        ("action:sys-sleep", t("pill.launcher.sleepTitle"), t("pill.launcher.sleepSub"), Action::Sleep, &["sleep", "suspender"][..]),
        ("action:sys-mute", t("pill.launcher.muteTitle"), t("pill.launcher.muteSub"), Action::Mute, &["mute", "silenciar", "unmute"][..]),
        ("action:sys-trash", t("pill.launcher.trashTitle"), t("pill.launcher.trashSub"), Action::Trash, &["trash", "papelera", "empty trash", "recycle bin"][..]),
        ("action:pomodoro", "Pomodoro", t("pill.launcher.pomodoroSub"), Action::Pomodoro, &["concentracion", "temporizador", "foco", "focus", "timer"][..]),
        ("action:phone", t("pill.launcher.phoneTitle"), t("pill.launcher.phoneSub"), Action::Phone, &["telefono", "iphone", "android", "movil", "phone", "mobile"][..]),
    ]
    .into_iter()
    .chain(mac_session_actions())
    .map(|(id, title, subtitle, action, aliases)| Item {
        id: id.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        target: Target::Action(action),
        is_app: false,
        exe: None,
        aliases,
    })
    .collect()
}

/// macOS: el protector de pantalla y la sesión. Cerrar sesión, reiniciar y apagar muestran la
/// pregunta del sistema antes de hacer nada. En Windows no van: no hay esa pregunta.
#[allow(clippy::type_complexity)]
fn mac_session_actions() -> Vec<(&'static str, &'static str, &'static str, Action, &'static [&'static str])> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    vec![
        ("action:sys-screensaver", t("pill.launcher.screenSaverTitle"), t("pill.launcher.screenSaverSub"), Action::ScreenSaver, &["salvapantallas", "protector", "screen saver", "screensaver"][..]),
        ("action:sys-logout", t("pill.launcher.logOutTitle"), t("pill.launcher.askFirstSub"), Action::LogOut, &["cerrar sesion", "salir", "log out", "logout", "sign out"][..]),
        ("action:sys-restart", t("pill.launcher.restartTitle"), t("pill.launcher.askFirstSub"), Action::Restart, &["reiniciar", "restart", "reboot"][..]),
        ("action:sys-shutdown", t("pill.launcher.shutDownTitle"), t("pill.launcher.askFirstSub"), Action::ShutDown, &["apagar", "shut down", "shutdown", "power off"][..]),
    ]
}

/// Una sesión nueva de Claude Code en cada espacio de Atic Code: «claude atic»
/// la abre en ese proyecto.
fn workspace_items() -> Vec<Item> {
    crate::kit::workspaces::Workspaces::load()
        .list()
        .iter()
        .map(|space| Item {
            id: format!("code-space:{}", space.id).into(),
            title: format!("Claude Code · {}", space.name).into(),
            subtitle: space
                .main()
                .map_or_else(|| t("pill.launcher.workspaceSub").to_string(), |dir| tf("pill.launcher.workspaceSubDir", &[("dir", &dir.display())]))
                .into(),
            target: Target::CodeWorkspace(space.id),
            is_app: false,
            exe: None,
            aliases: &[],
        })
        .collect()
}

// --- Carpetas recientes ----------------------------------------------------------

/// Tope de carpetas en el índice.
const FOLDERS_MAX: usize = 40;

/// Las carpetas y proyectos recientes, de las fuentes más baratas a las más
/// caras: los espacios de Atic Code, las sesiones de Claude Code y las
/// recientes de VS Code y Cursor. Cada fuente puede fallar sin más; se
/// deduplica por ruta canónica y solo quedan las que siguen existiendo.
fn folder_items() -> Vec<Item> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut counts = Vec::new();
    let sources: [(&str, fn() -> Vec<PathBuf>); 4] = [
        ("espacios", workspace_folders),
        ("claude", claude_folders),
        ("vscode", || vscode_folders("Code")),
        ("cursor", || vscode_folders("Cursor")),
    ];
    for (name, source) in sources {
        let before = out.len();
        for path in source() {
            if out.len() >= FOLDERS_MAX {
                break;
            }
            if let Some(item) = folder_item(&path, &mut seen) {
                out.push(item);
            }
        }
        counts.push(format!("{name} {}", out.len() - before));
    }
    tracing::info!("lanzador: {} carpetas recientes ({})", out.len(), counts.join(", "));
    out
}

fn folder_item(path: &Path, seen: &mut HashSet<String>) -> Option<Item> {
    let canonical = std::fs::canonicalize(path).ok().filter(|p| p.is_dir())?;
    if !seen.insert(canonical.to_string_lossy().to_lowercase()) || skip_folder(&canonical) {
        return None;
    }
    let title = path.file_name()?.to_string_lossy().into_owned();
    Some(Item {
        id: format!("folder:{}", path.display()).into(),
        title: title.into(),
        subtitle: tilde(path).into(),
        target: Target::Folder(path.to_path_buf()),
        is_app: false,
        exe: None,
        aliases: &[],
    })
}

/// Ni la carpeta del usuario ni las temporales o de datos de apps (los chats
/// de Atic Code, proyectos internos de otras apps): no son «proyectos».
fn skip_folder(path: &Path) -> bool {
    let home = crate::paths::home().and_then(|h| std::fs::canonicalize(h).ok());
    if home.as_deref() == Some(path) || path.parent().is_none() {
        return true;
    }
    let mut hidden: Vec<PathBuf> = std::fs::canonicalize(std::env::temp_dir()).into_iter().collect();
    if cfg!(target_os = "macos") {
        hidden.extend(home.iter().map(|h| h.join("Library")));
        hidden.push(PathBuf::from("/private/var/folders"));
        hidden.push(PathBuf::from("/private/tmp"));
    }
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(var).and_then(|d| std::fs::canonicalize(d).ok()) {
            hidden.push(dir);
        }
    }
    hidden.iter().any(|dir| path.starts_with(dir))
}

/// La ruta con `~` en vez de la carpeta del usuario.
fn tilde(path: &Path) -> String {
    match crate::paths::home().and_then(|home| path.strip_prefix(&home).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

fn workspace_folders() -> Vec<PathBuf> {
    crate::kit::workspaces::Workspaces::load()
        .list()
        .iter()
        .flat_map(|space| space.folders.iter().cloned())
        .collect()
}

/// Los `cwd` de las sesiones de Claude Code (`~/.claude/projects/*/*.jsonl`):
/// por proyecto, la sesión más nueva, y de ella solo las primeras líneas
/// hasta dar con un `"cwd"`. Del proyecto usado hace menos al más viejo.
fn claude_folders() -> Vec<PathBuf> {
    use std::io::{BufRead, BufReader, Read};
    let mut roots = Vec::new();
    if let Some(root) = crate::paths::home().map(|h| h.join(".claude").join("projects")) {
        roots.push(root);
    }
    for (_, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Claude) {
        roots.push(dir.join("projects"));
    }
    let mut newest: Vec<(SystemTime, PathBuf)> = Vec::new();
    for root in roots {
        let Ok(projects) = std::fs::read_dir(root) else {
            continue;
        };
        newest.extend(projects
            .flatten()
            .filter_map(|project| {
                std::fs::read_dir(project.path())
                    .ok()?
                    .flatten()
                    .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
                    .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                    .max_by_key(|(at, _)| *at)
            }));
    }
    newest.sort_by(|a, b| b.0.cmp(&a.0));
    newest
        .into_iter()
        .filter_map(|(_, file)| {
            // Una línea puede ser enorme (un mensaje con adjuntos): se lee un
            // trozo acotado y unas pocas líneas.
            let reader = BufReader::new(std::fs::File::open(file).ok()?.take(512 * 1024));
            reader.lines().take(30).map_while(Result::ok).find_map(|line| {
                if !line.contains("\"cwd\"") {
                    return None;
                }
                let value: serde_json::Value = serde_json::from_str(&line).ok()?;
                value.get("cwd")?.as_str().filter(|s| !s.is_empty()).map(PathBuf::from)
            })
        })
        .collect()
}

/// Las carpetas recientes de VS Code o Cursor (mismo formato): la clave
/// `history.recentlyOpenedPathsList` de `state.vscdb`, con `folderUri`.
fn vscode_folders(app: &str) -> Vec<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        crate::paths::home().map(|h| h.join("Library").join("Application Support"))
    };
    let Some(db) = base.map(|b| b.join(app).join("User").join("globalStorage").join("state.vscdb")) else {
        return Vec::new();
    };
    if !db.is_file() {
        return Vec::new();
    }
    let raw: Option<String> = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .and_then(|conn| {
            conn.query_row(
                "SELECT value FROM ItemTable WHERE key = 'history.recentlyOpenedPathsList'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
        });
    let Some(json) = raw.and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok()) else {
        return Vec::new();
    };
    json.get("entries")
        .and_then(|e| e.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("folderUri")?.as_str())
                .filter_map(file_uri_to_path)
                .collect()
        })
        .unwrap_or_default()
}

/// `file:///Users/x/dev%20app` → `/Users/x/dev app`; en Windows,
/// `file:///c%3A/Users/x` → `c:\Users\x`. Otros esquemas (remotos) no.
pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16) {
                decoded.push(byte);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    let text = String::from_utf8(decoded).ok()?;
    if cfg!(windows) {
        // `/c:/Users/x` → `c:\Users\x`; `//servidor/share` queda UNC.
        let trimmed = text.strip_prefix('/').filter(|t| t.as_bytes().get(1) == Some(&b':')).unwrap_or(&text);
        Some(PathBuf::from(trimmed.replace('/', "\\")))
    } else {
        Some(PathBuf::from(text))
    }
}

/// El editor para ⌘↩ / Ctrl+Enter en una carpeta: su nombre para la nota y
/// cómo abrirlo. Se busca una vez.
struct Editor {
    name: &'static str,
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    exe: Option<PathBuf>,
}

fn editor() -> Option<&'static Editor> {
    static EDITOR: OnceLock<Option<Editor>> = OnceLock::new();
    EDITOR.get_or_init(find_editor).as_ref()
}

/// macOS: VS Code, y si no está, Cursor o Zed (en `/Applications` o
/// `~/Applications`).
#[cfg(target_os = "macos")]
fn find_editor() -> Option<Editor> {
    let home = crate::paths::home();
    [("Visual Studio Code", "VS Code"), ("Cursor", "Cursor"), ("Zed", "Zed")]
        .into_iter()
        .find(|(app, _)| {
            let bundle = format!("{app}.app");
            PathBuf::from("/Applications").join(&bundle).exists()
                || home.as_ref().is_some_and(|h| h.join("Applications").join(&bundle).exists())
        })
        .map(|(app, name)| Editor { name, exe: Some(PathBuf::from(app)) })
}

/// Windows: el `Code.exe` instalado por usuario, el que esté junto al `code`
/// del PATH (`<VS Code>\bin\code.cmd`), o Cursor.
#[cfg(windows)]
fn find_editor() -> Option<Editor> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    if let Some(exe) = local.as_ref().map(|l| l.join(r"Programs\Microsoft VS Code\Code.exe")).filter(|p| p.is_file()) {
        return Some(Editor { name: "VS Code", exe: Some(exe) });
    }
    let on_path = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            let cmd = dir.join("code.cmd");
            cmd.is_file().then(|| dir.parent().map(|p| p.join("Code.exe")).filter(|p| p.is_file()).unwrap_or(cmd))
        })
    });
    if let Some(exe) = on_path {
        return Some(Editor { name: "VS Code", exe: Some(exe) });
    }
    local
        .map(|l| l.join(r"Programs\cursor\Cursor.exe"))
        .filter(|p| p.is_file())
        .map(|exe| Editor { name: "Cursor", exe: Some(exe) })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn find_editor() -> Option<Editor> {
    None
}

/// Abre la carpeta en el editor, en otro hilo y sin esperar: un error va al
/// registro.
pub fn open_in_editor(path: &Path) -> Result<(), String> {
    let editor = editor().ok_or("no hay un editor instalado")?;
    let mut command;
    #[cfg(target_os = "macos")]
    {
        command = std::process::Command::new("open");
        command.arg("-a").arg(editor.exe.as_deref().unwrap_or(Path::new(editor.name))).arg(path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let exe = editor.exe.clone().ok_or("no hay un editor instalado")?;
        if exe.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cmd")) {
            command = std::process::Command::new("cmd");
            command.arg("/c").arg(exe);
        } else {
            command = std::process::Command::new(exe);
        }
        // Sin la consola negra de `code.cmd`.
        command.arg(path).creation_flags(0x0800_0000);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        command = std::process::Command::new(editor.name);
        command.arg(path);
    }
    let name = editor.name;
    std::thread::Builder::new()
        .name("open-editor".into())
        .spawn(move || match command.spawn() {
            // `open` vuelve al tiro y dice si pudo; el editor en Windows
            // puede quedarse abierto, así que ahí no se espera.
            Ok(mut child) if cfg!(target_os = "macos") => match child.wait() {
                Ok(status) if !status.success() => {
                    tracing::warn!(editor = name, codigo = ?status.code(), "no se pudo abrir en el editor")
                }
                _ => {}
            },
            Ok(_) => {}
            Err(error) => tracing::warn!(editor = name, %error, "no se pudo abrir en el editor"),
        })
        .map(|_| ())
        .map_err(|error| format!("no se pudo abrir el editor: {error}"))
}

fn should_skip(name: &str) -> bool {
    let n = fold(name);
    n.starts_with("uninstall") || n.starts_with("desinstalar") || n.contains("uninstall ")
}

/// Los accesos directos del menú Inicio (usuario y todos).
fn start_menu_apps() -> Vec<Item> {
    let mut roots = Vec::new();
    for var in ["APPDATA", "ProgramData"] {
        if let Some(base) = std::env::var_os(var) {
            roots.push(PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs"));
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = roots;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if should_skip(stem) || !seen.insert(fold(stem)) {
                continue;
            }
            let exe = crate::app_icon::resolve_link(&path)
                .map(|target| target.to_string_lossy().to_lowercase());
            out.push(Item {
                id: format!("app:{}", path.to_string_lossy()).into(),
                title: stem.to_string().into(),
                subtitle: t("pill.launcher.appSub").into(),
                target: Target::Path(path),
                is_app: true,
                exe,
                aliases: &[],
            });
        }
    }
    out
}

/// Las apps de `shell:AppsFolder` sin acceso directo (Store: Calculadora,
/// Terminal, Outlook nuevo…). Se lanzan por AppUserModelID.
#[cfg(windows)]
fn apps_folder() -> Vec<Item> {
    use windows::core::Interface;
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2,
        SHGetKnownFolderItem, KF_FLAG_DEFAULT, SIGDN_NORMALDISPLAY,
    };

    let take = |p: windows::core::Result<windows::core::PWSTR>| -> Option<String> {
        let p = p.ok()?;
        if p.is_null() {
            return None;
        }
        unsafe {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.as_ptr() as _));
            s
        }
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
        else {
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None::<&IBindCtx>, &BHID_EnumItems)
        else {
            return out;
        };
        loop {
            let mut slot = [None::<IShellItem>];
            let mut fetched = 0u32;
            if items.Next(&mut slot, Some(&raw mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else {
                break;
            };
            let Some(title) = take(item.GetDisplayName(SIGDN_NORMALDISPLAY)) else {
                continue;
            };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let Some(aumid) = take(item2.GetString(&PKEY_AppUserModel_ID)) else {
                continue;
            };
            let (title, aumid) = (title.trim().to_string(), aumid.trim().to_string());
            if title.is_empty()
                || aumid.is_empty()
                || aumid.starts_with('\\')
                || aumid.chars().any(char::is_control)
                || should_skip(&title)
            {
                continue;
            }
            out.push(Item {
                id: format!("uwp:{aumid}").into(),
                title: title.into(),
                subtitle: t("pill.launcher.appSub").into(),
                target: Target::Aumid(aumid),
                is_app: true,
                exe: None,
                aliases: &[],
            });
        }
    }
    out
}

/// macOS: las apps que conoce Spotlight (`mdfind`), y si no contesta, las
/// carpetas de siempre. Cada `.app` es su propio «ejecutable»: con su ruta en
/// minúsculas se sabe si está abierta (`running::scan`).
#[cfg(target_os = "macos")]
pub(crate) fn apps_folder() -> Vec<Item> {
    let mut paths: Vec<PathBuf> = std::process::Command::new("mdfind")
        .args(["-0", "kMDItemContentType == 'com.apple.application-bundle'"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| {
            out.stdout
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| PathBuf::from(String::from_utf8_lossy(p).into_owned()))
                .collect()
        })
        .unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut roots = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Utilities"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/System/Library/CoreServices/Applications"),
    ];
    if let Some(home) = &home {
        roots.push(home.join("Applications"));
    }
    for root in &roots {
        if let Ok(entries) = std::fs::read_dir(root) {
            paths.extend(entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "app")));
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for path in paths {
        let text = path.to_string_lossy();
        // Solo donde viven las apps de verdad: Spotlight también encuentra
        // ayudantes del sistema, plantillas de Script Editor y apps dentro de
        // otras apps, que no se ofrecen.
        let inner = text.matches(".app/").count() > 0;
        let user_apps = home.as_ref().map(|h| format!("{}/Applications/", h.display()));
        let allowed = [
            "/Applications/",
            "/System/Applications/",
            "/System/Library/CoreServices/Applications/",
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/",
        ]
        .iter()
        .any(|root| text.starts_with(root))
            || user_apps.as_deref().is_some_and(|root| text.starts_with(root))
            || text == "/System/Library/CoreServices/Finder.app";
        let hidden = !allowed;
        if inner || hidden || !seen.insert(text.to_lowercase()) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let title = crate::app_icon::display_name(&path).unwrap_or_else(|| stem.to_string());
        if should_skip(&title) {
            continue;
        }
        out.push(Item {
            id: format!("app:{text}").into(),
            title: title.into(),
            subtitle: t("pill.launcher.appSub").into(),
            exe: Some(text.to_lowercase()),
            target: Target::Path(path),
            is_app: true,
            aliases: &[],
        });
    }
    out
}

#[cfg(not(any(windows, target_os = "macos")))]
fn apps_folder() -> Vec<Item> {
    Vec::new()
}

// --- El puntaje (de `launcher.rs` de Atic) ----------------------------------------

pub fn fold(s: &str) -> String {
    crate::clipboard::fold(s)
}

/// Distancia de edición ≤ 1, con trasposición de vecinas («chorme»).
fn within_one_edit(a: &[char], b: &[char]) -> bool {
    match a.len().abs_diff(b.len()) {
        0 => {
            let mismatches: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).take(3).collect();
            match mismatches.as_slice() {
                [] | [_] => true,
                [i, j] => *j == i + 1 && a[*i] == b[*j] && a[*j] == b[*i],
                _ => false,
            }
        }
        1 => {
            let (longer, shorter) = if a.len() > b.len() { (a, b) } else { (b, a) };
            let (mut i, mut j, mut skipped) = (0, 0, false);
            while i < longer.len() && j < shorter.len() {
                if longer[i] == shorter[j] {
                    i += 1;
                    j += 1;
                } else if !skipped {
                    skipped = true;
                    i += 1;
                } else {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

fn is_subsequence(query: &[char], haystack: &[char]) -> bool {
    let mut qi = 0;
    for &ch in haystack {
        if qi < query.len() && ch == query[qi] {
            qi += 1;
        }
    }
    !query.is_empty() && qi == query.len()
}

fn fuzzy_window(query: &[char], haystack: &[char]) -> bool {
    let qn = query.len();
    // Con una letra el fuzzy inundaría los resultados.
    if qn < 2 {
        return false;
    }
    let min_w = (qn - 1).max(1);
    let max_w = (qn + 1).min(haystack.len());
    (min_w..=max_w).any(|w| {
        haystack.len() >= w
            && (0..=haystack.len() - w).any(|start| within_one_edit(query, &haystack[start..start + w]))
    })
}

pub fn score(query: &str, haystack: &str) -> Option<u32> {
    let q = fold(query);
    if q.is_empty() {
        return None;
    }
    let h = fold(haystack);
    if h.starts_with(&q) {
        return Some(100);
    }
    if h.contains(&q) {
        return Some(50);
    }
    let (qc, hc): (Vec<char>, Vec<char>) = (q.chars().collect(), h.chars().collect());
    if fuzzy_window(&qc, &hc) {
        return Some(40);
    }
    is_subsequence(&qc, &hc).then_some(28)
}

/// Las apps por título. Las acciones, por título con un empujón, y por
/// subtítulo solo si lo contiene tal cual: el difuso sobre frases largas
/// («Cerrar la sesión…») hacía que «chr» pusiera «Bloquear pantalla» sobre
/// Chrome.
fn item_score(query: &str, item: &Item) -> Option<u32> {
    if item.is_app {
        return score(query, &item.title);
    }
    // Un proyecto de Atic Code se busca por su nombre, con o sin «claude»
    // delante, siempre bajo la sesión nueva del proyecto activo (110).
    if let Target::CodeWorkspace(_) = item.target {
        let name = item.title.split_once(" · ").map_or(item.title.as_ref(), |(_, name)| name);
        return [name.to_string(), format!("claude {name}"), format!("claude code {name}")]
            .iter()
            .filter_map(|hay| score(query, hay).map(|s| s + 5))
            .max();
    }
    // Una carpeta, solo por su nombre y un poco por debajo de una app o una
    // acción que se llame igual: «atic» sigue dando primero Atic Code.
    if let Target::Folder(_) = item.target {
        return score(query, &item.title).map(|s| s.saturating_sub(5));
    }
    // Un panel del sistema: por su nombre, o por una de sus palabras («imprimir», «colas»)
    // solo si la contiene tal cual: son muchas y el difuso las hacía salir con cualquier cosa.
    if item.id.starts_with("pane:") {
        let title = score(query, &item.title).map(|s| s + 10);
        let words = (fold(query).chars().count() >= 3)
            .then(|| item.aliases.iter().filter_map(|word| score(query, word).filter(|s| *s >= 50)).max())
            .flatten();
        return title.max(words);
    }
    // Una sección de los Ajustes de Atic, por su nombre, bajo la acción de igual nombre.
    if let Target::AticSettings(_) = item.target {
        return score(query, &item.title).map(|s| s + 8);
    }
    let title = score(query, &item.title).map(|s| s + 15);
    let q = fold(query);
    let subtitle = (q.chars().count() >= 3 && fold(&item.subtitle).contains(&q)).then_some(30);
    // Un alias se cuenta como el título, apenas por debajo: «claude code»
    // encuentra la sesión nueva aunque el título diga otra cosa.
    let alias = item
        .aliases
        .iter()
        .filter_map(|alias| score(query, alias).map(|s| s + 10))
        .max();
    title.max(subtitle).max(alias)
}

// --- Divisas -------------------------------------------------------------------

/// Las tasas de `atic_calc::fx` (`fx-rates.json`), solo con el conversor
/// encendido en Ajustes (`launcher_currency`), como en Atic. Si la tabla quedó
/// vieja se refresca en segundo plano; la búsqueda nunca espera a la red.
fn load_rates() -> Option<Arc<atic_calc::fx::Rates>> {
    let dirs = atic_core::AppDirs::new().ok()?;
    if !atic_core::Config::load(&dirs.config_path()).launcher_currency {
        return None;
    }
    let path = dirs.fx_rates_path();
    if atic_calc::fx::snapshot().is_none() {
        atic_calc::fx::init(&path, true);
    } else {
        atic_calc::fx::refresh_if_stale(path);
    }
    atic_calc::fx::snapshot()
}


// El modo emoji (catálogo, búsqueda, secciones y tonos) vive en `emoji.rs`.

// --- Favoritos y recientes ----------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    favorites: Vec<String>,
    /// Id y cuándo se abrió (ms), del más nuevo al más viejo.
    #[serde(default)]
    recents: Vec<(String, u64)>,
    /// Ctrl+M: en el centro de la pantalla, tipo Spotlight, en vez del notch.
    #[serde(default)]
    centered: bool,
    /// Modo emoji: los últimos usados (sin tono) y el tono elegido.
    #[serde(default)]
    emoji_recents: Vec<String>,
    #[serde(default)]
    emoji_tone: u8,
}

fn store_file() -> Option<PathBuf> {
    crate::paths::file("launcher.json")
}

impl Store {
    fn load() -> Self {
        store_file().and_then(|path| atic_core::load_json(&path)).unwrap_or_default()
    }

    fn save(&self) {
        if let (Some(path), Ok(raw)) = (store_file(), serde_json::to_string_pretty(self)) {
            let _ = atic_core::write_swap(&path, raw.as_bytes());
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

fn ago(ms: u64) -> String {
    let minutes = now_ms().saturating_sub(ms) / 60_000;
    match minutes {
        0 => t("pill.launcher.agoNow").into(),
        1..=59 => tf("pill.launcher.agoMin", &[("n", &minutes)]),
        60..=1439 => tf("pill.launcher.agoHour", &[("n", &(minutes / 60))]),
        _ => tf("pill.launcher.agoDay", &[("n", &(minutes / 1440))]),
    }
}

// --- El panel -----------------------------------------------------------------

actions!(
    launcher,
    [
        SelectPrev, SelectNext, Run, Dismiss, ToggleFavorite, QuitOrCopy, CopyPath, ToggleCentered,
        Quick1, Quick2, Quick3, Quick4, Quick5, Quick6, Quick7, Quick8, Quick9
    ]
);

const KEY_CONTEXT: &str = "Launcher";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("enter", Run, context),
        KeyBinding::new("escape", Dismiss, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-d"), ToggleFavorite, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-enter"), QuitOrCopy, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-shift-c"), CopyPath, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-m"), ToggleCentered, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-1"), Quick1, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-2"), Quick2, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-3"), Quick3, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-4"), Quick4, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-5"), Quick5, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-6"), Quick6, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-7"), Quick7, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-8"), Quick8, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-9"), Quick9, context),
    ]);
}

pub enum LauncherEvent {
    Run(Target),
    /// ⌘↩ / Ctrl+Enter en una carpeta: abrirla en el editor.
    OpenInEditor(PathBuf),
    /// Un emoji (o texto) a pegar en la app de atrás.
    Paste(String),
    Close,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Search,
    Emoji,
}

const EMOJI_COLS: usize = 8;
const EMOJI_ROWS_SHOWN: usize = 6;
/// Las categorías y los tonos, bajo el buscador.
const EMOJI_BAR_H: f32 = 38.0;

#[derive(Clone)]
struct Hit {
    item: Item,
    /// La etiqueta de la derecha: «usada hace 5 min», o vacía.
    note: SharedString,
}

pub struct LauncherPanel {
    search: Entity<TextInput>,
    hits: Vec<Hit>,
    favorites: Vec<Item>,
    /// Sin texto: la lista son los recientes, con su encabezado.
    showing_recents: bool,
    selected: usize,
    scroll: UniformListScrollHandle,
    store: Store,
    icons: Arc<Mutex<HashMap<SharedString, Option<Arc<RenderImage>>>>>,
    pending: HashSet<SharedString>,
    pub mark_gap: bool,
    /// El tope de alto del panel: en un costado, casi toda la pantalla (lo
    /// pone la pill); si no, el de siempre.
    pub max_height: Option<f32>,
    pub pinned: bool,
    running: Running,
    rates: Option<Arc<atic_calc::fx::Rates>>,
    /// Apps a las que se pidió cerrar, hasta el próximo vistazo.
    closing: HashSet<SharedString>,
    mode: Mode,
    /// Los emojis en el orden de la grilla (todas las secciones seguidas),
    /// las secciones y las filas para la lista.
    emoji_hits: Vec<usize>,
    emoji_sections: Vec<emoji::Section>,
    emoji_rows: Vec<emoji::Row>,
    emoji_selected: usize,
    emoji_scroll: UniformListScrollHandle,
    /// El esquema de la pill en Expressive (se lee en cada `render`); `None`
    /// en Atic.
    m3: Option<gpui_m3::Scheme>,
    /// La búsqueda de archivos en curso (`search_files`); reemplazarla cancela la anterior.
    files_task: Option<gpui::Task<()>>,
    _search_changed: Subscription,
}

impl EventEmitter<LauncherEvent> for LauncherPanel {}

impl Focusable for LauncherPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl LauncherPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // En Expressive, los colores del esquema de la pill (como Textos: se
        // leen al crear el panel).
        let m3 = crate::pill_look::content_scheme();
        let text: Hsla = m3.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        let placeholder: Hsla = m3.map_or(rgb(0x9a9a90).into(), |s| s.on_surface_variant);
        let search = cx.new(|cx| {
            TextInput::new(
                t("pill.launcher.searchPlaceholder"),
                text,
                placeholder,
                text,
                cx,
            )
        });
        let search_changed = cx.subscribe(&search, |panel, _, _: &text_input::Changed, cx| {
            panel.refresh(cx);
        });
        refresh_index();
        let mut panel = Self {
            search,
            hits: Vec::new(),
            favorites: Vec::new(),
            showing_recents: true,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            store: Store::load(),
            icons: Arc::new(Mutex::new(HashMap::new())),
            pending: HashSet::new(),
            mark_gap: true,
            max_height: None,
            pinned: false,
            running: running::scan(),
            rates: load_rates(),
            closing: HashSet::new(),
            mode: Mode::Search,
            emoji_hits: Vec::new(),
            emoji_sections: Vec::new(),
            emoji_rows: Vec::new(),
            emoji_selected: 0,
            emoji_scroll: UniformListScrollHandle::new(),
            m3: None,
            files_task: None,
            _search_changed: search_changed,
        };
        panel.refresh(cx);
        panel
    }

    /// Al abrir: buscador vacío, recientes arriba, índice al día.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        refresh_index();
        self.running = running::scan();
        self.rates = load_rates();
        self.closing.clear();
        self.set_mode(Mode::Search, cx);
        self.search.update(cx, |search, cx| search.clear(cx));
        self.refresh(cx);
    }

    /// Abrir directo en el modo emoji (`PILL_OPEN=emoji`).
    pub fn open_emoji(&mut self, cx: &mut Context<Self>) {
        self.set_mode(Mode::Emoji, cx);
        self.search.update(cx, |search, cx| search.clear(cx));
        self.refresh(cx);
    }

    pub fn centered(&self) -> bool {
        self.store.centered
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        let emoji = mode == Mode::Emoji;
        self.search.update(cx, |search, cx| {
            search.pass_edges = emoji;
            search.set_placeholder(
                if emoji {
                    t("pill.launcher.emojiPlaceholder")
                } else {
                    t("pill.launcher.searchPlaceholder")
                },
                cx,
            );
        });
    }

    /// La etiqueta de una app: abierta, cerrándose o cuándo se usó.
    fn note_for(&self, item: &Item, recent: Option<u64>) -> SharedString {
        if self.closing.contains(&item.id) {
            return t("pill.launcher.closing").into();
        }
        if let Some(exe) = &item.exe {
            if self.running.is_foreground(exe) {
                return t("pill.launcher.foreground").into();
            }
            if self.running.is_running(exe) {
                return t("pill.launcher.inUse").into();
            }
        }
        recent.map(|at| ago(at).into()).unwrap_or_default()
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let raw = self.search.read(cx).text().to_string();
        if self.mode == Mode::Search && raw == ":" {
            self.set_mode(Mode::Emoji, cx);
            self.search.update(cx, |search, cx| search.clear(cx));
            return;
        }
        if self.mode == Mode::Emoji {
            let sections = emoji::sections(&raw, &self.store.emoji_recents);
            self.emoji_hits = sections.iter().flat_map(|s| s.items.iter().copied()).collect();
            self.emoji_rows = emoji::rows(&sections, EMOJI_COLS);
            self.emoji_sections = sections;
            self.emoji_selected = 0;
            self.emoji_scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
            return;
        }
        let query = raw.trim().to_string();
        let all = items();
        let by_id = |id: &str| all.iter().find(|item| item.id.as_ref() == id).cloned();
        self.favorites = self.store.favorites.iter().filter_map(|id| by_id(id)).collect();
        self.showing_recents = query.is_empty();
        self.hits = if query.is_empty() {
            self.store
                .recents
                .iter()
                .filter_map(|(id, at)| {
                    by_id(id).map(|item| Hit {
                        note: self.note_for(&item, Some(*at)),
                        item,
                    })
                })
                .take(RECENTS_SHOWN)
                .collect()
        } else {
            let mut hits = Vec::new();
            // La calculadora va primero y se lleva el Enter.
            let rates = self
                .rates
                .as_deref()
                .map(|rates| rates as &dyn crate::calc::RatesLookup);
            if let Some(result) = crate::calc::evaluate_with(&query, rates, crate::calc::Locale::Es) {
                let subtitle = match &result.source {
                    Some(source) => tf("pill.launcher.copyHintSource", &[("source", source)]),
                    None => t("pill.launcher.copyHint").to_string(),
                };
                hits.push(Hit {
                    item: Item {
                        id: format!("calc:{query}").into(),
                        title: result.value.clone().into(),
                        subtitle: subtitle.into(),
                        target: Target::Copy(result.value),
                        is_app: false,
                        exe: None,
                        aliases: &[],
                    },
                    note: "= calculadora".into(),
                });
            }
            let mut scored: Vec<(u32, &Item)> = all
                .iter()
                .filter_map(|item| item_score(&query, item).map(|s| (s, item)))
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
            hits.extend(scored.into_iter().take(SEARCH_LIMIT).map(|(_, item)| Hit {
                note: self.note_for(item, None),
                item: item.clone(),
            }));
            // Nada (o solo la cuenta): la web y la búsqueda del sistema en vez de «Sin resultados».
            if hits.iter().all(|hit| matches!(hit.item.target, Target::Copy(_))) {
                hits.extend(crate::launcher_extra::fallbacks(&query).into_iter().map(|item| Hit { item, note: "".into() }));
            }
            hits
        };
        self.search_files(&query, cx);
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Los archivos sueltos de Spotlight (`launcher_extra::find_files`), tras una pausa al
    /// escribir y en otro hilo: llegan después, antes de las filas de reserva. Solo macOS; en
    /// Windows, la fila «Buscar en archivos» abre la búsqueda del Explorador.
    fn search_files(&mut self, query: &str, cx: &mut Context<Self>) {
        self.files_task = None;
        if !cfg!(target_os = "macos") || self.mode != Mode::Search || query.chars().count() < 3 {
            return;
        }
        let query = query.to_string();
        self.files_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let wanted = query.clone();
            let files = cx.background_executor().spawn(async move { crate::launcher_extra::find_files(&wanted) }).await;
            if files.is_empty() {
                return;
            }
            let _ = this.update(cx, |panel, cx| {
                if panel.search.read(cx).text().trim() != query {
                    return;
                }
                let at = panel.hits.iter().position(|hit| hit.item.id.starts_with("fallback:")).unwrap_or(panel.hits.len());
                let rows: Vec<Hit> = files
                    .into_iter()
                    .filter(|file| !panel.hits.iter().any(|hit| hit.item.id == file.id))
                    .map(|item| Hit { item, note: t("pill.launcher.fileNote").into() })
                    .collect();
                panel.hits.splice(at..at, rows);
                cx.notify();
            });
        }));
    }

    pub fn desired_height(&self) -> f32 {
        if self.mode == Mode::Emoji {
            let rows = self.emoji_rows.len().clamp(1, EMOJI_ROWS_SHOWN);
            return (BAND_H + EMOJI_BAR_H + rows as f32 * ROW_H + FOOTER_H + PAD).min(self.max_height.unwrap_or(PANEL_H));
        }
        let favorites = if self.favorites.is_empty() { 0.0 } else { FAVORITES_H };
        let header = if self.showing_recents && !self.hits.is_empty() {
            HEADER_H
        } else {
            0.0
        };
        let rows = if self.hits.is_empty() {
            if crate::pill_look::content_scheme().is_some() { crate::hover::M3_EMPTY_H } else { ROW_H }
        } else {
            self.hits.len() as f32 * ROW_H
        };
        (BAND_H + favorites + header + rows + FOOTER_H + PAD).min(self.max_height.unwrap_or(PANEL_H))
    }

    fn icon(&mut self, item: &Item, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        if let Some(hit) = self.icons.lock().unwrap().get(&item.id) {
            return hit.clone();
        }
        // Resolver un ícono puede tardar (un .lnk a una unidad de red): en otro
        // hilo, y la fila se repinta cuando llega.
        if self.pending.insert(item.id.clone()) {
            let (id, target, icons) = (item.id.clone(), item.target.clone(), self.icons.clone());
            cx.spawn(async move |this, cx| {
                let icon = cx
                    .background_spawn(async move {
                        match target {
                            Target::Path(path) => crate::app_icon::icon_for(&path),
                            Target::Aumid(aumid) => crate::app_icon::icon_for_aumid(&aumid),
                            _ => None,
                        }
                    })
                    .await;
                icons.lock().unwrap().insert(id, icon);
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        None
    }

    fn run_hit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(index).cloned() else {
            return;
        };
        self.run_item(&hit.item, cx);
    }

    fn run_item(&mut self, item: &Item, cx: &mut Context<Self>) {
        self.remember(item);
        cx.emit(LauncherEvent::Run(item.target.clone()));
    }

    /// Queda primero en los recientes (salvo un resultado de la calculadora).
    fn remember(&mut self, item: &Item) {
        if !matches!(item.target, Target::Copy(_)) {
            let id = item.id.to_string();
            self.store.recents.retain(|(other, _)| *other != id);
            self.store.recents.insert(0, (id, now_ms()));
            self.store.recents.truncate(30);
            self.store.save();
        }
    }

    /// La carpeta de una carpeta reciente o de un proyecto de Atic Code.
    fn folder_path(&self, item: &Item) -> Option<PathBuf> {
        match &item.target {
            Target::Folder(path) => Some(path.clone()),
            Target::CodeWorkspace(id) => crate::kit::workspaces::Workspaces::load().get(*id)?.main().cloned(),
            _ => None,
        }
    }

    /// Ctrl+Mayús+C: copiar la ruta de la carpeta elegida y cerrar.
    fn copy_path(&mut self, _: &CopyPath, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Emoji {
            return;
        }
        let Some(path) = self.hits.get(self.selected).and_then(|hit| self.folder_path(&hit.item)) else {
            return;
        };
        cx.emit(LauncherEvent::Run(Target::Copy(path.display().to_string())));
    }

    /// Ctrl+Enter: en una app abierta, pedirle que cierre (como el aspa); en
    /// una carpeta, abrirla en el editor; en el modo emoji, copiar sin pegar.
    fn quit_or_copy(&mut self, _: &QuitOrCopy, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Emoji {
            self.pick_emoji(self.emoji_selected, true, cx);
            return;
        }
        let Some(hit) = self.hits.get(self.selected).cloned() else {
            return;
        };
        if let Target::Folder(path) = &hit.item.target {
            if editor().is_some() {
                self.remember(&hit.item);
                cx.emit(LauncherEvent::OpenInEditor(path.clone()));
            }
            return;
        }
        let Some(windows) = hit.item.exe.as_ref().and_then(|exe| self.running.windows.get(exe))
        else {
            return;
        };
        let asked = running::close(windows);
        println!("lanzador: cerrar {} ({asked} ventanas)", hit.item.title);
        self.closing.insert(hit.item.id.clone());
        let selected = self.selected;
        self.reannotate(selected, cx);
        // Un momento después se vuelve a mirar qué quedó abierto.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(900)).await;
            let _ = this.update(cx, |panel, cx| {
                panel.running = running::scan();
                panel.closing.clear();
                panel.reannotate(selected, cx);
            });
        })
        .detach();
    }

    /// Recalcula las etiquetas sin perder la búsqueda ni la selección.
    fn reannotate(&mut self, selected: usize, cx: &mut Context<Self>) {
        let notes: Vec<SharedString> = self
            .hits
            .iter()
            .map(|hit| {
                let recent = self
                    .store
                    .recents
                    .iter()
                    .find(|(id, _)| *id == hit.item.id.as_ref())
                    .map(|(_, at)| *at)
                    .filter(|_| self.showing_recents);
                self.note_for(&hit.item, recent)
            })
            .collect();
        for (hit, note) in self.hits.iter_mut().zip(notes) {
            hit.note = note;
        }
        self.selected = selected.min(self.hits.len().saturating_sub(1));
        cx.notify();
    }

    fn toggle_centered(&mut self, _: &ToggleCentered, _: &mut Window, cx: &mut Context<Self>) {
        self.flip_centered(cx);
    }

    /// Alterna entre el notch y el centro. Lo usa también ⌘M desde el menú.
    pub fn flip_centered(&mut self, cx: &mut Context<Self>) {
        self.store.centered = !self.store.centered;
        self.store.save();
        cx.notify();
    }

    /// Flechas en la grilla: entre secciones conservan la columna.
    fn emoji_move(&mut self, key: emoji::Key, cx: &mut Context<Self>) {
        if self.emoji_hits.is_empty() {
            return;
        }
        let sizes: Vec<usize> = self.emoji_sections.iter().map(|s| s.items.len()).collect();
        self.emoji_selected = emoji::move_in_grid(&sizes, self.emoji_selected, key, EMOJI_COLS);
        if let Some(row) = self.emoji_row_of(self.emoji_selected) {
            self.emoji_scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// La fila de la lista donde está una posición de la grilla.
    fn emoji_row_of(&self, slot: usize) -> Option<usize> {
        self.emoji_rows.iter().position(|row| {
            matches!(row, emoji::Row::Cells { start, len } if (*start..start + len).contains(&slot))
        })
    }

    /// El emoji de una posición, con el tono elegido.
    fn emoji_char(&self, slot: usize) -> Option<SharedString> {
        let &i = self.emoji_hits.get(slot)?;
        Some(emoji::all()[i].with_skin(self.store.emoji_tone))
    }

    /// Pegar (o copiar) un emoji; queda primero en los recientes.
    fn pick_emoji(&mut self, slot: usize, copy: bool, cx: &mut Context<Self>) {
        let (Some(&i), Some(ch)) = (self.emoji_hits.get(slot), self.emoji_char(slot)) else {
            return;
        };
        emoji::push_recent(&mut self.store.emoji_recents, &emoji::all()[i].ch);
        self.store.save();
        if copy {
            cx.emit(LauncherEvent::Run(Target::Copy(ch.to_string())));
        } else {
            cx.emit(LauncherEvent::Paste(ch.to_string()));
        }
    }

    /// Un chip de categoría: la lista salta a su título.
    fn jump_to_group(&mut self, group: u8, cx: &mut Context<Self>) {
        let mut start = 0;
        for section in &self.emoji_sections {
            if section.group == Some(group) {
                self.emoji_selected = start;
                let title = self.emoji_row_of(start).map_or(0, |row| row.saturating_sub(1));
                self.emoji_scroll.scroll_to_item(title, ScrollStrategy::Top);
                cx.notify();
                return;
            }
            start += section.items.len();
        }
    }

    fn set_tone(&mut self, tone: u8, cx: &mut Context<Self>) {
        self.store.emoji_tone = tone;
        self.store.save();
        cx.notify();
    }

    /// La sección donde está la selección (para marcar su chip).
    fn emoji_group_selected(&self) -> Option<u8> {
        let mut start = 0;
        for section in &self.emoji_sections {
            if (start..start + section.items.len()).contains(&self.emoji_selected) {
                return section.group;
            }
            start += section.items.len();
        }
        None
    }

    /// Bajo el buscador: los chips de categoría (sin búsqueda) y los tonos.
    fn render_emoji_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let text: Hsla = self.m3.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        // En M3, la categoría y el tono elegidos van en el contenedor secundario.
        let (group_fill, tone_fill) = match self.m3 {
            Some(s) => (s.secondary_container, s.secondary_container),
            None => (text.opacity(0.14), text.opacity(0.16)),
        };
        // El chip de categoría: en M3, un radio de la escala.
        let group_radius = if self.m3.is_some() { 8. } else { 9. };
        let searching = self.emoji_sections.iter().all(|s| s.title.is_none());
        let active = self.emoji_group_selected();
        let tone = self.store.emoji_tone;
        // Las dos elecciones (categoría y tono) son píldoras que se deslizan.
        let (groups_glide, tones_glide) = (crate::glide::named("emoji-groups"), crate::glide::named("emoji-tones"));
        div()
            .h(px(EMOJI_BAR_H))
            .flex_none()
            .px(px(PAD + 4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .relative()
            .child(crate::glide::indicator(
                groups_glide.clone(),
                active.filter(|_| !searching).map(u64::from),
                crate::glide::Look { fill: group_fill, radius: group_radius, edge: None },
            ))
            .child(crate::glide::indicator(
                tones_glide.clone(),
                Some(tone as u64),
                crate::glide::Look { fill: tone_fill, radius: 13., edge: None },
            ))
            .when(!searching, |el| {
                el.children(emoji::GROUPS.iter().map(|&(group, icon, _)| {
                    let on = active == Some(group);
                    div()
                        .id(("emoji-group", group as usize))
                        .size(px(30.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(group_radius))
                        .cursor_pointer()
                        .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.jump_to_group(group, cx)))
                        .child(crate::glide::mark(groups_glide.clone(), group as u64))
                        .child(icon)
                        .fx(("emoji-group-fx", group as usize), move |el, h| {
                            let (rest, over) = if on { (0.0, 0.02) } else { (0.0, 0.08) };
                            el.bg(h.mix(text.opacity(rest), text.opacity(over)))
                                .opacity(if on { 1.0 } else { 0.75 + 0.25 * h.t })
                                .text_size(px(16. + 1.5 * h.t - 1.5 * h.press))
                        })
                }))
            })
            .child(div().flex_1())
            // El tono de piel: la mano en sus seis colores.
            .children(emoji::TONES.iter().enumerate().map(|(i, hand)| {
                let on = tone as usize == i;
                div()
                    .id(("emoji-tone", i))
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(13.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.set_tone(i as u8, cx)))
                    .child(crate::glide::mark(tones_glide.clone(), i as u64))
                    .child(*hand)
                    .fx(("emoji-tone-fx", i), move |el, h| {
                        el.opacity(if on { 1.0 } else { 0.6 + 0.4 * h.t })
                            .text_size(px(14. + 1.5 * h.t - 1.5 * h.press))
                    })
            }))
    }

    fn render_emoji_row(&mut self, row: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let m3 = self.m3;
        let text: Hsla = m3.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        let muted: Hsla = m3.map_or(rgb(0x8a8a82).into(), |s| s.primary);
        let (start, len) = match self.emoji_rows.get(row) {
            Some(emoji::Row::Cells { start, len }) => (*start, *len),
            Some(emoji::Row::Title(title)) => {
                return div()
                    .w_full()
                    .h(px(ROW_H))
                    .px(px(PAD + 8.))
                    .pb(px(4.))
                    .flex()
                    .items_end()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(*title)
                    .into_any_element();
            }
            None => return div().into_any_element(),
        };
        let cells: Vec<_> = (start..start + len)
            .map(|slot| {
                let selected = slot == self.emoji_selected;
                let ch = self.emoji_char(slot).unwrap_or_default();
                div()
                    .id(("emoji", slot))
                    .flex_1()
                    .h(px(ROW_H - 4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(if m3.is_some() { 12. } else { 10. }))
                    .cursor_pointer()
                    .child(ch)
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.pick_emoji(slot, false, cx)))
                    .fx(("emoji-fx", slot), move |el, h| {
                        // El emoji crece un poco con el cursor y se achica al
                        // apretarlo (`.lf-emoji:active` en la web).
                        let el = match m3 {
                            // En M3, el elegido en el contenedor secundario y
                            // la capa de estado encima.
                            Some(s) => {
                                let base = if selected { s.secondary_container } else { s.on_surface.opacity(0.0) };
                                el.bg(crate::hover::m3_layer(base, s.on_surface, crate::hover::Hover { t: h.over, ..h }))
                            }
                            None => {
                                let rest = if selected { 0.14 } else { 0.0 };
                                el.bg(text.opacity(rest + (0.08_f32.max(rest) - rest) * h.over))
                            }
                        };
                        el.text_size(px(22. + 2. * h.over - 3. * h.press))
                    })
                    .into_any_element()
            })
            .collect();
        // Fila incompleta: celdas vacías para que no se estiren.
        let fillers = (len..EMOJI_COLS).map(|_| div().flex_1().into_any_element());
        div()
            .w_full()
            .h(px(ROW_H))
            .px(px(PAD))
            .flex()
            .gap(px(2.))
            .children(cells)
            .children(fillers)
            .into_any_element()
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.hits.is_empty() {
            return;
        }
        self.selected = index % self.hits.len();
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.notify();
    }

    fn toggle_favorite(&mut self, _: &ToggleFavorite, _: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(self.selected) else {
            return;
        };
        if matches!(hit.item.target, Target::Copy(_)) {
            return;
        }
        let id = hit.item.id.to_string();
        if let Some(pos) = self.store.favorites.iter().position(|f| *f == id) {
            self.store.favorites.remove(pos);
        } else {
            self.store.favorites.push(id);
            if self.store.favorites.len() > FAVORITES_MAX {
                self.store.favorites.remove(0);
            }
        }
        self.store.save();
        let selected = self.selected;
        self.refresh(cx);
        self.select(selected, cx);
    }

    fn render_row(&mut self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(s) = self.m3 {
            return self.render_row_m3(index, s, cx);
        }
        let hit = self.hits[index].clone();
        let icon = self.icon(&hit.item, cx);
        let text: Hsla = rgb(0xf0f0ea).into();
        let muted: Hsla = rgb(0x9a9a90).into();
        let faint: Hsla = rgb(0x6e6e66).into();
        let selected = index == self.selected;
        let favorite = self.store.favorites.iter().any(|f| *f == hit.item.id.as_ref());
        // La carpeta elegida dice qué hace la tecla secundaria.
        let note: SharedString = match (&hit.item.target, editor()) {
            (Target::Folder(_), Some(editor)) if selected => {
                crate::keymap::hint_owned(tf("pill.launcher.openInEditor", &[("editor", &editor.name)])).into()
            }
            _ => hit.note.clone(),
        };
        let glyph = row_glyph(&hit.item.target);
        let leading = match icon {
            Some(icon) => img(icon).size(px(24.)).into_any_element(),
            None => svg()
                .path(crate::icons::themed(glyph))
                .size(px(16.))
                .text_color(muted)
                .into_any_element(),
        };
        div()
            .w_full()
            .px(px(PAD))
            .child(
                div()
                    .id(("launcher-row", index))
                    .w_full()
                    .h(px(ROW_H))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(HIT_RADIUS))
                    .cursor_pointer()
                    .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.run_hit(index, cx)))
                    // La elegida con el teclado la pinta la píldora de la lista.
                    .child(crate::glide::mark_on(crate::glide::named("launcher-hits"), index as u64, selected, None))
                    .child(
                        div()
                            .size(px(32.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .when(!hit.item.is_app, |el| el.bg(text.opacity(0.07)))
                            .child(leading),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.)).truncate().child(hit.item.title.clone()))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(muted)
                                    .truncate()
                                    .child(hit.item.subtitle.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(10.))
                            .text_color(faint)
                            .when(favorite, |el| {
                                el.child(svg().path(crate::icons::themed("icons/star.svg")).size(px(11.)).text_color(muted))
                            })
                            .child(note)
                            .when(index < 9 && !selected, |el| el.child(crate::keymap::hint_owned(format!("Ctrl+{}", index + 1))))
                            .when(selected, |el| el.child(div().text_color(text).child("↵"))),
                    )
                    .fx(("launcher-row-fx", index), move |el, h| {
                        el.bg(h.mix(text.opacity(0.0), text.opacity(if selected { 0.0 } else { 0.09 })))
                    }),
            )
            .into_any_element()
    }
}

/// El ícono de una fila sin ícono propio (acciones, carpetas, textos).
fn row_glyph(target: &Target) -> &'static str {
    match target {
        Target::Copy(_) => "icons/type.svg",
        Target::Action(Action::Capture) => "icons/scan.svg",
        Target::Action(Action::Board) => "icons/brush.svg",
        Target::Action(Action::Color) => "icons/pipette.svg",
        Target::Action(Action::Clipboard) => "icons/clipboard.svg",
        Target::Action(Action::Textos) => "icons/notebook-pen.svg",
        Target::Action(Action::Trash) => "icons/trash.svg",
        Target::Action(Action::Lock) => "icons/lock.svg",
        Target::Action(Action::Code) => "icons/code.svg",
        Target::Action(Action::ClaudeSession) | Target::CodeWorkspace(_) => "icons/square-terminal.svg",
        Target::Action(Action::LooseChat) => "icons/bubble.svg",
        Target::Action(Action::Meetings) => "icons/audio-waveform.svg",
        Target::Action(Action::RecordMeeting) => "icons/mic.svg",
        Target::Action(Action::CopyText) => "icons/scan-text.svg",
        Target::Action(Action::Flip) => "icons/notebook-tabs.svg",
        Target::Action(Action::Agents) => "icons/activity.svg",
        Target::Action(Action::Media) => "icons/music-2.svg",
        Target::Action(Action::SystemPanel) => "icons/sliders-vertical.svg",
        Target::Action(Action::Settings) => "icons/settings-2.svg",
        Target::Action(Action::DarkMode) => "icons/moon.svg",
        Target::Action(Action::Mute) => "icons/volume-x.svg",
        Target::Action(Action::Sleep) => "icons/coffee.svg",
        Target::Folder(_) => "icons/folder.svg",
        Target::Action(Action::Pomodoro) => "icons/timer.svg",
        Target::Action(Action::Phone) => "icons/smartphone.svg",
        Target::Action(Action::ScreenSaver) => "icons/monitor.svg",
        Target::Action(Action::LogOut) => "icons/log-out.svg",
        Target::Action(Action::Restart) => "icons/rotate-cw.svg",
        Target::Action(Action::ShutDown) => "icons/power.svg",
        Target::AticSettings(_) => "icons/settings-2.svg",
        Target::File(_) => "icons/file.svg",
        Target::SystemSearch(_) => "icons/search.svg",
        Target::Open(url) if url.starts_with("http") => "icons/external-link.svg",
        Target::Open(url) if url.starts_with("search-ms:") => "icons/search.svg",
        Target::Open(_) => "icons/sliders.svg",
        _ => "icons/circle-dot.svg",
    }
}

impl LauncherPanel {
    /// Una fila en M3 Expressive: lista agrupada (esquinas grandes afuera,
    /// chicas entre filas), la elegida en el contenedor secundario, la cabeza
    /// en su contenedor tonal y la capa de estado con el radio que se cuadra
    /// al apretar. Los clics y atajos son los de `render_row`.
    fn render_row_m3(&mut self, index: usize, s: gpui_m3::Scheme, cx: &mut Context<Self>) -> gpui::AnyElement {
        use gpui_m3::theme::type_scale::{self, TypeScaleExt};
        let hit = self.hits[index].clone();
        let icon = self.icon(&hit.item, cx);
        let selected = index == self.selected;
        let (first, last) = (index == 0, index + 1 >= self.hits.len());
        let favorite = self.store.favorites.iter().any(|f| *f == hit.item.id.as_ref());
        let note: SharedString = match (&hit.item.target, editor()) {
            (Target::Folder(_), Some(editor)) if selected => {
                crate::keymap::hint_owned(tf("pill.launcher.openInEditor", &[("editor", &editor.name)])).into()
            }
            _ => hit.note.clone(),
        };
        let leading = match icon {
            Some(icon) => div().size(px(32.)).flex_none().flex().items_center().justify_center().child(img(icon).size(px(24.))),
            None => crate::hover::m3_leading(
                &s,
                32.,
                12.,
                svg().path(crate::icons::themed(row_glyph(&hit.item.target))).size(px(16.)).text_color(s.on_surface_variant),
            ),
        };
        let row = div()
            .id(("launcher-row", index))
            .w_full()
            .h(px(ROW_H - 2.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.run_hit(index, cx)))
            .child(leading)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().type_style(type_scale::BODY_MEDIUM).child(hit.item.title.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(s.on_surface_variant)
                            .child(hit.item.subtitle.clone()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .type_style(type_scale::LABEL_SMALL)
                    .text_color(s.on_surface_variant)
                    .when(favorite, |el| el.child(svg().path(crate::icons::themed("icons/star.svg")).size(px(12.)).text_color(s.tertiary)))
                    .child(note)
                    .when(index < 9 && !selected, |el| el.child(crate::keymap::hint_owned(format!("Ctrl+{}", index + 1))))
                    .when(selected, |el| el.child(div().text_color(s.on_secondary_container).child("↵"))),
            )
            .fx_cx(("launcher-row-fx", index), move |el, h, window, cx| {
                let (top, bottom) = crate::hover::m3_press_radii(h, first, last, crate::hover::M3_GROUP_RADII, window, cx);
                let bg = gpui_m3::theme::mix(s.secondary_container, s.surface_container_high, h.t);
                let fg = gpui_m3::theme::mix(s.on_secondary_container, s.on_surface, h.t);
                let press = crate::hover::Hover { t: 0.0, ..h };
                el.rounded_tl(px(top))
                    .rounded_tr(px(top))
                    .rounded_bl(px(bottom))
                    .rounded_br(px(bottom))
                    .bg(crate::hover::m3_layer(bg, fg, press))
                    .text_color(fg)
            })
            .lit(selected);
        div().w_full().px(px(PAD)).pb(px(2.)).child(row).into_any_element()
    }
}

impl Render for LauncherPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // El estilo de la pill puede cambiar con el panel ya creado.
        self.m3 = crate::pill_look::content_scheme();
        let m3 = self.m3;
        let text: Hsla = m3.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        let muted: Hsla = m3.map_or(rgb(0x9a9a90).into(), |s| s.on_surface_variant);
        let faint: Hsla = m3.map_or(rgb(0x6e6e66).into(), |s| s.on_surface_variant);
        self.search.update(cx, |input, cx| input.set_colors(text, muted, text, cx));

        let band = div()
            .h(px(BAND_H))
            .flex_none()
            .flex()
            .items_center()
            .when(self.mark_gap, |el| {
                el.mark_gap("launcher-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(LauncherEvent::Close)), 14.0)
            })
            .when(!self.mark_gap, |el| {
                el.pr(px(14.)).pl(px(14.)).when(m3.is_none(), |el| {
                    el.child(
                        svg()
                            .path(crate::icons::themed("icons/search.svg"))
                            .size(px(13.))
                            .mr(px(6.))
                            .text_color(faint),
                    )
                })
            })
            .child(match m3 {
                // El buscador como SearchBar de M3.
                Some(s) => crate::hover::m3_search_bar(&s, self.search.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .child(self.search.clone())
                    .into_any_element(),
            });

        let favorites: Vec<_> = self
            .favorites
            .clone()
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let icon = self.icon(&item, cx);
                div()
                    .id(("launcher-fav", i))
                    .size(px(40.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(12.))
                    .cursor_pointer()
                    .on_click({
                        let item = item.clone();
                        cx.listener(move |panel, _: &ClickEvent, _, cx| panel.run_item(&item, cx))
                    })
                    .fx_cx(("launcher-fav-fx", i), move |el, h, window, cx| {
                        // Como los favoritos de la web: el ícono crece un
                        // poco con el cursor y se hunde al apretar.
                        let size = 26. + 2. * h.t - 2.5 * h.press;
                        let el = match m3 {
                            // En M3, su contenedor tonal y el radio que se
                            // cuadra al apretar.
                            Some(s) => {
                                let radius = crate::hover::m3_press_radius(h, 16.0, 8.0, window, cx);
                                el.rounded(px(radius)).bg(crate::hover::m3_layer(s.surface_container_high, s.on_surface, h))
                            }
                            None => el.bg(h.mix(text.opacity(0.06), text.opacity(0.12))),
                        };
                        el.child(match icon {
                            Some(icon) => img(icon).size(px(size)).into_any_element(),
                            None => div()
                                .text_size(px(13. + h.t))
                                .child(item.title.chars().next().unwrap_or('·').to_string())
                                .into_any_element(),
                        })
                    })
                    .into_any_element()
            })
            .collect();

        let emoji_mode = self.mode == Mode::Emoji;
        let body = if emoji_mode {
            if self.emoji_hits.is_empty() {
                div()
                    .h(px(ROW_H))
                    .px(px(PAD + 10.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(t("pill.launcher.noEmoji"))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_emoji_bar(cx))
                    .child(
                        uniform_list(
                            "launcher-emoji",
                            self.emoji_rows.len(),
                            cx.processor(|panel, range: std::ops::Range<usize>, _, cx| {
                                range.map(|row| panel.render_emoji_row(row, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.emoji_scroll)
                        .w_full()
                        .flex_1(),
                    )
                    .into_any_element()
            }
        } else if let (true, Some(s)) = (self.hits.is_empty(), m3) {
            // El estado vacío de M3: una forma grande con la lupa.
            let text = if self.showing_recents {
                crate::keymap::hint(t("pill.launcher.recentsHint"))
            } else {
                t("overlay.noResults")
            };
            crate::hover::m3_empty_state(&s, gpui_m3::ShapeName::Clover4, "icons/search.svg", text)
                .h(px(crate::hover::M3_EMPTY_H))
                .flex_none()
                .into_any_element()
        } else if self.hits.is_empty() {
            div()
                .h(px(ROW_H))
                .px(px(PAD + 10.))
                .flex()
                .items_center()
                .text_size(px(12.))
                .text_color(muted)
                .child(if self.showing_recents {
                    crate::keymap::hint(t("pill.launcher.recentsHint"))
                } else {
                    t("overlay.noResults")
                })
                .into_any_element()
        } else {
            // La fila elegida es una píldora que baja y sube con las flechas.
            div()
                .relative()
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                // En M3 cada fila lleva su contenedor: no hace falta la píldora.
                .when(m3.is_none(), |el| {
                    el.child(crate::glide::indicator_marked(
                        crate::glide::named("launcher-hits"),
                        crate::glide::Look { fill: text.opacity(0.09), radius: HIT_RADIUS, edge: None },
                    ))
                })
                .child(
                    uniform_list(
                        "launcher-hits",
                        self.hits.len(),
                        cx.processor(|panel, range: std::ops::Range<usize>, _, cx| {
                            range.map(|i| panel.render_row(i, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .w_full()
                    .flex_1(),
                )
                .into_any_element()
        };

        let footer = div()
            .h(px(FOOTER_H))
            .flex_none()
            .flex()
            .items_center()
            .px(px(PAD + 10.))
            .small_text(10.)
            .text_color(faint)
            // Si no cabe, termina en «…» en vez de cortarse a media palabra.
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(if emoji_mode {
                let name = self
                    .emoji_hits
                    .get(self.emoji_selected)
                    .map(|&i| {
                        let ch = self.emoji_char(self.emoji_selected).unwrap_or_default();
                        format!("{ch} {} · ", emoji::all()[i].name)
                    })
                    .unwrap_or_default();
                crate::keymap::hint_owned(format!("{name}{}", t("pill.launcher.emojiFooter")))
            } else {
                let selected = self.hits.get(self.selected);
                let quit = selected
                    .and_then(|hit| hit.item.exe.as_ref())
                    .is_some_and(|exe| self.running.is_running(exe));
                let folder = selected.is_some_and(|hit| matches!(hit.item.target, Target::Folder(_))) && editor().is_some();
                let path_row = selected.is_some_and(|hit| matches!(hit.item.target, Target::Folder(_) | Target::CodeWorkspace(_)));
                if path_row {
                    // Una carpeta o un proyecto: la ruta se copia con Ctrl+Mayús+C.
                    // Esta línea es más corta para que el texto quepa.
                    crate::keymap::hint_owned(tf(
                        "pill.launcher.footerPath",
                        &[("editor", &if folder { t("pill.launcher.footerEditor") } else { "" })],
                    ))
                } else {
                    crate::keymap::hint_owned(tf(
                        "pill.launcher.footerMain",
                        &[
                            ("extra", &if quit { t("pill.launcher.footerQuit") } else { "" }),
                            ("move", &if self.store.centered { t("pill.launcher.footerToNotch") } else { t("pill.launcher.footerToCenter") }),
                        ],
                    ))
                }
            });

        div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|p, _: &SelectPrev, _, cx| {
                if p.mode == Mode::Emoji {
                    return p.emoji_move(emoji::Key::Up, cx);
                }
                let n = p.hits.len().max(1);
                p.select(p.selected + n - 1, cx)
            }))
            .on_action(cx.listener(|p, _: &SelectNext, _, cx| {
                if p.mode == Mode::Emoji {
                    return p.emoji_move(emoji::Key::Down, cx);
                }
                p.select(p.selected + 1, cx)
            }))
            .on_action(cx.listener(|p, _: &Run, _, cx| {
                if p.mode == Mode::Emoji {
                    return p.pick_emoji(p.emoji_selected, false, cx);
                }
                p.run_hit(p.selected, cx)
            }))
            .on_action(cx.listener(|p, _: &Dismiss, _, cx| {
                // En el modo emoji, Esc vuelve a la búsqueda.
                if p.mode == Mode::Emoji {
                    p.set_mode(Mode::Search, cx);
                    p.search.update(cx, |search, cx| search.clear(cx));
                    return;
                }
                cx.emit(LauncherEvent::Close)
            }))
            .on_action(cx.listener(Self::quit_or_copy))
            .on_action(cx.listener(Self::copy_path))
            .on_action(cx.listener(Self::toggle_centered))
            // Con `pass_edges`, el campo deja pasar ←→ y Backspace vacío.
            .on_action(cx.listener(|p, _: &text_input::Left, _, cx| p.emoji_move(emoji::Key::Left, cx)))
            .on_action(cx.listener(|p, _: &text_input::Right, _, cx| p.emoji_move(emoji::Key::Right, cx)))
            .on_action(cx.listener(|p, _: &text_input::Backspace, _, cx| {
                p.set_mode(Mode::Search, cx);
                p.refresh(cx);
            }))
            .on_action(cx.listener(Self::toggle_favorite))
            .on_action(cx.listener(|p, _: &Quick1, _, cx| p.run_hit(0, cx)))
            .on_action(cx.listener(|p, _: &Quick2, _, cx| p.run_hit(1, cx)))
            .on_action(cx.listener(|p, _: &Quick3, _, cx| p.run_hit(2, cx)))
            .on_action(cx.listener(|p, _: &Quick4, _, cx| p.run_hit(3, cx)))
            .on_action(cx.listener(|p, _: &Quick5, _, cx| p.run_hit(4, cx)))
            .on_action(cx.listener(|p, _: &Quick6, _, cx| p.run_hit(5, cx)))
            .on_action(cx.listener(|p, _: &Quick7, _, cx| p.run_hit(6, cx)))
            .on_action(cx.listener(|p, _: &Quick8, _, cx| p.run_hit(7, cx)))
            .on_action(cx.listener(|p, _: &Quick9, _, cx| p.run_hit(8, cx)))
            .size_full()
            .flex()
            .flex_col()
            .pb(px(PAD))
            .font_family(crate::fonts::UI)
            .text_color(text)
            .child(band)
            .when(!favorites.is_empty() && !emoji_mode, |el| {
                el.child(
                    div()
                        .h(px(FAVORITES_H))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(PAD + 6.))
                        .children(favorites),
                )
            })
            .when(self.showing_recents && !self.hits.is_empty() && !emoji_mode, |el| {
                el.child(
                    div()
                        .h(px(HEADER_H))
                        .flex_none()
                        .flex()
                        .items_end()
                        .pb(px(4.))
                        .px(px(PAD + 10.))
                        .small_text(10.)
                        .text_color(faint)
                        // En M3, el encabezado de sección en el acento.
                        .when_some(m3, |el, s| el.text_color(s.primary).font_weight(gpui::FontWeight::MEDIUM))
                        .child(t("overlay.recents")),
                )
            })
            .map(|el| match m3 {
                // En M3, el cuerpo y el pie entran escalonados y cortos (EFFECTS).
                Some(_) => {
                    let list = crate::hover::m3_enter("launcher-enter-body", 0, window, cx);
                    let foot = crate::hover::m3_enter("launcher-enter-foot", 1, window, cx);
                    el.child(div().w_full().flex_1().min_h_0().flex().flex_col().opacity(list).child(body))
                        .child(footer.opacity(foot))
                }
                None => el.child(body).child(footer),
            })
    }
}

// --- Abrir y acciones del sistema -------------------------------------------------

/// Abre una app: el acceso directo con el shell, o la de Store por AUMID.
pub fn launch(target: &Target) -> Result<(), String> {
    let file = match target {
        Target::Path(path) => path.to_string_lossy().into_owned(),
        Target::Aumid(aumid) => format!("shell:AppsFolder\\{aumid}"),
        _ => return Ok(()),
    };
    shell_open(&file)
}

/// Abre `file` con su programa, en un hilo aparte. `ShellExecuteW` puede quedarse
/// esperando en su propio bucle de mensajes (el «¿Con qué quieres abrirlo?» de un tipo
/// sin programa, un aviso de seguridad): en el hilo de GPUI ese bucle despierta las
/// animaciones mientras la app sigue tomada por el clic, y la pill se cae («RefCell
/// already borrowed»). Por eso no se espera la respuesta: un error va al registro.
#[cfg(windows)]
pub(crate) fn shell_open(file: &str) -> Result<(), String> {
    let file = file.to_string();
    std::thread::Builder::new()
        .name("shell-open".into())
        .spawn(move || {
            use windows::core::HSTRING;
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            let result = crate::app_icon::with_com(|| unsafe {
                ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(file.as_str()), None, None, SW_SHOWNORMAL)
            });
            if result.0 as isize <= 32 {
                tracing::warn!(archivo = %file, codigo = result.0 as isize, "no se pudo abrir");
            }
        })
        .map(|_| ())
        .map_err(|error| tf("pill.launcher.openFailed", &[("error", &error)]))
}

/// macOS: `open`, que abre apps, carpetas, archivos y enlaces con lo que
/// diga Launch Services. No se espera: un error va al registro.
#[cfg(target_os = "macos")]
pub(crate) fn shell_open(file: &str) -> Result<(), String> {
    let file = file.to_string();
    std::thread::Builder::new()
        .name("shell-open".into())
        .spawn(move || match std::process::Command::new("open").arg(&file).status() {
            Ok(status) if status.success() => {}
            Ok(status) => tracing::warn!(archivo = %file, codigo = ?status.code(), "no se pudo abrir"),
            Err(error) => tracing::warn!(archivo = %file, %error, "no se pudo abrir"),
        })
        .map(|_| ())
        .map_err(|error| tf("pill.launcher.openFailed", &[("error", &error)]))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn shell_open(_: &str) -> Result<(), String> {
    Err("solo Windows".into())
}

#[cfg(windows)]
pub fn system_action(action: Action) -> Result<(), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        keybd_event, KEYEVENTF_KEYUP, VK_VOLUME_MUTE,
    };
    match action {
        Action::Lock => unsafe {
            windows::Win32::System::Shutdown::LockWorkStation().map_err(|e| e.to_string())
        },
        Action::Sleep => unsafe {
            // false: suspender, no hibernar.
            windows::Win32::System::Power::SetSuspendState(false, false, false)
                .then_some(())
                .ok_or_else(|| "no se pudo suspender".to_string())
        },
        Action::Mute => unsafe {
            keybd_event(VK_VOLUME_MUTE.0 as u8, 0, Default::default(), 0);
            keybd_event(VK_VOLUME_MUTE.0 as u8, 0, KEYEVENTF_KEYUP, 0);
            Ok(())
        },
        // Sin banderas: Windows pide confirmación antes de vaciar. En otro hilo: la pregunta
        // abre su propio bucle de mensajes y, en el de GPUI, le entregaba eventos con la
        // ventana a medio actualizar (la pill se caía al tocar «Vaciar Papelera»); además,
        // vaciar decenas de GB tarda.
        Action::Trash => {
            std::thread::spawn(|| unsafe {
                if let Err(error) = windows::Win32::UI::Shell::SHEmptyRecycleBinW(None, None, 0) {
                    tracing::warn!(%error, "no se vació la papelera");
                }
            });
            Ok(())
        }
        // El tema de las apps y el de Windows, con el mismo valor (1 = claro).
        Action::DarkMode => {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let reg = |args: &[&str]| {
                let mut command = std::process::Command::new("reg");
                command.args(args).creation_flags(CREATE_NO_WINDOW);
                command
            };
            let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
            let light = reg(&["query", key, "/v", "AppsUseLightTheme"])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).contains("0x1"))
                .unwrap_or(true);
            let value = if light { "0" } else { "1" };
            for name in ["AppsUseLightTheme", "SystemUsesLightTheme"] {
                reg(&["add", key, "/v", name, "/t", "REG_DWORD", "/d", value, "/f"])
                    .status()
                    .map_err(|e| e.to_string())?;
            }
            // Lo mismo que avisa Configuración: sin esto, la barra de tareas y
            // varias apps no se enteran del cambio. En otro hilo, porque cada
            // ventana colgada lo demora hasta el límite.
            std::thread::spawn(|| unsafe {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
                };
                let area: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    0,
                    area.as_ptr() as isize,
                    SMTO_ABORTIFHUNG,
                    1000,
                    std::ptr::null_mut(),
                );
            });
            Ok(())
        }
        _ => Ok(()),
    }
}

/// macOS: bloquear como Ctrl+Cmd+Q, suspender con `pmset`, silenciar con
/// AppleScript y vaciar la papelera con el Finder, que pregunta antes.
#[cfg(target_os = "macos")]
pub fn system_action(action: Action) -> Result<(), String> {
    fn run(program: &str, args: &[&str]) -> Result<(), String> {
        let status = std::process::Command::new(program).args(args).status().map_err(|e| e.to_string())?;
        status.success().then_some(()).ok_or_else(|| format!("{program} terminó con {status}"))
    }
    // AppleScript en otro hilo: la primera vez macOS pide permiso y `osascript` no
    // termina hasta que se responde; en el principal, la pill quedaba pegada.
    fn script(source: &'static str) -> Result<(), String> {
        std::thread::spawn(move || {
            if let Err(error) = run("osascript", &["-e", source]) {
                tracing::warn!(script = source, %error, "no se pudo correr la acción del sistema");
            }
        });
        Ok(())
    }
    match action {
        // `SACLockScreenImmediate` es lo que hace el menú  → Bloquear pantalla.
        // Es privado: se carga al usarlo.
        Action::Lock => {
            extern "C" {
                fn dlopen(path: *const std::ffi::c_char, mode: i32) -> *mut std::ffi::c_void;
                fn dlsym(handle: *mut std::ffi::c_void, name: *const std::ffi::c_char) -> *mut std::ffi::c_void;
            }
            // SAFETY: rutas y nombres terminados en 0; la función no tiene argumentos.
            unsafe {
                let handle = dlopen(c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login".as_ptr(), 1);
                let symbol = if handle.is_null() { handle } else { dlsym(handle, c"SACLockScreenImmediate".as_ptr()) };
                if symbol.is_null() {
                    return run("pmset", &["displaysleepnow"]);
                }
                let lock: extern "C" fn() -> i32 = std::mem::transmute(symbol);
                let code = lock();
                (code == 0).then_some(()).ok_or_else(|| format!("no se pudo bloquear ({code})"))
            }
        }
        Action::Sleep => run("pmset", &["sleepnow"]),
        Action::DarkMode => script("tell application \"System Events\" to tell appearance preferences to set dark mode to not dark mode"),
        Action::Mute => script("set volume output muted (not (output muted of (get volume settings)))"),
        Action::ScreenSaver => run("open", &["-a", "ScreenSaverEngine"]),
        // Las preguntas de siempre de macOS («¿Seguro que quieres…?»): `logo`, `rrst`, `rsdn`.
        Action::LogOut => script("tell application \"loginwindow\" to «event aevtlogo»"),
        Action::Restart => script("tell application \"loginwindow\" to «event aevtrrst»"),
        Action::ShutDown => script("tell application \"loginwindow\" to «event aevtrsdn»"),
        // El Finder muestra su confirmación de siempre.
        Action::Trash => script("tell application \"Finder\" to empty trash"),
        _ => Ok(()),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn system_action(_: Action) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puntaje_como_atic() {
        assert_eq!(score("chr", "Google Chrome"), Some(50));
        assert_eq!(score("goo", "Google Chrome"), Some(100));
        assert_eq!(score("chorme", "Google Chrome"), Some(40));
        // «gc» queda a un error de «go»: 40, igual que en Atic.
        assert_eq!(score("gc", "Google Chrome"), Some(40));
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        assert!(is_subsequence(&chars("gchr"), &chars("google chrome")));
        assert!(!is_subsequence(&chars("zx"), &chars("google chrome")));
        assert_eq!(score("x", "Google Chrome"), None);
        // Sin tildes en ningún lado.
        assert_eq!(score("musica", "Música"), Some(100));
    }

    #[test]
    fn impresor_encuentra_el_panel_de_impresoras_y_atajos_la_seccion_de_atic() {
        let mut all = actions_list();
        all.extend(crate::launcher_extra::atic_settings_sections());
        all.extend(crate::launcher_extra::settings_panes());
        let best = |query: &str| {
            all.iter()
                .filter_map(|item| item_score(query, item).map(|s| (s, item)))
                .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.title.cmp(&a.1.title)))
                .map(|(_, item)| item.target.clone())
        };
        if cfg!(any(windows, target_os = "macos")) {
            let printers = best("impresor");
            assert!(matches!(&printers, Some(Target::Open(url)) if url.contains("rint")), "{printers:?}");
        }
        assert!(matches!(best("atajos"), Some(Target::AticSettings(crate::settings::Section::Shortcuts))));
        // «bloquear» sigue siendo la acción, no un panel que lo nombre entre sus palabras.
        assert!(matches!(best("bloquear"), Some(Target::Action(Action::Lock))));
    }

    #[test]
    fn claude_code_y_atic_code_abren_atic_code() {
        let mut all = actions_list();
        all.push(Item {
            id: "code-space:1".into(),
            title: "Claude Code · atic".into(),
            subtitle: "Nueva sesión en /Users/x/dev/atic".into(),
            target: Target::CodeWorkspace(1),
            is_app: false,
            exe: None,
            aliases: &[],
        });
        let best = |query: &str| {
            all.iter()
                .filter_map(|item| item_score(query, item).map(|s| (s, item)))
                .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.title.cmp(&a.1.title)))
                .map(|(_, item)| item.id.to_string())
        };
        assert_eq!(best("claude code").as_deref(), Some("action:claude"));
        assert_eq!(best("atic code").as_deref(), Some("action:code"));
        assert_eq!(best("claude atic").as_deref(), Some("code-space:1"));
        assert_eq!(best("ocr").as_deref(), Some("action:copy-text"));
        assert_eq!(best("preferencias").as_deref(), Some("action:settings"));
    }

    #[test]
    fn las_carpetas_no_tapan_apps_ni_acciones() {
        let folder = |name: &str| Item {
            id: format!("folder:/Users/x/dev/{name}").into(),
            title: name.to_string().into(),
            subtitle: format!("~/dev/{name}").into(),
            target: Target::Folder(format!("/Users/x/dev/{name}").into()),
            is_app: false,
            exe: None,
            aliases: &[],
        };
        let mut all = actions_list();
        all.push(Item {
            id: "app:notion".into(),
            title: "Notion".into(),
            subtitle: "Aplicación".into(),
            target: Target::Path("Notion.app".into()),
            is_app: true,
            exe: None,
            aliases: &[],
        });
        all.extend(["atic", "notion", "reuniones-2026", "gpui-m3"].map(folder));
        let ranked = |query: &str| {
            let mut scored: Vec<(u32, &Item)> =
                all.iter().filter_map(|item| item_score(query, item).map(|s| (s, item))).collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
            scored.into_iter().map(|(_, item)| item.id.to_string()).collect::<Vec<_>>()
        };
        // «atic» sigue dando primero Atic Code; la carpeta aparece después.
        let atic = ranked("atic");
        assert_eq!(atic[0], "action:code");
        assert!(atic.contains(&"folder:/Users/x/dev/atic".to_string()));
        // Una app con el mismo nombre va antes que la carpeta.
        assert_eq!(ranked("notion")[..2], ["app:notion", "folder:/Users/x/dev/notion"]);
        // Y una acción, también: «reuniones» es la acción.
        assert_eq!(ranked("reuniones")[0], "action:meetings");
        // Por su nombre, la carpeta sale primero si nada más calza.
        assert_eq!(ranked("gpui")[0], "folder:/Users/x/dev/gpui-m3");
        // Solo por el nombre, no por la ruta del subtítulo.
        assert!(!ranked("dev").iter().any(|id| id.starts_with("folder:")));
    }

    #[test]
    fn rutas_de_vscode() {
        if cfg!(windows) {
            assert_eq!(file_uri_to_path("file:///c%3A/Users/x/mi%20app"), Some(PathBuf::from(r"c:\Users\x\mi app")));
        } else {
            assert_eq!(file_uri_to_path("file:///Users/x/mi%20app"), Some(PathBuf::from("/Users/x/mi app")));
            assert_eq!(file_uri_to_path("file:///Users/x/a%C3%B1o"), Some(PathBuf::from("/Users/x/año")));
        }
        assert_eq!(file_uri_to_path("vscode-remote://ssh-remote+x/home"), None);
    }

    #[test]
    fn las_acciones_no_tapan_a_las_apps() {
        let app = Item {
            id: "app:chrome".into(),
            title: "Google Chrome".into(),
            subtitle: "Aplicación".into(),
            target: Target::Path("chrome.lnk".into()),
            is_app: true,
            exe: None,
            aliases: &[],
        };
        let lock = actions_list()
            .into_iter()
            .find(|item| item.id.as_ref() == "action:sys-lock")
            .unwrap();
        assert!(item_score("chr", &app) > item_score("chr", &lock));
        // Por subtítulo, solo si lo contiene: «sesion» encuentra Bloquear.
        assert_eq!(item_score("sesion", &lock), Some(30));
    }

    #[test]
    fn sin_texto_parte_por_las_caras() {
        let sections = emoji::sections("", &[]);
        assert_eq!(emoji::all()[sections[0].items[0]].ch.as_ref(), "😀");
    }

    #[test]
    fn emoji_en_espanol() {
        let hits = emoji::search(emoji::all(), "corazon rojo", 160);
        assert!(!hits.is_empty());
        assert!(hits.iter().take(5).any(|&i| emoji::all()[i].ch.as_ref() == "❤️"));
        assert!(emoji::search(emoji::all(), "zzzz qqq", 160).is_empty());
    }

    #[test]
    fn calculadora_de_atic() {
        let result = crate::calc::evaluate_with("2+2*3", None, crate::calc::Locale::Es);
        assert_eq!(result.map(|r| r.value), Some("8".into()));
        assert!(crate::calc::evaluate_with("chrome", None, crate::calc::Locale::Es).is_none());
    }
}

// --- En la pill ----------------------------------------------------------------

impl crate::Pill {
    /// El atajo abre el lanzador en el notch; con él abierto, lo cierra.
    pub(crate) fn toggle_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.capture.is_some() || self.board.is_some() || self.color.is_some() {
            return;
        }
        if self.panel_open && self.notch_tool == crate::NotchTool::Apps {
            self.close_panel(true, cx);
            return;
        }
        self.open_notch(crate::NotchTool::Apps, window, cx);
    }

    pub(crate) fn launcher_event(
        &mut self,
        event: &LauncherEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match event {
            LauncherEvent::Close => return self.close_panel(true, cx),
            LauncherEvent::Paste(text) => return self.paste_text(text.clone(), cx),
            LauncherEvent::OpenInEditor(path) => {
                self.close_panel(false, cx);
                if let Err(error) = open_in_editor(path) {
                    eprintln!("lanzador: {error}");
                }
                return cx.notify();
            }
            LauncherEvent::Run(target) => target.clone(),
        };
        println!("lanzador → {target:?}");
        match target {
            Target::Copy(value) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(value));
                self.close_panel(true, cx);
            }
            // La app nueva se lleva el foco: no se devuelve a la anterior.
            Target::Path(_) | Target::Aumid(_) => {
                self.close_panel(false, cx);
                cx.background_spawn(async move {
                    if let Err(error) = launch(&target) {
                        eprintln!("lanzador: {error}");
                    }
                })
                .detach();
            }
            // Un panel del sistema, la web o un programa (`open`, `ShellExecuteW`).
            Target::Open(url) => {
                self.close_panel(false, cx);
                if let Err(error) = shell_open(&url) {
                    eprintln!("lanzador: {error}");
                }
            }
            Target::File(path) => {
                self.close_panel(false, cx);
                if let Err(error) = crate::paths::open(&path) {
                    eprintln!("lanzador: no se pudo abrir {}: {error}", path.display());
                }
            }
            Target::AticSettings(section) => {
                self.close_panel(false, cx);
                crate::settings::open_at(section, cx);
            }
            Target::SystemSearch(query) => {
                self.close_panel(false, cx);
                if let Err(error) = crate::launcher_extra::spotlight(&query) {
                    eprintln!("lanzador: {error}");
                }
            }
            // El Finder (`open`) o el Explorador.
            Target::Folder(path) => {
                self.close_panel(false, cx);
                if let Err(error) = crate::paths::open(&path) {
                    eprintln!("lanzador: no se pudo abrir {}: {error}", path.display());
                }
            }
            Target::CodeWorkspace(workspace) => {
                self.close_panel(false, cx);
                self.new_code_session(Some(workspace), cx);
            }
            Target::Action(action) => {
                self.close_panel(false, cx);
                match action {
                    Action::Capture => self.start_capture(false, window, cx),
                    Action::Board => self.start_board(window, cx),
                    Action::Color => self.start_color(window, cx),
                    Action::Clipboard => self.open_notch(crate::NotchTool::Clipboard, window, cx),
                    Action::Textos => self.open_notch(crate::NotchTool::Textos, window, cx),
                    Action::Flip => self.start_flip(window, cx),
                    Action::Code => self.open_code(cx),
                    Action::ClaudeSession => self.new_code_session(None, cx),
                    Action::LooseChat => {
                        self.open_code(cx);
                        if let Some(handle) = self.code {
                            let _ = handle.update(cx, |view, window, cx| view.new_loose_chat(window, cx));
                        }
                    }
                    Action::Meetings => crate::meetings::show(cx),
                    Action::RecordMeeting => self.studio.update(cx, |studio, cx| studio.toggle_recording(cx)),
                    Action::Settings => crate::settings::open(cx),
                    Action::Agents => self.open_notch(crate::NotchTool::Agentes, window, cx),
                    Action::Media => self.open_notch(crate::NotchTool::Media, window, cx),
                    Action::SystemPanel => self.open_notch(crate::NotchTool::Sistema, window, cx),
                    Action::CopyText => self.start_text_select(window, cx),
                    Action::Pomodoro => self.open_notch(crate::NotchTool::Pomodoro, window, cx),
                    Action::Phone => self.open_notch(crate::NotchTool::Celular, window, cx),
                    system => {
                        if let Some(target) = self.paste_target.take() {
                            crate::paste::force_foreground(target);
                        }
                        if let Err(error) = system_action(system) {
                            eprintln!("lanzador: {error}");
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    /// Atic Code al frente con una sesión nueva lista para escribir: en ese
    /// espacio, o en el activo.
    fn new_code_session(&mut self, workspace: Option<u64>, cx: &mut Context<Self>) {
        self.open_code(cx);
        if let Some(handle) = self.code {
            let _ = handle.update(cx, |view, window, cx| view.start_session(workspace, window, cx));
        }
    }
}
