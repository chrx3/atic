//! Textos como notch: la franja es el buscador y debajo va la lista de
//! fragmentos guardados. Pegar un fragmento expande sus variables
//! (`{fecha}`, `{hora}`, `{portapapeles}`…).
//!
//! Lo primero son las **tareas** (`tasks.rs`): se escriben en la franja y
//! llegan solas desde los resúmenes de Reuniones. Después, las tres pestañas
//! de Textos en Atic: los fragmentos, el **bloc** (una
//! sola nota que se guarda sola, en el mismo `scratchpad.json` que usa Atic) y
//! el **tablero** del flip (sus notas de texto y listas, para pegarlas; el giro
//! de la ventana no está en el prototipo).
//!
//! Lee `snippets.json` de Atic (`snippets.rs` del backend) y nunca lo escribe:
//! Atic lo tiene en memoria y lo reescribiría entero. Lo que se crea o borra
//! aquí va a `snippets-local.json`, igual que el Clipboard con `local.json`.
//! Sin ningún archivo usa fragmentos de prueba.

use std::path::PathBuf;
use std::time::SystemTime;

use chrono::Local as Now;
use gpui::{
    actions, div, list, prelude::*, px, rgb, svg, AnyElement, App, ClickEvent, Context, Entity,
    EventEmitter, FocusHandle, Focusable, Hsla, KeyBinding, ListAlignment, ListState,
    SharedString, Subscription, Window,
};
use serde::{Deserialize, Serialize};

use crate::clipboard::MarkGapExt;
use crate::hover::{round_button, HoverExt};
use crate::theme::SmallText;
use gpui_m3::ShapeName;
use crate::clipboard::{fold, BAND_H, PANEL_H};
use crate::secrets;
use crate::text_area::TextArea;
use crate::text_input::{self, TextInput};

const ROW_H: f32 = 36.0;
const FOOTER_H: f32 = 26.0;
const EMPTY_H: f32 = 90.0;
const SIDE_PAD: f32 = 8.0;
/// Una tarea: su casilla, el texto y, si salió de una, la reunión.
const TASK_ROW_H: f32 = 34.0;
/// Arriba de la lista: las hechas hoy del total, su barra y los botones.
const TASKS_HEAD_H: f32 = 76.0;
/// El campo para escribir una tarea, bajo el contador.
const TASK_INPUT_H: f32 = 40.0;
/// Largo del nombre derivado del cuerpo al crear desde el portapapeles.
const NAME_MAX: usize = 40;

actions!(
    snippets_panel,
    [
        SelectPrev,
        SelectNext,
        Confirm,
        Dismiss,
        NewFromClipboard,
        Remove,
        Quick1,
        Quick2,
        Quick3,
        Quick4,
        Quick5,
        Quick6,
        Quick7,
        Quick8,
        Quick9
    ]
);

const KEY_CONTEXT: &str = "SnippetsPanel";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("enter", Confirm, context),
        KeyBinding::new("escape", Dismiss, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-n"), NewFromClipboard, context),
        KeyBinding::new("shift-delete", Remove, context),
        // En una MacBook no hay Supr: ⌘⌫, como en el Finder.
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-backspace" } else { "shift-delete" }, Remove, context),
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

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Tareas,
    Textos,
    Bloc,
    Tablero,
}

/// Cuánto esperar tras la última tecla para guardar el bloc.
const PAD_SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(600);

pub enum SnippetEvent {
    /// El texto ya con las variables expandidas.
    Paste(String),
    Close,
}

/// Un fragmento tal como lo guarda Atic.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stored {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) body: String,
    #[serde(default)]
    pub(crate) aliases: Vec<String>,
    #[serde(default)]
    pub(crate) updated_at_ms: u64,
}

struct Snippet {
    stored: Stored,
    /// Una línea del cuerpo, con los secretos ocultos.
    preview: SharedString,
    secret: bool,
    has_vars: bool,
    folded_name: String,
    folded_aliases: Vec<String>,
    folded_body: String,
}

impl Snippet {
    fn new(stored: Stored) -> Self {
        let preview: String = snippet_preview(&stored.body);
        let secret = snippet_secret(&stored.body);
        Self {
            has_vars: snippet_has_vars(&stored.body),
            folded_name: fold(&stored.name),
            folded_aliases: stored.aliases.iter().map(|a| fold(a)).collect(),
            folded_body: fold(&stored.body),
            preview: preview.into(),
            secret,
            stored,
        }
    }

    /// Qué tan bien responde a la búsqueda; `None` si no coincide. Alias y
    /// nombre pesan más que el cuerpo, y las letras salteadas (`rvs` →
    /// «reunión de revisión») cuentan solo sobre el nombre.
    fn score(&self, query: &str) -> Option<u32> {
        if query.is_empty() {
            return Some(0);
        }
        let tokens: Vec<&str> = query.split_whitespace().collect();
        let mut total = 0;
        for token in &tokens {
            let best = self
                .folded_aliases
                .iter()
                .filter_map(|alias| {
                    if alias == token {
                        Some(100)
                    } else if alias.starts_with(token) {
                        Some(80)
                    } else {
                        None
                    }
                })
                .max()
                .or_else(|| {
                    if self.folded_name.starts_with(token) {
                        Some(70)
                    } else if self
                        .folded_name
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|word| word.starts_with(token))
                    {
                        Some(60)
                    } else if self.folded_name.contains(token) {
                        Some(45)
                    } else if self.folded_body.contains(token) {
                        Some(30)
                    } else if is_subsequence(token, &self.folded_name) {
                        Some(15)
                    } else {
                        None
                    }
                })?;
            total += best;
        }
        Some(total)
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut hay = haystack.chars();
    needle.chars().all(|n| hay.any(|h| h == n))
}

/// Variables que se expanden al pegar, con la clave de lo que se muestra en el pie.
const VARIABLES: [(&str, &str); 4] = [
    ("{fecha}", "pill.snippets.varDate"),
    ("{hora}", "pill.snippets.varTime"),
    ("{fecha_hora}", "pill.snippets.varDateTime"),
    ("{portapapeles}", "pill.snippets.varClipboard"),
];

/// Reemplaza las variables; lo que no se reconoce queda tal cual.
pub(crate) fn expand(body: &str, clipboard: &str) -> String {
    let now = Now::now();
    body.replace("{fecha_hora}", &now.format("%d-%m-%Y %H:%M").to_string())
        .replace("{fecha}", &now.format("%d-%m-%Y").to_string())
        .replace("{hora}", &now.format("%H:%M").to_string())
        .replace("{portapapeles}", clipboard)
}

/// Si el cuerpo parece guardar un secreto (el mismo criterio que el candado
/// de la fila en Textos).
pub(crate) fn snippet_secret(body: &str) -> bool {
    secrets::mask(body).1
}

/// Una línea del cuerpo con los secretos ocultos, como la vista previa de la fila.
pub(crate) fn snippet_preview(body: &str) -> String {
    let (shown, _) = secrets::mask(body);
    shown.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect()
}

/// Si el cuerpo usa alguna variable de las que se expanden al pegar.
pub(crate) fn snippet_has_vars(body: &str) -> bool {
    VARIABLES.iter().any(|(name, _)| body.contains(name))
}

#[derive(Default, Serialize, Deserialize)]
struct Local {
    #[serde(default)]
    added: Vec<Stored>,
    #[serde(default)]
    hidden: Vec<String>,
}

fn local_file() -> Option<PathBuf> {
    crate::paths::file("snippets-local.json")
}

impl Local {
    fn load() -> Self {
        local_file().and_then(|path| atic_core::load_json(&path)).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = local_file() else {
            return;
        };
        if let Ok(raw) = serde_json::to_string_pretty(self) {
            if let Err(error) = atic_core::write_atomic_str(&path, &raw) {
                tracing::warn!(%error, "textos: no se guardaron los propios");
            }
        }
    }
}

/// `%APPDATA%\ciat\atic\data\snippets\snippets.json`, o la carpeta de
/// `ATIC_SNIPPETS_DIR`.
fn atic_file() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ATIC_SNIPPETS_DIR") {
        return Some(PathBuf::from(dir).join("snippets.json"));
    }
    Some(crate::paths::atic_data_dir()?.join("snippets").join("snippets.json"))
}

fn atic_data_dir() -> Option<PathBuf> {
    crate::paths::atic_data_dir()
}

/// `scratchpad.json` junto a `snippets.json`: `{ body, updatedAtMs }`.
fn pad_file() -> Option<PathBuf> {
    atic_file().map(|file| file.with_file_name("scratchpad.json"))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pad {
    #[serde(default)]
    body: String,
    #[serde(default)]
    updated_at_ms: u64,
}

/// Cuántas veces este proceso guardó el bloc. El panel lo compara con el
/// suyo al dibujarse y relee de disco si cambió (como `tasks::version`): así
/// ve al tiro lo que escribió una acción `notes.*` en vez de pisarlo con su
/// copia al autoguardar.
static PAD_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// La versión del bloc guardado en este proceso (ver `PAD_VERSION`).
pub(crate) fn pad_version() -> u64 {
    PAD_VERSION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Cuántas veces llegaron textos de otro equipo: el panel relee los propios.
static TEXTS_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn texts_version() -> u64 {
    TEXTS_VERSION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Para sumar textos desde fuera del panel (un traspaso o una copia): corre
/// `work` con el candado del bloc y al terminar el panel relee todo. `work` no
/// puede llamar a `save_pad` ni a `update_pad`: el candado no es reentrante.
pub(crate) fn importing<T>(work: impl FnOnce() -> T) -> T {
    let _guard = pad_lock();
    let out = work();
    PAD_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    TEXTS_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    out
}

pub(crate) fn load_pad() -> String {
    pad_file()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str::<Pad>(&raw).ok())
        .map(|pad| pad.body)
        .unwrap_or_default()
}

/// Un cambio del bloc a la vez: el autoguardado del panel y `notes.set`
/// corren en hilos distintos. No es reentrante: lo de adentro usa `write_pad`.
fn pad_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn save_pad(body: &str) -> bool {
    let _guard = pad_lock();
    write_pad(body)
}

/// Relee el bloc, lo cambia con `change` y lo guarda, todo bajo el candado:
/// lo que se agregue a la vez desde otro lado no se pierde. Devuelve el bloc
/// guardado.
pub(crate) fn update_pad(change: impl FnOnce(&str) -> Result<String, String>) -> Result<String, String> {
    let _guard = pad_lock();
    let next = change(&load_pad())?;
    if !write_pad(&next) {
        return Err("No se pudo guardar el bloc en este equipo.".to_string());
    }
    Ok(next)
}

fn write_pad(body: &str) -> bool {
    let Some(path) = pad_file() else {
        return false;
    };
    let pad = Pad {
        body: body.to_string(),
        updated_at_ms: now_ms(),
    };
    let Ok(raw) = serde_json::to_string_pretty(&pad) else {
        return false;
    };
    // Escribir a un lado y renombrar: un corte a medias no deja el bloc roto.
    let ok = atic_core::write_atomic_str(&path, &raw).is_ok();
    if ok {
        PAD_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    ok
}

/// Los bloques de texto y de listas del tablero (`notes/atic-tablero`).
/// Imágenes y trazos no se pegan como texto y se omiten.
fn load_board() -> Vec<Stored> {
    let dir = std::env::var_os("ATIC_NOTES_DIR")
        .map(PathBuf::from)
        .or_else(|| atic_data_dir().map(|dir| dir.join("notes")));
    let Some(file) = dir.map(|dir| dir.join("atic-tablero").join("note.json")) else {
        return Vec::new();
    };
    let Some(note) = std::fs::read_to_string(file)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
    else {
        return Vec::new();
    };
    let pages = note["pages"].as_array().cloned().unwrap_or_default();
    // El tablero es la página sin título.
    let page = pages
        .iter()
        .find(|page| page["title"].as_str().is_some_and(str::is_empty))
        .or(pages.first());
    let Some(blocks) = page.and_then(|page| page["blocks"].as_array()) else {
        return Vec::new();
    };
    blocks
        .iter()
        .enumerate()
        .filter_map(|(index, block)| {
            let (label, body) = match block["kind"].as_str()? {
                "text" => (crate::i18n::t("pill.snippets.labelNote"), block["body"].as_str()?.to_string()),
                "check" => {
                    let lines: Vec<String> = block["items"]
                        .as_array()?
                        .iter()
                        .map(|item| {
                            let done = item["done"].as_bool().unwrap_or(false);
                            format!(
                                "- [{}] {}",
                                if done { "x" } else { " " },
                                item["text"].as_str().unwrap_or("")
                            )
                        })
                        .collect();
                    (crate::i18n::t("pill.snippets.labelList"), lines.join("\n"))
                }
                _ => return None,
            };
            if body.trim().is_empty() {
                return None;
            }
            let first: String = body
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("")
                .trim()
                .chars()
                .take(NAME_MAX)
                .collect();
            Some(Stored {
                id: format!("board-{index}"),
                name: format!("{label} · {first}"),
                body,
                aliases: Vec::new(),
                updated_at_ms: 0,
            })
        })
        .collect()
}

/// Los textos guardados como (nombre, cuerpo), del más reciente al más viejo:
/// lo mismo que muestra Textos, para el cajón del tablero.
pub(crate) fn texts() -> Vec<(String, String)> {
    let local = Local::load();
    let mut stored = load_atic().unwrap_or_else(|| {
        if local.added.is_empty() {
            mock_snippets()
        } else {
            Vec::new()
        }
    });
    stored.extend(local.added.iter().cloned());
    stored.retain(|s| !local.hidden.contains(&s.id));
    stored.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
    stored.into_iter().map(|s| (s.name, s.body)).collect()
}

fn load_atic() -> Option<Vec<Stored>> {
    let raw = std::fs::read_to_string(atic_file()?).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Los fragmentos guardados, del más reciente al más viejo: los de Atic más
/// los creados aquí, sin los borrados. Lo mismo que muestra Textos, menos los
/// de prueba (que solo existen en pantalla cuando no hay ningún archivo): una
/// acción no debe entregar datos inventados como si fueran del usuario.
pub(crate) fn stored_snippets() -> Vec<Stored> {
    let local = Local::load();
    let mut stored = load_atic().unwrap_or_default();
    stored.extend(local.added.iter().cloned());
    stored.retain(|s| !local.hidden.contains(&s.id));
    stored.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
    stored
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

struct Colors {
    text: Hsla,
    muted: Hsla,
    faint: Hsla,
    /// El esquema de la pill en Expressive; `None` en Atic.
    m3: Option<gpui_m3::Scheme>,
}

impl Colors {
    /// Los del estilo de la pill: en Expressive, los roles de su esquema.
    fn current() -> Self {
        match crate::pill_look::content_scheme() {
            Some(s) => Self { text: s.on_surface, muted: s.on_surface_variant, faint: s.on_surface_variant, m3: Some(s) },
            None => Self {
                text: rgb(0xf0f0ea).into(),
                muted: rgb(0x9a9a90).into(),
                faint: rgb(0x6e6e66).into(),
                m3: None,
            },
        }
    }
}

pub struct SnippetsPanel {
    all: Vec<Snippet>,
    /// Índices en `all`, en el orden en que se muestran.
    shown: Vec<usize>,
    selected: usize,
    list: ListState,
    search: Entity<TextInput>,
    /// La franja en Tareas: escribir y Enter agrega una.
    new_task: Entity<TextInput>,
    _new_task_changed: Subscription,
    tasks: crate::tasks::Tasks,
    /// La versión de `crate::tasks` al leer `tasks` por última vez: si una
    /// acción externa la sube, el panel relee en el próximo dibujo (ver
    /// `render`) en vez de seguir mostrando su copia.
    tasks_version: u64,
    /// Lo que dijo «Traer de Reuniones» la última vez, en el pie; y si está
    /// leyendo.
    task_notice: Option<String>,
    importing: bool,
    pub pinned: bool,
    /// El notch pinta su marca a la izquierda del buscador.
    pub mark_gap: bool,
    /// El tope de alto del panel: en un costado, casi toda la pantalla (lo
    /// pone la pill); si no, el de siempre.
    pub max_height: Option<f32>,
    from_atic: bool,
    tab: Tab,
    area: Entity<TextArea>,
    /// El bloc tiene cambios sin guardar, y cuántas ediciones van (para que
    /// solo guarde la última tras una ráfaga).
    pad_dirty: bool,
    pad_edits: u64,
    pad_saved: bool,
    /// La versión de `save_pad` al leer el bloc por última vez: si una
    /// acción externa la sube, el panel relee en el próximo dibujo.
    pad_version: u64,
    texts_version: u64,
    _area_changed: Subscription,
    colors: Colors,
    local: Local,
    _search_changed: Subscription,
}

impl EventEmitter<SnippetEvent> for SnippetsPanel {}

impl Focusable for SnippetsPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.tab {
            Tab::Tareas => self.new_task.focus_handle(cx),
            _ => self.search.focus_handle(cx),
        }
    }
}

impl SnippetsPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let colors = Colors::current();
        let search = cx.new(|cx| {
            TextInput::new(crate::i18n::t("pill.snippets.search"), colors.text, colors.muted, colors.text, cx)
        });
        let new_task = cx.new(|cx| {
            TextInput::new(crate::i18n::t("pill.tasks.placeholder"), colors.text, colors.muted, colors.text, cx)
        });
        // «Agregar» se enciende con algo escrito.
        let new_task_changed = cx.subscribe(&new_task, |_, _, _: &text_input::Changed, cx| cx.notify());
        let search_changed = cx.subscribe(&search, |panel, _, _: &text_input::Changed, cx| {
            panel.refilter(cx);
        });
        let area = cx.new(|cx| {
            TextArea::new(
                crate::i18n::t("pill.snippets.notepadPlaceholder"),
                colors.text,
                colors.faint,
                colors.text,
                cx,
            )
        });
        let area_changed = cx.subscribe(&area, |panel, _, _: &text_input::Changed, cx| {
            panel.pad_changed(cx);
        });
        let mut panel = Self {
            all: Vec::new(),
            shown: Vec::new(),
            selected: 0,
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            search,
            new_task,
            _new_task_changed: new_task_changed,
            tasks: crate::tasks::Tasks::load(),
            tasks_version: crate::tasks::version(),
            task_notice: None,
            importing: false,
            pinned: false,
            mark_gap: true,
            max_height: None,
            from_atic: false,
            tab: Tab::Tareas,
            area,
            pad_dirty: false,
            pad_edits: 0,
            pad_saved: false,
            pad_version: pad_version(),
            texts_version: texts_version(),
            _area_changed: area_changed,
            colors,
            local: Local::load(),
            _search_changed: search_changed,
        };
        panel.reload(cx);
        panel
    }

    /// Al abrir: buscador vacío, y se relee lo que Atic haya guardado.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Tareas;
        self.search.update(cx, |search, cx| search.clear(cx));
        self.new_task.update(cx, |input, cx| input.clear(cx));
        self.local = Local::load();
        self.texts_version = texts_version();
        self.reload(cx);
        // Al abrir solo se relee lo guardado: los resúmenes nuevos llegan
        // solos al generarse, y el resto, con «Traer de Reuniones».
        self.tasks = crate::tasks::Tasks::load();
        self.tasks_version = crate::tasks::version();
        self.task_notice = None;
    }

    /// «Traer de Reuniones», a mano: las tareas de los resúmenes que todavía
    /// no se leyeron (en otro hilo: abre la base de las grabaciones).
    fn import_tasks(&mut self, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        self.importing = true;
        self.task_notice = Some(crate::i18n::t("pill.tasks.importing").to_string());
        cx.notify();
        cx.spawn(async move |panel, cx| {
            let (tasks, added) = cx
                .background_spawn(async move {
                    let mut tasks = crate::tasks::Tasks::load();
                    let added = crate::tasks::import_meetings(&mut tasks);
                    (tasks, added)
                })
                .await;
            let _ = panel.update(cx, |panel, cx| {
                panel.tasks = tasks;
                panel.importing = false;
                panel.task_notice = Some(match added {
                    0 => crate::i18n::t("pill.tasks.importedNone").to_string(),
                    n => crate::i18n::tf("pill.tasks.imported", &[("n", &n)]),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn add_task(&mut self, cx: &mut Context<Self>) {
        let text = self.new_task.read(cx).text().to_string();
        if text.trim().is_empty() {
            return;
        }
        let _ = self.tasks.add(&text);
        self.new_task.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    /// El bloc se relee al abrir, salvo que haya algo sin guardar.
    fn load_pad_into_area(&mut self, cx: &mut Context<Self>) {
        if self.pad_dirty {
            return;
        }
        let body = load_pad();
        self.area.update(cx, |area, cx| area.set_text(&body, cx));
        self.pad_version = pad_version();
        self.pad_saved = false;
    }

    fn pad_changed(&mut self, cx: &mut Context<Self>) {
        self.pad_dirty = true;
        self.pad_saved = false;
        self.pad_edits += 1;
        let edits = self.pad_edits;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAD_SAVE_DELAY).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.pad_edits == edits {
                    panel.save_pad_now(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn save_pad_now(&mut self, cx: &mut Context<Self>) {
        if !self.pad_dirty {
            return;
        }
        let body = self.area.read(cx).text().to_string();
        if save_pad(&body) {
            self.pad_dirty = false;
            self.pad_saved = true;
            // Lo guardado es lo que el área ya muestra: el panel queda al día
            // sin releerse a sí mismo en el próximo dibujo.
            self.pad_version = pad_version();
        }
        cx.notify();
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        if self.tab == Tab::Bloc {
            self.save_pad_now(cx);
        }
        self.tab = tab;
        self.search.update(cx, |search, cx| search.clear(cx));
        match tab {
            Tab::Bloc => {
                self.load_pad_into_area(cx);
                window.focus(&self.area.focus_handle(cx), cx);
            }
            Tab::Tareas => {
                self.tasks = crate::tasks::Tasks::load();
                self.tasks_version = crate::tasks::version();
                window.focus(&self.new_task.focus_handle(cx), cx);
            }
            _ => {
                self.reload(cx);
                window.focus(&self.search.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.tab == Tab::Bloc {
            self.load_pad_into_area(cx);
            cx.notify();
            return;
        }
        if self.tab == Tab::Tablero {
            self.all = load_board().into_iter().map(Snippet::new).collect();
            self.refilter(cx);
            return;
        }
        let atic = load_atic();
        self.from_atic = atic.is_some();
        let mut stored = atic.unwrap_or_else(|| {
            if self.local.added.is_empty() {
                mock_snippets()
            } else {
                Vec::new()
            }
        });
        stored.extend(self.local.added.iter().cloned());
        stored.retain(|s| !self.local.hidden.contains(&s.id));
        // Lo último que se tocó, primero.
        stored.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
        self.all = stored.into_iter().map(Snippet::new).collect();
        self.refilter(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = fold(self.search.read(cx).text());
        let query = query.trim();
        let mut scored: Vec<(u32, usize)> = self
            .all
            .iter()
            .enumerate()
            .filter_map(|(index, snippet)| snippet.score(query).map(|score| (score, index)))
            .collect();
        // Estable: con el mismo puntaje manda el orden por reciente.
        scored.sort_by_key(|&(score, _)| std::cmp::Reverse(score));
        self.shown = scored.into_iter().map(|(_, index)| index).collect();
        self.list.reset(self.shown.len());
        self.selected = 0;
        self.list.scroll_to_reveal_item(0);
        cx.notify();
    }

    /// El alto que necesita el notch, con la franja.
    pub fn desired_height(&self) -> f32 {
        if self.tab == Tab::Bloc {
            return PANEL_H;
        }
        // En M3 el estado vacío lleva su forma grande.
        let empty_h = if self.colors.m3.is_some() { crate::hover::M3_EMPTY_H } else { EMPTY_H };
        if self.tab == Tab::Tareas {
            let body = TASKS_HEAD_H
                + TASK_INPUT_H
                + 8.0
                + match self.tasks.items.len() {
                    0 => empty_h,
                    n => n as f32 * TASK_ROW_H + 8.0,
                };
            return (BAND_H + body + FOOTER_H + SIDE_PAD).min(self.max_height.unwrap_or(PANEL_H));
        }
        let body = if self.shown.is_empty() {
            empty_h
        } else {
            self.shown.len() as f32 * ROW_H
        };
        (BAND_H + body + FOOTER_H + SIDE_PAD).min(self.max_height.unwrap_or(PANEL_H))
    }

    fn select(&mut self, index: usize, reveal: bool, cx: &mut Context<Self>) {
        let index = index.min(self.shown.len().saturating_sub(1));
        if index == self.selected {
            return;
        }
        self.selected = index;
        if reveal {
            self.list.scroll_to_reveal_item(index);
        }
        cx.notify();
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(1), true, cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + 1, true, cx);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if self.tab == Tab::Tareas {
            self.add_task(cx);
            return;
        }
        self.paste(self.selected, cx);
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        if !self.pinned {
            cx.emit(SnippetEvent::Close);
        }
    }

    /// Ctrl+1..9 pega la N-ésima fila visible.
    fn paste(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.tab == Tab::Tareas {
            return;
        }
        if self.tab == Tab::Bloc {
            return;
        }
        let Some(&index) = self.shown.get(row) else {
            return;
        };
        let clipboard = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        let text = expand(&self.all[index].stored.body, &clipboard);
        cx.emit(SnippetEvent::Paste(text));
    }

    /// Guarda lo copiado como fragmento nuevo, con el nombre sacado de su
    /// primera línea (como las notas de Atic: no se pide nombre antes de
    /// escribir).
    fn new_from_clipboard(&mut self, _: &NewFromClipboard, _: &mut Window, cx: &mut Context<Self>) {
        self.create_from_clipboard(cx);
    }

    fn create_from_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.tab != Tab::Textos {
            return;
        }
        let Some(body) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if body.trim().is_empty() {
            return;
        }
        let name: String = body
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(NAME_MAX)
            .collect();
        // Sobre lo que hay en disco: pudieron llegar textos de otro equipo.
        self.local = Local::load();
        self.local.added.push(Stored {
            id: format!("local-{}", now_ms()),
            name,
            body,
            aliases: Vec::new(),
            updated_at_ms: now_ms(),
        });
        self.local.save();
        self.reload(cx);
    }

    fn remove(&mut self, row: usize, cx: &mut Context<Self>) {
        // El tablero es de Atic y el bloc no es una lista.
        if self.tab != Tab::Textos {
            return;
        }
        let Some(&index) = self.shown.get(row) else {
            return;
        };
        let id = self.all[index].stored.id.clone();
        self.local = Local::load();
        self.local.added.retain(|s| s.id != id);
        if !self.local.hidden.contains(&id) {
            self.local.hidden.push(id);
        }
        self.local.save();
        let keep = self.selected;
        self.reload(cx);
        self.select(keep, true, cx);
    }

    fn remove_selected(&mut self, _: &Remove, _: &mut Window, cx: &mut Context<Self>) {
        self.remove(self.selected, cx);
    }

    fn icon_button(
        &self,
        id: &'static str,
        icon: &'static str,
        tip: &'static str,
        active: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (text, faint) = (self.colors.text, self.colors.faint);
        if let Some(s) = self.colors.m3 {
            let on_click = cx.listener(move |panel, _: &ClickEvent, _, cx| on_click(panel, cx));
            return crate::hover::round_button_m3(id, icon, tip, active, id == "snip-pin", s, on_click);
        }
        round_button(
            id,
            icon,
            tip,
            active,
            text,
            faint,
            cx.listener(move |panel, _: &ClickEvent, _, cx| on_click(panel, cx)),
        )
    }

    fn tab_button(
        &self,
        id: &'static str,
        icon: &'static str,
        tab: Tab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (text, faint) = (self.colors.text, self.colors.faint);
        let active = self.tab == tab;
        let tip = match tab {
            Tab::Tareas => crate::i18n::t("pill.tasks.tab"),
            Tab::Textos => crate::i18n::t("pill.snippets.tabTexts"),
            Tab::Bloc => crate::i18n::t("pill.snippets.tabNotepad"),
            Tab::Tablero => crate::i18n::t("pill.snippets.tabBoard"),
        };
        let on_click = cx.listener(move |panel, _: &ClickEvent, window, cx| panel.set_tab(tab, window, cx));
        // En Expressive, las pestañas son un grupo de botones conectado: la
        // elegida, píldora en el contenedor secundario.
        if let Some(s) = self.colors.m3 {
            let index = match tab {
                Tab::Tareas => 0,
                Tab::Textos => 1,
                Tab::Bloc => 2,
                Tab::Tablero => 3,
            };
            return crate::hover::m3_segment(id, (index, 4), active, Some(icon), None, tip, (28., false), s, on_click);
        }
        round_button(id, icon, tip, active, text, faint, on_click)
    }

    fn render_band(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(BAND_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .when(self.mark_gap, |el| {
                el.mark_gap("snip-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SnippetEvent::Close)), SIDE_PAD)
            })
            .when(!self.mark_gap, |el| {
                el.pr(px(SIDE_PAD)).pl(px(14.)).child(
                    svg()
                        .path(crate::icons::themed("icons/search.svg"))
                        .size(px(13.))
                        .flex_none()
                        .mr(px(6.))
                        .text_color(self.colors.faint),
                )
            })
            .child(if self.tab == Tab::Tareas {
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(self.colors.muted)
                    .child(crate::i18n::t("pill.tasks.tab"))
                    .into_any_element()
            } else if self.tab == Tab::Bloc {
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(self.colors.muted)
                    .child(crate::i18n::t("pill.snippets.tabNotepad"))
                    .into_any_element()
            } else if let Some(s) = self.colors.m3 {
                // El buscador como SearchBar de M3.
                crate::hover::m3_search_bar(&s, self.search.clone()).mr(px(4.)).into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .child(self.search.clone())
                    .into_any_element()
            })
            .when(self.tab == Tab::Textos, |el| {
                el.child(self.icon_button(
                    "snip-new",
                    "icons/plus.svg",
                    crate::keymap::hint(crate::i18n::t("pill.snippets.saveCopied")),
                    false,
                    |panel, cx| panel.create_from_clipboard(cx),
                    cx,
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .when(self.colors.m3.is_some(), |el| el.mx(px(4.)))
                    .child(self.tab_button("snip-tab-tareas", "icons/check.svg", Tab::Tareas, cx))
                    .child(self.tab_button("snip-tab-textos", "icons/text-align-start.svg", Tab::Textos, cx))
                    .child(self.tab_button("snip-tab-bloc", "icons/pencil.svg", Tab::Bloc, cx))
                    .child(self.tab_button("snip-tab-tablero", "icons/layers.svg", Tab::Tablero, cx)),
            )
            .child(self.icon_button(
                "snip-pin",
                "icons/pin.svg",
                if self.pinned { crate::i18n::t("pill.snippets.unpin") } else { crate::i18n::t("pill.snippets.pin") },
                self.pinned,
                |panel, cx| {
                    panel.pinned = !panel.pinned;
                    cx.notify();
                },
                cx,
            ))
    }

    /// Las tareas: las pendientes arriba; las hechas abajo, tachadas. Un clic
    /// en la casilla la marca; la × la borra.
    fn render_tasks(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.render_tasks_head(cx))
            .child(self.render_task_input(cx))
            .child(self.render_task_list(cx))
            .into_any_element()
    }

    /// Las hechas hoy del total, con su barra, y «Agregar tarea», «Traer de
    /// Reuniones» y «Borrar hechas» (como la tarjeta del vistazo).
    fn render_tasks_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (text, muted, m3) = (self.colors.text, self.colors.muted, self.colors.m3);
        let green: Hsla = m3.map_or(rgb(0x6cc48a).into(), |s| s.primary);
        let ink: Hsla = rgb(0x1a1a18).into();
        let (done, total) = self.tasks.today();
        let progress = if total == 0 { 0.0 } else { done as f32 / total as f32 };
        let has_done = self.tasks.items.iter().any(|t| t.done);
        let button = |id: &'static str, icon: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .h(px(28.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(6.))
                // Si no caben los dos, se achica el texto y no se salen del recuadro.
                .min_w_0()
                .overflow_hidden()
                .rounded(px(14.))
                .text_size(px(11.5))
                .cursor_pointer()
                .child(svg().path(crate::icons::themed(icon)).size(px(12.)).flex_none().text_color(if primary { ink } else { muted }))
                .child(div().min_w_0().truncate().child(label))
                .text_color(if primary { ink } else { muted })
                .bg(if primary { text.opacity(0.9) } else { text.opacity(0.07) })
                // Un solo `hover` por elemento (GPUI lo exige): el de siempre o, en
                // Expressive, el de M3.
                .when(m3.is_none(), |el| {
                    el.hover(move |el| el.bg(if primary { text } else { text.opacity(0.14) }).text_color(if primary { ink } else { text }))
                })
                // En Expressive, botones tonales de M3 con capa de estado.
                .when_some(m3, |el, s| {
                    el.text_color(s.on_secondary_container)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .bg(s.secondary_container)
                        .hover(move |el| {
                            el.bg(gpui_m3::theme::mix(s.on_secondary_container, s.secondary_container, 0.08))
                                .text_color(s.on_secondary_container)
                        })
                })
        };
        div()
            .h(px(TASKS_HEAD_H))
            .flex_none()
            .mx(px(SIDE_PAD))
            .mt(px(2.))
            .mb(px(6.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(14.))
            .rounded(px(if m3.is_some() { 16. } else { 14. }))
            .bg(m3.map_or(text.opacity(0.05), |s| s.surface_container_high))
            .child(
                div()
                    .w(px(120.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(2.))
                            .child(
                                div()
                                    .font_family(crate::fonts::MONO)
                                    .text_size(px(26.))
                                    .when_some(m3, |el, s| el.text_color(s.primary))
                                    .child(done.to_string()),
                            )
                            .child(div().font_family(crate::fonts::MONO).text_size(px(16.)).text_color(muted).child(format!("/{total}"))),
                    )
                    .child(div().text_size(px(11.)).text_color(muted).child(crate::i18n::t("pill.tasks.doneToday")))
                    .child(
                        div()
                            .h(px(3.))
                            .rounded_full()
                            .bg(m3.map_or(text.opacity(0.1), |s| s.surface_container_highest))
                            .child(div().h_full().w(gpui::relative(progress)).rounded_full().bg(green)),
                    ),
            )
            .child(div().flex_1())
            .child(
                button("tasks-import-head", "icons/rotate-cw.svg", crate::i18n::t("pill.tasks.fromMeetings"), false)
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| panel.import_tasks(cx))),
            )
            .when(has_done, |el| {
                el.child(
                    button("tasks-clear", "icons/check.svg", crate::i18n::t("pill.tasks.clearDone"), false)
                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                            panel.tasks.clear_done();
                            cx.notify();
                        })),
                )
            })
    }

    /// Donde se escribe una tarea: un campo a la vista con «Agregar» (o Enter).
    fn render_task_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (text, muted, m3) = (self.colors.text, self.colors.muted, self.colors.m3);
        let ink: Hsla = rgb(0x1a1a18).into();
        let empty = self.new_task.read(cx).text().trim().is_empty();
        // En Expressive: el campo en un contenedor alto y «Agregar» lleno
        // (deshabilitado, como en M3, sin texto).
        let (field, edge) = match m3 {
            Some(s) => (s.surface_container_highest, s.outline_variant),
            None => (text.opacity(0.07), text.opacity(0.12)),
        };
        let (add_fg, add_bg) = match m3 {
            Some(s) if empty => (s.on_surface.opacity(0.38), s.on_surface.opacity(0.12)),
            Some(s) => (s.on_primary, s.primary),
            None if empty => (muted, text.opacity(0.08)),
            None => (ink, text.opacity(0.9)),
        };
        div()
            .id("task-input")
            .h(px(TASK_INPUT_H))
            .flex_none()
            .mx(px(SIDE_PAD))
            .mb(px(8.))
            .pl(px(12.))
            .pr(px(5.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(TASK_INPUT_H / 2.0))
            .bg(field)
            .border_1()
            .border_color(edge)
            .cursor_text()
            .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| window.focus(&panel.new_task.focus_handle(cx), cx)))
            .child(svg().path(crate::icons::themed("icons/plus.svg")).size(px(14.)).flex_none().text_color(muted))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).child(self.new_task.clone()))
            .child(
                div()
                    .id("task-add")
                    .h(px(30.))
                    .px(px(12.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded(px(15.))
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(add_fg)
                    .bg(add_bg)
                    .cursor_pointer()
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| panel.add_task(cx)))
                    .child(crate::i18n::t("pill.tasks.addShort")),
            )
    }

    fn render_task_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let (text, muted, faint) = (self.colors.text, self.colors.muted, self.colors.faint);
        let ordered = self.tasks.ordered();
        let m3 = self.colors.m3;
        if let (true, Some(s)) = (ordered.is_empty(), m3) {
            return crate::hover::m3_empty_state(&s, ShapeName::Sunny, "icons/check.svg", crate::i18n::t("pill.tasks.empty"))
                .h(px(crate::hover::M3_EMPTY_H))
                .flex_none()
                .into_any_element();
        }
        if ordered.is_empty() {
            return div()
                .h(px(EMPTY_H))
                .px(px(SIDE_PAD + 16.))
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .text_size(px(11.))
                .text_color(muted)
                .child(crate::i18n::t("pill.tasks.empty"))
                .into_any_element();
        }
        // En Expressive, la casilla de M3: hecha, llena en el acento.
        let (green, check_ink): (Hsla, Hsla) = match self.colors.m3 {
            Some(s) => (s.primary, s.on_primary),
            None => (rgb(0x6cc48a).into(), rgb(0x1a1a18).into()),
        };
        let count = ordered.len();
        let rows = ordered.into_iter().enumerate().map(|(index, task)| {
            let id = task.id;
            let done = task.done;
            let row_id = SharedString::from(format!("task-{id}"));
            let check = div()
                .id(SharedString::from(format!("task-check-{id}")))
                .size(px(16.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .border_1()
                .border_color(if done { green } else { muted })
                .when(done, |el| el.bg(green))
                // La casilla de M3: 18 px, esquinas chicas y borde de 2 px.
                .when(m3.is_some(), |el| el.size(px(18.)).rounded(px(4.)).border_2())
                .cursor_pointer()
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    let _ = panel.tasks.toggle(id);
                    cx.notify();
                }))
                .when(done, |el| el.child(svg().path(crate::icons::themed("icons/check.svg")).size(px(11.)).text_color(check_ink)));
            let remove = div()
                .id(SharedString::from(format!("task-remove-{id}")))
                .size(px(22.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .text_size(px(13.))
                .text_color(faint)
                .hover(|el| el.text_color(text).bg(text.opacity(0.08)))
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    let _ = panel.tasks.remove(id);
                    cx.notify();
                }))
                .child("×");
            div()
                .id(row_id)
                .h(px(TASK_ROW_H))
                .flex_none()
                .mx(px(SIDE_PAD))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(10.))
                .when(m3.is_none(), |el| el.hover(|el| el.bg(text.opacity(0.05))))
                // En M3, cada tarea en su contenedor de la lista agrupada.
                .when_some(m3, |el, s| {
                    let (top, bottom) = (
                        if index == 0 { 16. } else { 4. },
                        if index + 1 == count { 16. } else { 4. },
                    );
                    el.h(px(TASK_ROW_H - 2.))
                        .mb(px(2.))
                        .rounded_tl(px(top))
                        .rounded_tr(px(top))
                        .rounded_bl(px(bottom))
                        .rounded_br(px(bottom))
                        .bg(s.surface_container_high)
                        .hover(move |el| el.bg(gpui_m3::theme::mix(s.on_surface, s.surface_container_high, 0.08)))
                })
                .child(check)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(if done { faint } else { text })
                        .when(done, |el| el.line_through())
                        .child(task.text.clone()),
                )
                .children(task.meeting.as_ref().map(|(_, title)| {
                    div()
                        .max_w(px(120.))
                        .flex_none()
                        .truncate()
                        .small_text(10.5)
                        .text_color(faint)
                        .child(title.clone())
                }))
                .child(remove)
        });
        div()
            .id("tasks")
            .flex_1()
            .min_h_0()
            .pt(px(4.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(rows)
            .into_any_element()
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        if let Some(s) = self.colors.m3 {
            return self.render_row_m3(row, s, cx);
        }
        let (text, muted, faint) = (self.colors.text, self.colors.muted, self.colors.faint);
        let snippet = &self.all[self.shown[row]];
        let selected = row == self.selected;
        let aliases = snippet.stored.aliases.first().cloned();

        let remove = div()
            .id(("snip-remove", row))
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(11.))
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                panel.remove(row, cx)
            }))
            .child(svg().path(crate::icons::themed("icons/x.svg")).size(px(12.)).text_color(muted))
            .hover_bg(("snip-remove-fx", row), text.opacity(0.0), text.opacity(0.1));

        let row_el = div()
            .id(("snip-row", row))
            .w_full()
            .h(px(ROW_H))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(10.))
            .cursor_pointer()
            .on_hover(cx.listener(move |panel, hovered: &bool, _, cx| {
                if *hovered {
                    panel.select(row, false, cx);
                }
            }))
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.paste(row, cx)))
            // La elegida la pinta la píldora de la lista, que va de una fila a otra.
            .child(crate::glide::mark_on(crate::glide::named("snippet-rows"), row as u64, selected, None))
            .child(
                div()
                    .w(px(10.))
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(faint)
                    .children((row < 9).then(|| (row + 1).to_string())),
            )
            .child(
                div()
                    .max_w(px(150.))
                    .flex_none()
                    .truncate()
                    .text_size(px(12.))
                    .child(snippet.stored.name.clone()),
            )
            .when(snippet.secret, |el| {
                el.child(
                    svg()
                        .path(crate::icons::themed("icons/lock.svg"))
                        .size(px(11.))
                        .flex_none()
                        .text_color(muted),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(faint)
                    .child(snippet.preview.clone()),
            )
            .when(snippet.has_vars, |el| {
                el.child(div().flex_none().text_size(px(11.)).text_color(muted).child("{ }"))
            })
            .children(aliases.map(|alias| {
                div()
                    .flex_none()
                    .px(px(6.))
                    .rounded(px(6.))
                    .bg(text.opacity(0.08))
                    .text_size(px(10.))
                    .text_color(muted)
                    .child(alias)
            }))
            // La fila elegida (con el cursor o las flechas) se realza con
            // transición; la × aparece fundiéndose solo con el cursor encima.
            .fx(("snip-row-fx", row), move |el, h| {
                el.bg(h.mix(text.opacity(0.0), text.opacity(if selected { 0.0 } else { 0.08 }))).child(
                    div()
                        .flex_none()
                        .opacity(h.over)
                        .when(h.over < 0.05, |el| el.invisible())
                        .child(remove),
                )
            })
            .lit(selected);
        div()
            .w_full()
            .px(px(SIDE_PAD))
            .child(row_el)
            .into_any_element()
    }

    /// Un fragmento como ListItem de M3, en una lista agrupada: su contenedor
    /// tonal (esquinas grandes en los extremos de la lista, chicas entre
    /// filas, que se cuadran al apretar), el atajo en una forma a la cabeza,
    /// el nombre y lo que dice, y al final el alias como chip. El elegido (con
    /// el cursor o las flechas) pasa al contenedor secundario.
    fn render_row_m3(&self, row: usize, s: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        let snippet = &self.all[self.shown[row]];
        let selected = row == self.selected;
        let aliases = snippet.stored.aliases.first().cloned();
        let (first, last) = (row == 0, row + 1 >= self.shown.len());

        let remove = div()
            .id(("snip-remove", row))
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                panel.remove(row, cx)
            }))
            .child(svg().path(crate::icons::themed("icons/x.svg")).size(px(13.)).text_color(s.on_surface_variant))
            .fx(("snip-remove-fx", row), move |el, h| el.bg(s.on_surface_variant.opacity(crate::pill_look::PillTokens::layer_alpha(h.t, h.press))));
        // A la cabeza, el atajo (Ctrl+1–9) en un círculo tonal; después, el ícono.
        let leading = match (row < 9).then(|| (row + 1).to_string()) {
            Some(n) => div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(s.on_surface_variant)
                .child(n)
                .into_any_element(),
            None => svg()
                .path(crate::icons::themed("icons/text-align-start.svg"))
                .size(px(13.))
                .text_color(s.on_surface_variant)
                .into_any_element(),
        };

        let row_el = div()
            .id(("snip-row", row))
            .w_full()
            .h(px(ROW_H - 2.))
            .pl(px(6.))
            .pr(px(6.))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .on_hover(cx.listener(move |panel, hovered: &bool, _, cx| {
                if *hovered {
                    panel.select(row, false, cx);
                }
            }))
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.paste(row, cx)))
            .child(crate::hover::m3_leading(&s, 24., 12., leading))
            .child(
                div()
                    .max_w(px(150.))
                    .flex_none()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(snippet.stored.name.clone()),
            )
            .when(snippet.secret, |el| {
                el.child(svg().path(crate::icons::themed("icons/lock.svg")).size(px(11.)).flex_none().text_color(s.on_surface_variant))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(s.on_surface_variant)
                    .child(snippet.preview.clone()),
            )
            .when(snippet.has_vars, |el| {
                el.child(div().flex_none().text_size(px(11.)).text_color(s.tertiary).child("{ }"))
            })
            .children(aliases.map(|alias| {
                // El alias, como un chip chico en el contenedor terciario.
                div()
                    .flex_none()
                    .h(px(20.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(gpui_m3::corner::S)
                    .bg(s.tertiary_container)
                    .small_text(10.)
                    .text_color(s.on_tertiary_container)
                    .child(alias)
            }))
            .fx_cx(("snip-row-fx", row), move |el, h, window, cx| {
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
                    .child(
                        div()
                            .flex_none()
                            .opacity(h.over)
                            .when(h.over < 0.05, |el| el.invisible())
                            .child(remove),
                    )
            })
            .lit(selected);
        div()
            .w_full()
            .px(px(SIDE_PAD))
            .pb(px(2.))
            .child(row_el)
            .into_any_element()
    }

    fn empty_message(&self) -> &'static str {
        if self.tab == Tab::Tablero && self.all.is_empty() {
            crate::i18n::t("pill.snippets.boardEmpty")
        } else if self.all.is_empty() {
            crate::keymap::hint(crate::i18n::t("pill.snippets.emptyHint"))
        } else {
            crate::i18n::t("pill.snippets.noMatch")
        }
    }

    /// El pie cambia según lo elegido: si tiene variables, dice cuáles.
    fn footer_text(&self, cx: &App) -> String {
        if self.tab == Tab::Tareas {
            if let Some(notice) = &self.task_notice {
                return notice.clone();
            }
            return crate::i18n::tf("pill.tasks.footer", &[("n", &self.tasks.pending())]);
        }
        if self.tab == Tab::Bloc {
            let chars = self.area.read(cx).text().chars().count();
            let state = if self.pad_dirty {
                crate::i18n::t("pill.snippets.saving")
            } else if self.pad_saved {
                crate::i18n::t("pill.snippets.saved")
            } else {
                crate::i18n::t("pill.snippets.autosave")
            };
            return crate::i18n::tf("pill.snippets.chars", &[("state", &state), ("chars", &chars)]);
        }
        if self.tab == Tab::Tablero {
            return crate::i18n::t("pill.snippets.boardFooter").to_string();
        }
        let vars = self
            .shown
            .get(self.selected)
            .map(|&index| &self.all[index])
            .filter(|snippet| snippet.has_vars)
            .map(|snippet| {
                VARIABLES
                    .iter()
                    .filter(|(name, _)| snippet.stored.body.contains(name))
                    .map(|(name, what)| format!("{name} = {}", crate::i18n::t(*what)))
                    .collect::<Vec<_>>()
                    .join(" · ")
            });
        match vars {
            Some(vars) => vars,
            None => {
                let origin = if self.from_atic { "" } else { crate::i18n::t("pill.snippets.demoOrigin") };
                crate::keymap::hint_owned(crate::i18n::tf("pill.snippets.footerHint", &[("origin", &origin)]))
            }
        }
    }
}

impl Render for SnippetsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Las tareas pudieron cambiar fuera de este panel (una acción
        // `tasks.*`, un resumen recién hecho) mientras estaba abierto: se
        // releen en este dibujo. Sin esto el panel seguía mostrando su
        // copia; pisarla no podía, porque al guardar `Tasks` relee de
        // disco bajo su candado, pero ver lo nuevo al tiro sí hace falta.
        if self.tab == Tab::Tareas && self.tasks_version != crate::tasks::version() {
            self.tasks = crate::tasks::Tasks::load();
            self.tasks_version = crate::tasks::version();
        }
        // El bloc pudo cambiar fuera de este panel (una acción `notes.*`)
        // mientras estaba abierto: se relee en este dibujo, salvo que haya
        // algo escrito sin guardar, para no perder lo que se está tecleando.
        if self.tab == Tab::Bloc && !self.pad_dirty && self.pad_version != pad_version() {
            self.load_pad_into_area(cx);
        }
        // Llegaron textos de otro equipo con el panel a la vista.
        if self.texts_version != texts_version() {
            self.texts_version = texts_version();
            self.local = Local::load();
            self.reload(cx);
        }
        // El estilo de la pill puede cambiar con el panel ya creado.
        self.colors = Colors::current();
        let (text, faint, muted) = (self.colors.text, self.colors.faint, self.colors.muted);
        for input in [&self.search, &self.new_task] {
            input.update(cx, |input, cx| input.set_colors(text, muted, text, cx));
        }
        let m3 = self.colors.m3;

        let body = if self.tab == Tab::Tareas {
            self.render_tasks(cx)
        } else if self.tab == Tab::Bloc {
            div()
                .flex_1()
                .min_h_0()
                .px(px(SIDE_PAD + 8.))
                .py(px(4.))
                .text_size(px(12.))
                .line_height(px(18.))
                .child(self.area.clone())
                .into_any_element()
        } else if let (true, Some(s)) = (self.shown.is_empty(), m3) {
            // El estado vacío de M3: una forma grande; en el tablero, la de las notas.
            let (shape, icon) = if self.tab == Tab::Tablero {
                (ShapeName::Clover4, "icons/layers.svg")
            } else if self.all.is_empty() {
                (ShapeName::Cookie9, "icons/text-align-start.svg")
            } else {
                (ShapeName::Clover4, "icons/search.svg")
            };
            crate::hover::m3_empty_state(&s, shape, icon, self.empty_message())
                .h(px(crate::hover::M3_EMPTY_H))
                .flex_none()
                .into_any_element()
        } else if self.shown.is_empty() {
            div()
                .h(px(EMPTY_H))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .text_color(muted)
                .child(self.empty_message())
                .into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                // En M3 cada fila lleva su contenedor: no hace falta la píldora.
                .when(m3.is_none(), |el| {
                    el.child(crate::glide::indicator_marked(
                        crate::glide::named("snippet-rows"),
                        crate::glide::Look { fill: self.colors.text.opacity(0.08), radius: 10., edge: None },
                    ))
                })
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|panel, row: usize, _, cx| panel.render_row(row, cx)),
                    )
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
            .px(px(SIDE_PAD + 8.))
            .small_text(10.)
            .text_color(faint)
            .truncate()
            .child(self.footer_text(cx));

        div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::new_from_clipboard))
            .on_action(cx.listener(Self::remove_selected))
            .on_action(cx.listener(|panel, _: &Quick1, _, cx| panel.paste(0, cx)))
            .on_action(cx.listener(|panel, _: &Quick2, _, cx| panel.paste(1, cx)))
            .on_action(cx.listener(|panel, _: &Quick3, _, cx| panel.paste(2, cx)))
            .on_action(cx.listener(|panel, _: &Quick4, _, cx| panel.paste(3, cx)))
            .on_action(cx.listener(|panel, _: &Quick5, _, cx| panel.paste(4, cx)))
            .on_action(cx.listener(|panel, _: &Quick6, _, cx| panel.paste(5, cx)))
            .on_action(cx.listener(|panel, _: &Quick7, _, cx| panel.paste(6, cx)))
            .on_action(cx.listener(|panel, _: &Quick8, _, cx| panel.paste(7, cx)))
            .on_action(cx.listener(|panel, _: &Quick9, _, cx| panel.paste(8, cx)))
            .size_full()
            .flex()
            .flex_col()
            .pb(px(SIDE_PAD))
            .font_family(crate::fonts::UI)
            .text_color(text)
            .child(self.render_band(cx))
            .map(|el| match m3 {
                // En M3, el cuerpo y el pie entran escalonados y cortos (EFFECTS).
                Some(_) => {
                    let list = crate::hover::m3_enter("snip-enter-body", 0, window, cx);
                    let foot = crate::hover::m3_enter("snip-enter-foot", 1, window, cx);
                    el.child(div().flex_1().min_h_0().flex().flex_col().opacity(list).child(body))
                        .child(footer.opacity(foot))
                }
                None => el.child(body).child(footer),
            })
    }
}

/// Fragmentos de prueba para cuando Atic no tiene `snippets.json`.
fn mock_snippets() -> Vec<Stored> {
    let items: [(&str, &str, &[&str]); 9] = [
        (
            "Saludo formal",
            "Estimado equipo:\n\nJunto con saludar, les escribo para...\n\nSaludos cordiales,\nCarlos",
            &["hola"],
        ),
        (
            "Confirmar reunión",
            "Confirmo nuestra reunión del {fecha} a las {hora}. Quedo atento a cualquier cambio.",
            &["conf"],
        ),
        (
            "Seguimiento",
            "Hola, te escribo para saber si pudiste revisar lo que te envié. Cualquier duda me avisas.",
            &["seg"],
        ),
        (
            "Respuesta con cita",
            "Sobre lo que comentas:\n> {portapapeles}\n\nLo reviso y te respondo hoy.",
            &["cita"],
        ),
        ("Firma", "Carlos Alcántara\nTSG Enviro · Santiago de Chile", &["firma"]),
        (
            "Consulta de clientes",
            "SELECT id, nombre, db_name FROM mantenedor.cliente WHERE activo = 1;",
            &["sql"],
        ),
        (
            "Registro del día",
            "## {fecha_hora}\n- Hecho:\n- Pendiente:\n- Bloqueos:",
            &["log"],
        ),
        (
            "Correo de la oficina",
            "contacto@example.com",
            &["mail"],
        ),
        (
            "Token de prueba",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            &[],
        ),
    ];
    let now = now_ms();
    items
        .iter()
        .enumerate()
        .map(|(i, (name, body, aliases))| Stored {
            id: format!("mock-{i}"),
            name: (*name).into(),
            body: (*body).into(),
            aliases: aliases.iter().map(|a| (*a).into()).collect(),
            updated_at_ms: now - i as u64 * 3_600_000,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(name: &str, body: &str, aliases: &[&str]) -> Snippet {
        Snippet::new(Stored {
            id: name.into(),
            name: name.into(),
            body: body.into(),
            aliases: aliases.iter().map(|a| (*a).into()).collect(),
            updated_at_ms: 0,
        })
    }

    #[test]
    fn alias_beats_name_beats_body() {
        let s = snippet("Confirmar reunión", "nos vemos mañana", &["conf"]);
        let alias = s.score("conf").unwrap();
        let name = s.score("reunion").unwrap();
        let body = s.score("manana").unwrap();
        assert!(alias > name && name > body);
    }

    #[test]
    fn letters_skipped_only_match_the_name() {
        let s = snippet("Reunión de revisión", "texto", &[]);
        assert!(s.score("rvs").is_some());
        assert!(snippet("Firma", "rvs", &[]).score("rvs").is_some()); // por el cuerpo
        assert!(snippet("Firma", "otra cosa", &[]).score("rvs").is_none());
    }

    #[test]
    fn every_token_must_match() {
        let s = snippet("Saludo formal", "estimado equipo", &[]);
        assert!(s.score("saludo equipo").is_some());
        assert!(s.score("saludo zzz").is_none());
    }

    #[test]
    fn variables_expand_and_unknown_stay() {
        let out = expand("{portapapeles} {nada} {fecha}", "hola");
        assert!(out.starts_with("hola {nada} "));
        assert!(!out.contains("{fecha}"));
    }
}
