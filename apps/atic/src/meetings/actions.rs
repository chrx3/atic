//! Lo que se hace con una reunión desde su cabecera y su resumen: transcribir,
//! resumir (con el texto dibujándose mientras llega), editar el resumen,
//! copiarlo, mandarlo por correo, exportar, renombrar y eliminar.
//!
//! El trabajo pesado está en `pipeline` y `export`, siempre en hilos; aquí
//! solo el estado de la ventana y los elementos. Cada trabajo se guarda por
//! id de reunión: si se cambia de reunión a medio camino, el resultado igual
//! cae en la suya.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atic_core::{Recording, Summary, Transcript};
use atic_mailer::OutgoingMail;
use atic_summarize::SummaryTemplate;
use futures::channel::mpsc::UnboundedReceiver;
use futures::StreamExt;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use gpui::{
    actions, div, prelude::*, px, svg, Animation, AnimationExt, AnyElement, App,
    ClickEvent, ClipboardItem, Context, Entity, Focusable, FontWeight, KeyBinding, SharedString,
    Window,
};

use super::data::Paths;
use super::export::{self, Format};
use super::picks::{self, Bin};
use super::pipeline::{self, Failure, Job, MailOutcome, Stage, Update};
use super::summary::{self, Kind, Section};
use super::{
    hsla, section_card, Detail, MeetingsView, FAINT, INK, ITEM, MUTED, RED,
    SURFACE_ON, TEXT,
};
use crate::hover::{self, HoverExt};
use crate::i18n::{t, tf};
use crate::text_area::TextArea;
use crate::text_input::TextInput;

actions!(meetings_ops, [FieldConfirm, FieldCancel, Swallow, EditorSave, EditorCancel, DeleteSelected, UndoDelete]);
// Los atajos de la reunión elegida y el recorrido de los menús con teclado.
actions!(meetings_keys, [
    RenameMeeting, OpenExport, CopySummary, OpenMore, ToggleSettings, GenerateSummary,
    MenuPrev, MenuNext, MenuFirst, MenuLast, MenuPick, MenuClose,
]);

/// Un campo de una línea (renombrar, destinatarios): Enter confirma, Esc
/// cancela, y ↑/↓/Tab no cambian de reunión ni de pestaña mientras se escribe.
const FIELD_CONTEXT: &str = "MeetingsField";
/// El editor del resumen: Ctrl+Enter guarda, Esc cancela.
const EDITOR_CONTEXT: &str = "MeetingsEditor";
/// Un menú abierto: tiene el foco mientras está, así ↑/↓ lo recorren en
/// vez de cambiar de reunión.
const MENU_CONTEXT: &str = "MeetingsMenu";

pub fn bind_keys(cx: &mut App) {
    let field = Some(FIELD_CONTEXT);
    let editor = Some(EDITOR_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("enter", FieldConfirm, field),
        KeyBinding::new("escape", FieldCancel, field),
        KeyBinding::new("up", Swallow, field),
        KeyBinding::new("down", Swallow, field),
        KeyBinding::new("tab", Swallow, field),
        KeyBinding::new(&crate::keymap::primary("ctrl-enter"), EditorSave, editor),
        KeyBinding::new(&crate::keymap::primary("ctrl-s"), EditorSave, editor),
        KeyBinding::new("escape", EditorCancel, editor),
        KeyBinding::new("tab", Swallow, editor),
        // Espacio es reproducir en Meetings: en un campo tiene que escribir.
        KeyBinding::new("space", gpui::NoAction, field),
        KeyBinding::new("space", gpui::NoAction, editor),
        // Ctrl+Z dentro de un campo no resucita una reunión borrada.
        KeyBinding::new(&crate::keymap::primary("ctrl-z"), Swallow, field),
        KeyBinding::new(&crate::keymap::primary("ctrl-z"), Swallow, editor),
        // Supr en un campo borra texto (lo toma `TextInput`, más adentro).
        KeyBinding::new("delete", DeleteSelected, Some(super::KEY_CONTEXT)),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-backspace" } else { "delete" }, DeleteSelected, Some(super::KEY_CONTEXT)),
        KeyBinding::new(&crate::keymap::primary("ctrl-z"), UndoDelete, Some(super::KEY_CONTEXT)),
    ]);
    // Fuera de los campos de texto (ver `keys_free`): ahí F2 o Ctrl+E no
    // deben sacar a nadie de lo que escribe.
    let meetings = Some(super::KEY_CONTEXT);
    let menu = Some(MENU_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("f2", RenameMeeting, meetings),
        KeyBinding::new(&crate::keymap::primary("ctrl-e"), OpenExport, meetings),
        KeyBinding::new(&crate::keymap::primary("ctrl-shift-c"), CopySummary, meetings),
        KeyBinding::new(&crate::keymap::primary("ctrl-."), OpenMore, meetings),
        KeyBinding::new("shift-f10", OpenMore, meetings),
        KeyBinding::new(&crate::keymap::primary("ctrl-,"), ToggleSettings, meetings),
        KeyBinding::new(&crate::keymap::primary("ctrl-enter"), GenerateSummary, meetings),
        KeyBinding::new("up", MenuPrev, menu),
        KeyBinding::new("down", MenuNext, menu),
        KeyBinding::new("shift-tab", MenuPrev, menu),
        KeyBinding::new("tab", MenuNext, menu),
        KeyBinding::new("home", MenuFirst, menu),
        KeyBinding::new("end", MenuLast, menu),
        KeyBinding::new("enter", MenuPick, menu),
        KeyBinding::new("space", MenuPick, menu),
        KeyBinding::new("escape", MenuClose, menu),
        // Un Enter de más en un campo no genera un resumen.
        KeyBinding::new(&crate::keymap::primary("ctrl-enter"), Swallow, Some(FIELD_CONTEXT)),
    ]);
}

/// Lo que se ve de los atajos, en menús y globitos.
const KEY_RENAME: &str = "F2";
fn key_copy() -> &'static str {
    if cfg!(target_os = "macos") { "⇧⌘C" } else { t("pill.meetings.actions.keyCopy") }
}
fn key_delete() -> &'static str {
    if cfg!(target_os = "macos") { "⌘⌫" } else { t("pill.meetings.actions.keyDelete") }
}

const PRIMARY: u32 = 0xe9e9e2;
const PRIMARY_HOVER: u32 = 0xffffff;
const MENU: u32 = 0x2d2d2a;
const MENU_HOVER: u32 = 0x3a3a37;
const FIELD: u32 = 0x31312e;
/// El aviso de deshacer: la capa más clara, encima de la lista.
const TOAST: u32 = 0x363633;
/// Los avisos ok se van solos; los errores se quedan hasta que se actúa.
const NOTICE_TTL: Duration = Duration::from_secs(7);
const GROQ_KEYS_URL: &str = "https://console.groq.com/keys";
/// Lo que dura «Deshacer» tras eliminar; recién después se borra de verdad.
const UNDO_TTL: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Menu {
    Export,
    More,
    Template,
    Regenerate,
}

/// Lo que hace un ítem de menú: el mismo camino para el clic y el Enter.
#[derive(Clone)]
enum Cmd {
    Export(Format),
    Rename,
    Retranscribe(String),
    Copy,
    /// El resumen al portapapeles del celular (o como archivo si es muy largo).
    SendToPhone,
    Folder,
    Delete(String),
    /// Empezar a elegir varias, partiendo por esta.
    PickMany(String),
    Template(SummaryTemplate),
    /// Un prompt propio de resumen (`prompts.rs`), por su id.
    Prompt(String),
    /// Otro modelo para el resumen (queda en Ajustes); el menú sigue abierto.
    Model(String),
    /// Ver y editar el prompt elegido, en la pestaña del resumen.
    EditPrompt,
}

struct Entry {
    id: SharedString,
    icon: Option<&'static str>,
    label: SharedString,
    /// A la derecha, tenue: la extensión, el atajo o qué tal es un modelo.
    detail: Option<SharedString>,
    cmd: Cmd,
}

struct Running {
    job: Job,
    progress: f32,
    stage: Option<Stage>,
    draft: String,
    sections: Vec<Section>,
    /// Lo que llegó del resumen y cuándo, sobre su largo dibujado (ver `fade`).
    arrivals: super::fade::Arrivals,
}

struct Failed {
    job: Job,
    failure: Failure,
}

struct Notice {
    id: String,
    text: String,
    /// «Mostrar»: el archivo exportado en el Explorador.
    reveal: Option<PathBuf>,
    seq: u64,
}

struct Edit {
    id: String,
    area: Entity<TextArea>,
    previous: Option<Summary>,
}

struct Mail {
    id: String,
    input: Entity<TextInput>,
    error: Option<String>,
    sending: bool,
}

/// Una reunión eliminada que todavía se puede deshacer: solo se esconde de
/// la lista. El borrado real (fila y carpeta) llega al vencer el plazo o al
/// soltarse esto (ventana o app cerrada): nunca queda escondida sin borrar ni
/// se pierde el borrado.
struct PendingDelete {
    id: String,
    /// `None` una vez deshecho o ya borrado.
    paths: Option<Paths>,
}

/// El aviso sobre la lista: lo exportado, o lo que no se pudo eliminar.
struct Toast {
    text: SharedString,
    reveal: Option<PathBuf>,
    seq: u64,
}

impl PendingDelete {
    /// Borra de verdad (en un hilo); después ya no borra al soltarse.
    fn run(mut self) -> (String, Result<(), String>) {
        let result = match self.paths.take() {
            Some(paths) => pipeline::delete(&paths, &self.id),
            None => Ok(()),
        };
        (std::mem::take(&mut self.id), result)
    }

    fn cancel(mut self) -> String {
        self.paths = None;
        std::mem::take(&mut self.id)
    }
}

impl Drop for PendingDelete {
    fn drop(&mut self) {
        if let Some(paths) = self.paths.take() {
            if let Err(error) = pipeline::delete(&paths, &self.id) {
                pipeline::shelve(&self.id, false);
                eprintln!("reuniones: no se pudo eliminar {} al cerrar: {error}", self.id);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Ops {
    jobs: HashMap<String, Running>,
    failures: HashMap<String, Failed>,
    template: Option<SummaryTemplate>,
    /// Un prompt propio elegido en vez de la plantilla (su id).
    prompt: Option<String>,
    /// Otro modelo que el de Ajustes para el próximo resumen.
    model: Option<String>,
    /// Un prompt editado en Reuniones sin guardarlo: (nombre, texto).
    adhoc: Option<(String, String)>,
    /// El editor de prompts abierto en la pestaña del resumen.
    prompt_editor: Option<(Entity<crate::prompt_editor::PromptEditor>, gpui::Subscription)>,
    /// Los modelos del proveedor del resumen y el de Ajustes, para el menú.
    models: (Vec<String>, String, String),
    menu: Option<Menu>,
    /// El ítem elegido con el teclado (o el último bajo el cursor).
    menu_cursor: Option<usize>,
    /// El foco de los menús abiertos (se crea al primer dibujo).
    menu_focus: Option<gpui::FocusHandle>,
    /// Hacia dónde entra el cuerpo al cambiar de pestaña (ver `motion`).
    pub(super) slide: super::motion::BodySlide,
    /// El menú que se cerró al apretar fuera: si ese apretón fue sobre su
    /// propio botón, el clic no lo vuelve a abrir.
    menu_closed: Option<(Menu, Instant)>,
    rename: Option<(String, Entity<TextInput>)>,
    edit: Option<Edit>,
    mail: Option<Mail>,
    /// Lo eliminado que todavía se puede devolver, con un solo plazo.
    bin: Bin<PendingDelete>,
    /// Las que se están borrando: siguen escondidas hasta que termine.
    deleting: HashSet<String>,
    /// La abierta que se eliminó: «Deshacer» la vuelve a abrir.
    undo_open: Option<String>,
    toast: Option<Toast>,
    toast_seq: u64,
    /// Si la app se cierra con un borrado pendiente, se completa antes.
    _quit: Option<gpui::Subscription>,
    /// Las reuniones transcritas sin nadie hablando («Sin voz»). Se calcula
    /// al releer la lista, no al dibujar.
    silent: std::collections::HashSet<String>,
    /// Lo ya leído para «Sin voz», por fecha del archivo: al volver a la
    /// ventana solo se lee lo que cambió. Se comparte con el hilo que lee.
    silent_seen: std::sync::Arc<std::sync::Mutex<HashMap<String, (std::time::SystemTime, bool)>>>,
    silent_epoch: u64,
    notice: Option<Notice>,
    notice_seq: u64,
    /// El proveedor del resumen tiene su llave (ver `pipeline::summary_ready`).
    /// Se lee al releer la lista, no al dibujar: es el llavero.
    summary_ready: bool,
    /// El paso de la guía para sacar la llave de Groq, abierta bajo el aviso.
    groq_guide: Option<usize>,
}

impl Ops {
    fn template(&self) -> SummaryTemplate {
        self.template.unwrap_or(SummaryTemplate::SummaryKeyPoints)
    }

    /// El prompt propio elegido, si sigue existiendo: (nombre, texto).
    fn custom(&self) -> Option<(String, String)> {
        if let Some(adhoc) = &self.adhoc {
            return Some(adhoc.clone());
        }
        let id = self.prompt.as_ref()?;
        crate::prompts::get(id).map(|p| (p.name, p.text))
    }

    /// Lo que dice el selector: el prompt propio o la plantilla.
    fn choice_label(&self) -> SharedString {
        match self.custom() {
            Some((name, _)) => name.into(),
            None => pipeline::template_label(self.template()).into(),
        }
    }

    fn request(&self) -> pipeline::SummaryRequest {
        pipeline::SummaryRequest { template: Some(self.template()), custom: self.custom(), model: self.model.clone() }
    }

    fn running(&self, id: &str, job: Job) -> Option<&Running> {
        self.jobs.get(id).filter(|r| r.job == job)
    }

    /// Algún resumen que se escribe todavía funde lo último que llegó.
    pub(super) fn summary_fading(&self) -> bool {
        let now = Instant::now();
        self.jobs.values().any(|run| run.arrivals.fading(now))
    }

    /// ¿Se esconde de la lista? (eliminada, a la espera de «Deshacer»).
    pub(super) fn hides(&self, id: &str) -> bool {
        self.deleting.contains(id) || self.bin.items().iter().any(|p| p.id == id)
    }

    pub(super) fn is_silent(&self, id: &str) -> bool {
        self.silent.contains(id)
    }

    /// Hay un nombre a medio escribir: nada cambia la reunión elegida.
    pub(super) fn editing_title(&self) -> bool {
        self.rename.is_some()
    }
}

/// Lo que hace falta para exportar: las rutas (se lee en el hilo) o, con los
/// datos de prueba, lo ya leído en memoria.
enum ExportInput {
    Disk(Paths),
    Loaded(Option<Transcript>, Option<Summary>),
}

pub(super) fn downloads_dir() -> PathBuf {
    crate::paths::home().map(std::ffi::OsString::from)
        .map(|home| PathBuf::from(home).join("Downloads"))
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// `acta.pdf` → `acta (2).pdf` si ya existe: el respaldo en Descargas no
/// pisa nada.
fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(t("pill.meetings.notch.untitled"));
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let parent = path.parent().unwrap_or(Path::new("."));
    (2..1000)
        .map(|n| parent.join(format!("{stem} ({n}).{ext}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.to_path_buf())
}

// --- Estado y trabajos ------------------------------------------------------------

impl MeetingsView {
    /// Hay un trabajo de esta ventana con esa reunión.
    pub(super) fn has_job(&self, id: &str) -> bool {
        self.ops.jobs.contains_key(id)
    }

    fn paths(&self) -> Option<Paths> {
        self.source.as_ref().and_then(|s| s.paths()).cloned()
    }

    fn selected_rec(&self) -> Option<&Recording> {
        self.selected.and_then(|ix| self.items.get(ix))
    }

    /// Transcribe una reunión porque el usuario lo pide: si esperaba su turno,
    /// pasa adelante.
    pub fn start_transcribe(&mut self, id: String, cx: &mut Context<Self>) {
        if self.ops.jobs.contains_key(&id) {
            pipeline::hurry(&id);
            cx.notify();
            return;
        }
        self.transcribe_with(id, pipeline::transcribe, cx);
    }

    /// La que parte sola al terminar de grabar o importar: espera su turno.
    pub(super) fn start_transcribe_auto(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.ops.jobs.contains_key(&id) {
            self.transcribe_with(id, pipeline::transcribe_auto, cx);
        }
    }

    fn transcribe_with(&mut self, id: String, start: fn(Paths, String) -> UnboundedReceiver<Update>, cx: &mut Context<Self>) {
        let Some(paths) = self.paths() else {
            return;
        };
        self.ops.failures.remove(&id);
        self.ops.groq_guide = None;
        self.ops.jobs.insert(id.clone(), Running::new(Job::Transcribe));
        let rx = start(paths, id.clone());
        self.drive(id, rx, cx);
        cx.notify();
    }

    /// Al abrir la ventana: las transcripciones que ya corren o esperan se
    /// siguen aquí, con su avance.
    pub(super) fn follow_transcriptions(&mut self, cx: &mut Context<Self>) {
        for id in pipeline::transcriptions() {
            if self.ops.jobs.contains_key(&id) {
                continue;
            }
            if let Some(rx) = pipeline::follow(&id) {
                self.ops.jobs.insert(id.clone(), Running::new(Job::Transcribe));
                self.drive(id, rx, cx);
            }
        }
    }

    /// Abre el editor del prompt en la pestaña del resumen, en el que está
    /// elegido. «Resumir con este» resume la reunión con lo que se ve.
    fn open_prompt_editor(&mut self, cx: &mut Context<Self>) {
        let english = crate::i18n::english();
        let (template, saved) = (self.ops.template(), self.ops.prompt.clone());
        let editor = cx.new(|cx| crate::prompt_editor::PromptEditor::for_meetings(english, template, saved, cx));
        let subscription = cx.subscribe(&editor, |view, _, event: &crate::prompt_editor::PromptEvent, cx| {
            use crate::prompt_editor::PromptEvent;
            if let PromptEvent::Use { template, saved, edited } = event {
                if let Some(template) = template {
                    view.ops.template = Some(*template);
                }
                view.ops.prompt = saved.clone();
                view.ops.adhoc = edited.clone();
                if let Some(id) = view.selected_rec().map(|r| r.id.clone()) {
                    view.ops.prompt_editor = None;
                    view.start_summarize(id, cx);
                }
            }
            view.ops.prompt_editor = None;
            cx.notify();
        });
        self.tab = super::Tab::Summary;
        self.ops.prompt_editor = Some((editor, subscription));
        cx.notify();
    }

    fn start_summarize(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(paths) = self.paths() else {
            return;
        };
        if self.ops.jobs.contains_key(&id) {
            return;
        }
        self.ops.failures.remove(&id);
        self.ops.menu = None;
        if self.ops.edit.as_ref().is_some_and(|e| e.id == id) {
            self.ops.edit = None;
        }
        self.ops.jobs.insert(id.clone(), Running::new(Job::Summarize));
        self.tab = super::Tab::Summary;
        let rx = pipeline::summarize(paths, id.clone(), self.ops.request());
        self.drive(id, rx, cx);
        cx.notify();
    }

    fn drive(&mut self, id: String, mut rx: UnboundedReceiver<Update>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(update) = rx.next().await {
                let done = matches!(update, Update::Done(_) | Update::Dropped);
                if this.update(cx, |view, cx| view.apply(&id, update, cx)).is_err() || done {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply(&mut self, id: &str, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Started => self.reload_in_place(cx),
            Update::Dropped => {
                self.ops.jobs.remove(id);
            }
            Update::Progress(p) => {
                if let Some(run) = self.ops.jobs.get_mut(id) {
                    run.progress = p;
                }
            }
            Update::Stage(stage) => {
                if let Some(run) = self.ops.jobs.get_mut(id) {
                    run.stage = Some(stage);
                }
            }
            Update::Delta(delta) => {
                if let Some(run) = self.ops.jobs.get_mut(id) {
                    run.draft.push_str(&delta);
                    run.sections = summary::parse(&run.draft, t("page.summary.title"));
                    run.arrivals.grow(super::fade::summary_len(&run.sections), Instant::now());
                }
                // Lo último que llegó termina de entrar aunque no llegue nada más.
                self.fade_tick(cx);
            }
            Update::Done(result) => {
                let job = self.ops.jobs.remove(id).map(|r| r.job);
                if let (Err(failure), Some(job)) = (result, job) {
                    self.ops.failures.insert(id.to_string(), Failed { job, failure });
                }
                self.reload_in_place(cx);
            }
        }
        cx.notify();
    }

    fn notice(&mut self, id: &str, text: impl Into<String>, reveal: Option<PathBuf>, cx: &mut Context<Self>) {
        self.ops.notice_seq += 1;
        let seq = self.ops.notice_seq;
        self.ops.notice = Some(Notice { id: id.to_string(), text: text.into(), reveal, seq });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TTL).await;
            let _ = this.update(cx, |view, cx| {
                if view.ops.notice.as_ref().is_some_and(|n| n.seq == seq) {
                    view.ops.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn fail_notice(&mut self, id: &str, text: String, cx: &mut Context<Self>) {
        self.ops.failures.insert(id.to_string(), Failed { job: Job::Summarize, failure: Failure::Message(text) });
        cx.notify();
    }

    // --- Menús ---

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        let just_closed = self
            .ops
            .menu_closed
            .is_some_and(|(m, at)| m == menu && at.elapsed() < Duration::from_millis(250));
        self.ops.menu_closed = None;
        self.ops.menu = if self.ops.menu == Some(menu) || just_closed { None } else { Some(menu) };
        self.ops.menu_cursor = None;
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.ops.menu.take() {
            self.ops.menu_closed = Some((menu, Instant::now()));
            cx.notify();
        }
    }

    /// Abre (o cierra, si ya está) un menú desde el teclado: con el primer
    /// ítem marcado, para seguir con ↑/↓ y Enter.
    fn toggle_menu_keys(&mut self, menu: Menu, cx: &mut Context<Self>) {
        if self.ops.menu == Some(menu) {
            self.ops.menu = None;
        } else if !self.entries(menu).is_empty() {
            self.ops.menu = Some(menu);
            self.ops.menu_cursor = Some(0);
            self.ops.menu_closed = None;
        }
        cx.notify();
    }

    /// «Más» de una reunión desde otro lado (la fila de la lista): la elige
    /// y abre el menú ⋯ de su cabecera. `keyboard`: con el primer ítem
    /// marcado.
    pub(super) fn open_more_menu(&mut self, index: Option<usize>, keyboard: bool, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        if let Some(ix) = index {
            self.select(ix, cx);
        }
        if self.entries(Menu::More).is_empty() {
            return;
        }
        self.ops.menu = Some(Menu::More);
        self.ops.menu_cursor = keyboard.then_some(0);
        self.ops.menu_closed = None;
        cx.notify();
    }

    /// El foco sigue al menú: lo toma al abrirse (así ↑/↓ y Esc son suyos)
    /// y lo devuelve a la ventana al cerrarse, también cuando se cerró por
    /// un clic o porque lo que mostraba ya no está. Se llama al dibujar.
    pub(super) fn sync_menu_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // La selección también se pone al día antes de dibujar (ver `multi`).
        self.sync_multi(cx);
        let handle = self.ops.menu_focus.get_or_insert_with(|| cx.focus_handle()).clone();
        if let Some(menu) = self.ops.menu {
            if self.settings.is_some() || self.entries(menu).is_empty() {
                self.ops.menu = None;
            }
        }
        if self.ops.menu.is_some() {
            if !handle.is_focused(window) {
                window.focus(&handle, cx);
            }
        } else if handle.is_focused(window) {
            window.focus(&self.focus, cx);
        }
    }

    /// Los ítems de cada menú según la reunión elegida: lo que se dibuja y
    /// lo que recorre el teclado salen de aquí.
    fn entries(&self, menu: Menu) -> Vec<Entry> {
        let Some(rec) = self.selected_rec() else {
            return Vec::new();
        };
        let detail = self.detail.as_ref().filter(|d| d.id == rec.id);
        let has_transcript = detail.is_some_and(|d| d.has_transcript);
        let has_summary = detail.is_some_and(|d| !d.sections.is_empty());
        let has_audio = rec.mic_path.is_some() || rec.system_path.is_some();
        let writable = self.paths().is_some();
        let running = self.ops.jobs.contains_key(&rec.id);
        let outside_busy = !running && pipeline::busy(rec.status);
        let entry = |id: &'static str, icon: Option<&'static str>, label: &'static str, detail: Option<&'static str>, cmd: Cmd| Entry {
            id: id.into(),
            icon,
            label: label.into(),
            detail: detail.map(Into::into),
            cmd,
        };
        match menu {
            Menu::Export => {
                if !has_transcript && !has_summary {
                    return Vec::new();
                }
                Format::ALL
                    .into_iter()
                    .map(|format| {
                        let (id, ext) = match format {
                            Format::Markdown => ("export-md", ".md"),
                            Format::Word => ("export-docx", ".docx"),
                            Format::Pdf => ("export-pdf", ".pdf"),
                        };
                        entry(id, None, format.label(), Some(ext), Cmd::Export(format))
                    })
                    .collect()
            }
            Menu::More => {
                let mut items = Vec::new();
                if writable {
                    items.push(entry("more-rename", Some("icons/pencil.svg"), t("page.common.rename"), Some(KEY_RENAME), Cmd::Rename));
                    if has_audio && !running && (has_transcript || outside_busy) {
                        items.push(entry(
                            "more-retranscribe",
                            Some("icons/rotate-ccw.svg"),
                            t("pill.meetings.actions.retranscribe"),
                            None,
                            Cmd::Retranscribe(rec.id.clone()),
                        ));
                    }
                }
                // Si la búsqueda la dejó fuera, no hay fila que marcar.
                if self.selected.is_some_and(|ix| self.visible_rows().contains(&ix)) {
                    items.push(entry("more-pick", Some("icons/circle-check.svg"), t("pill.meetings.pick.menu"), None, Cmd::PickMany(rec.id.clone())));
                }
                if has_summary {
                    items.push(entry("more-copy", Some("icons/copy.svg"), t("pill.meetings.actions.copySummary"), Some(key_copy()), Cmd::Copy));
                    if crate::phone::can_send_files() {
                        items.push(entry("more-phone", Some("icons/smartphone.svg"), t("pill.phoneShare.summary"), None, Cmd::SendToPhone));
                    }
                }
                if writable {
                    items.push(entry("more-folder", Some("icons/folder.svg"), t("page.meetings.openFolder"), None, Cmd::Folder));
                    // Una que solo espera su turno se puede eliminar: sale de la cola.
                    if (!running || pipeline::queued(&rec.id)) && !outside_busy {
                        items.push(entry("more-delete", Some("icons/trash.svg"), t("pill.meetings.actions.delete"), Some(key_delete()), Cmd::Delete(rec.id.clone())));
                    }
                }
                items
            }
            Menu::Template | Menu::Regenerate => {
                let current = self.ops.template();
                let custom = self.ops.custom().is_some();
                let run = menu == Menu::Regenerate;
                let check = |on: bool| Some(if on { "icons/check.svg" } else { "" });
                // Las plantillas de Atic, los prompts propios y, al final, con
                // qué modelo (elegir uno deja el menú abierto).
                let prefix = if run { "regen" } else { "pick" };
                let mut items = vec![Entry {
                    id: format!("{prefix}-edit-prompt").into(),
                    icon: Some("icons/scan-text.svg"),
                    label: t("pill.prompts.seePrompt").into(),
                    detail: None,
                    cmd: Cmd::EditPrompt,
                }];
                items.extend(SummaryTemplate::all()
                    .iter()
                    .map(|&template| {
                        entry(template_item_id(template, run), check(!custom && template == current), pipeline::template_label(template), None, Cmd::Template(template))
                    }));
                for prompt in crate::prompts::saved(crate::prompts::Kind::Summary) {
                    items.push(Entry {
                        id: format!("{prefix}-prompt-{}", prompt.id).into(),
                        icon: check(self.ops.prompt.as_deref() == Some(prompt.id.as_str())),
                        label: prompt.name.into(),
                        detail: Some(t("pill.prompts.yours").into()),
                        cmd: Cmd::Prompt(prompt.id),
                    });
                }
                let (models, configured, backend) = &self.ops.models;
                let chosen = self.ops.model.clone().unwrap_or_else(|| configured.clone());
                for (ix, model) in models.iter().enumerate() {
                    items.push(Entry {
                        id: format!("{prefix}-model-{ix}").into(),
                        icon: check(*model == chosen),
                        // Sin el proveedor delante (`openai/…`): no cabía en una línea.
                        label: tf("pill.prompts.modelItem", &[("model", &model.rsplit('/').next().unwrap_or(model))]).into(),
                        detail: model_trait(backend, model).map(|k| t(k).into()),
                        cmd: Cmd::Model(model.clone()),
                    });
                }
                items
            }
        }
    }

    fn run_cmd(&mut self, menu: Menu, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            Cmd::Export(format) => self.export(format, cx),
            Cmd::Rename => self.begin_rename(window, cx),
            Cmd::Retranscribe(id) => {
                self.ops.menu = None;
                self.start_transcribe(id, cx);
            }
            Cmd::Copy => self.copy_summary(window, cx),
            Cmd::SendToPhone => self.send_summary_to_phone(window, cx),
            Cmd::Folder => {
                self.ops.menu = None;
                self.open_folder();
            }
            Cmd::Delete(id) => self.delete(id, cx),
            Cmd::PickMany(id) => {
                self.ops.menu = None;
                self.pick_from_menu(&id, window, cx);
            }
            Cmd::Model(model) => {
                // Queda en Ajustes: el próximo resumen, aquí o en la pill, lo usa.
                if let Some(paths) = self.paths() {
                    crate::meetings::settings::save_config(&paths.config_path(), |cfg| cfg.summary_model = model.clone());
                    self.ops.models = pipeline::summary_models(&paths);
                }
                self.ops.model = None;
            }
            Cmd::EditPrompt => {
                self.ops.menu = None;
                self.open_prompt_editor(cx);
            }
            Cmd::Prompt(id) => {
                self.ops.prompt = Some(id);
                self.ops.adhoc = None;
                self.ops.menu = None;
                if menu == Menu::Regenerate {
                    if let Some(id) = self.selected_rec().map(|r| r.id.clone()) {
                        self.start_summarize(id, cx);
                    }
                }
            }
            Cmd::Template(template) => {
                self.ops.template = Some(template);
                self.ops.prompt = None;
                self.ops.adhoc = None;
                self.ops.menu = None;
                if menu == Menu::Regenerate {
                    if let Some(id) = self.selected_rec().map(|r| r.id.clone()) {
                        self.start_summarize(id, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn menu_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(menu) = self.ops.menu else {
            return;
        };
        let len = self.entries(menu).len();
        self.ops.menu_cursor = super::motion::step_cursor(self.ops.menu_cursor, len, delta);
        cx.notify();
    }

    /// Inicio/Fin: el primero o el último.
    fn menu_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.ops.menu else {
            return;
        };
        let len = self.entries(menu).len();
        self.ops.menu_cursor = (len > 0).then(|| if last { len - 1 } else { 0 });
        cx.notify();
    }

    fn menu_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.ops.menu else {
            return;
        };
        let entries = self.entries(menu);
        if let Some(entry) = self.ops.menu_cursor.and_then(|ix| entries.into_iter().nth(ix)) {
            self.run_cmd(menu, entry.cmd, window, cx);
        }
    }

    // --- Atajos ---

    /// Los atajos de la reunión solo valen con el foco en la ventana (o en
    /// un menú abierto): en un campo de texto, F2 o Ctrl+Enter son de él.
    pub(super) fn keys_free(&self, window: &Window) -> bool {
        self.settings.is_none()
            && (self.focus.is_focused(window)
                || self.ops.menu_focus.as_ref().is_some_and(|f| f.is_focused(window)))
    }

    /// Se puede generar el resumen de la elegida (lo mismo que muestra el
    /// botón «Generar resumen»).
    fn can_generate(&self) -> bool {
        let Some(rec) = self.selected_rec() else {
            return false;
        };
        let Some(detail) = self.detail.as_ref().filter(|d| d.id == rec.id) else {
            return false;
        };
        let busy = self.ops.jobs.contains_key(&rec.id) || pipeline::busy(rec.status);
        let silent = detail.has_transcript && detail.blocks.is_empty();
        let editing = self.ops.edit.as_ref().is_some_and(|e| e.id == rec.id);
        self.paths().is_some() && detail.has_transcript && detail.sections.is_empty() && !busy && !silent && !editing
    }

    /// Los atajos y el teclado de los menús, en la raíz de la ventana.
    pub(super) fn shortcut_actions(el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        el.on_action(cx.listener(|v, _: &RenameMeeting, window, cx| {
            if v.keys_free(window) && v.paths().is_some() {
                v.ops.menu = None;
                v.begin_rename(window, cx);
            }
        }))
        .on_action(cx.listener(|v, _: &OpenExport, window, cx| {
            if v.keys_free(window) {
                // Eligiendo varias, es el de la barra.
                if v.picking() {
                    v.toggle_pick_export(cx);
                } else {
                    v.toggle_menu_keys(Menu::Export, cx);
                }
            }
        }))
        .on_action(cx.listener(|v, _: &CopySummary, window, cx| {
            if v.keys_free(window) && v.selected_rec().is_some() {
                v.copy_summary(window, cx);
            }
        }))
        .on_action(cx.listener(|v, _: &OpenMore, window, cx| {
            if v.keys_free(window) {
                v.toggle_menu_keys(Menu::More, cx);
            }
        }))
        .on_action(cx.listener(|v, _: &ToggleSettings, window, cx| {
            // Con los ajustes abiertos el foco está en ellos: se cierran igual.
            if v.settings.is_some() || v.keys_free(window) {
                v.ops.menu = None;
                v.toggle_settings(window, cx);
            }
        }))
        .on_action(cx.listener(|v, _: &GenerateSummary, window, cx| {
            if v.keys_free(window) && v.can_generate() {
                if let Some(id) = v.selected_rec().map(|r| r.id.clone()) {
                    v.start_summarize(id, cx);
                }
            }
        }))
    }

    // --- Renombrar ---

    fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = self.selected_rec() else {
            return;
        };
        let (id, title) = (rec.id.clone(), rec.title.clone());
        let input = cx.new(|cx| {
            let mut input = TextInput::new(t("pill.meetings.actions.namePlaceholder"), hsla(TEXT), hsla(MUTED), hsla(TEXT), cx);
            input.set_text(title, cx);
            input
        });
        window.focus(&input.focus_handle(cx), cx);
        self.ops.rename = Some((id, input));
        self.ops.menu = None;
        cx.notify();
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, input)) = self.ops.rename.take() else {
            return;
        };
        window.focus(&self.focus, cx);
        cx.notify();
        let Some(title) = pipeline::clean_title(input.read(cx).text()) else {
            return;
        };
        let Some(paths) = self.paths() else {
            return;
        };
        let Some(rec) = self.items.iter_mut().find(|r| r.id == id) else {
            return;
        };
        if rec.title == title {
            return;
        }
        // Se ve al tiro; la base se escribe en el hilo.
        rec.title = title.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = id.clone();
                    async move { pipeline::rename(&paths, &id, &title) }
                })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(()) => view.reload(cx),
                Err(error) => {
                    view.fail_notice(&id, tf("pill.meetings.actions.renameFailed", &[("error", &error)]), cx);
                    view.reload(cx);
                }
            });
        })
        .detach();
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ops.rename.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    // --- Eliminar ---

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        self.delete_many(vec![id], cx);
    }

    /// Saca de la lista al tiro, sin preguntar: «Deshacer» las devuelve durante
    /// `UNDO_TTL`. Lo que ya esperaba se suma al mismo aviso y el plazo parte
    /// de nuevo. Las que se están grabando, transcribiendo o resumiendo se
    /// quedan, y se avisa.
    pub(super) fn delete_many(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let Some(paths) = self.paths() else {
            return;
        };
        self.ops.menu = None;
        let ids: Vec<String> = ids.into_iter().filter(|id| self.index_of(id).is_some()).collect();
        let free = self.deletable(&ids, cx);
        let (gone, kept): (Vec<String>, Vec<String>) = ids.into_iter().partition(|id| free.contains(id));
        match kept.len() {
            0 => {}
            1 => self.toast(t("pill.meetings.pick.inUseOne"), None, cx),
            n => self.toast(tf("pill.meetings.pick.inUse", &[("count", &n)]), None, cx),
        }
        if gone.is_empty() {
            return;
        }
        if self.ops._quit.is_none() {
            self.ops._quit = Some(cx.on_app_quit(|view, _| {
                // Soltarlas las borra (ver `Drop`), en este mismo hilo.
                drop(view.ops.bin.take());
                async {}
            }));
        }

        // La de abajo toma su lugar (o la de arriba, si era la última). Al
        // cambiar la elegida, el reproductor se detiene (`sync_player`).
        // Con una búsqueda, la vecina es una de las que se ven.
        let going: HashSet<&str> = gone.iter().map(String::as_str).collect();
        let open = self.selected_rec().map(|r| r.id.clone());
        let open_gone = open.as_deref().is_some_and(|id| going.contains(id));
        let keep = if open_gone {
            let visible: Vec<String> = self.visible_rows().iter().map(|&ix| self.items[ix].id.clone()).collect();
            self.ops.undo_open = open.clone();
            open.as_deref().and_then(|id| picks::neighbor(&visible, id, &going)).map(str::to_string)
        } else {
            open
        };

        self.ops.bin.add(
            gone.iter().map(|id| PendingDelete { id: id.clone(), paths: Some(paths.clone()) }),
            UNDO_TTL,
            Instant::now(),
        );
        for id in &gone {
            // Si esperaba su turno, no parte mientras se pueda deshacer.
            pipeline::shelve(id, true);
        }
        if self.ops.rename.as_ref().is_some_and(|(id, _)| going.contains(id.as_str())) {
            self.ops.rename = None;
        }

        self.items.retain(|r| !going.contains(r.id.as_str()));
        let index = keep.and_then(|id| self.index_of(&id));
        self.load_detail(index, open_gone);
        // `visible` y los fragmentos guardan índices de `items`: se corrieron.
        self.apply_search(false, cx);
        self.arm_undo(cx);
        cx.notify();
    }

    /// Espera lo que queda del plazo; si entretanto nada lo movió, borra.
    fn arm_undo(&mut self, cx: &mut Context<Self>) {
        if self.ops.bin.is_empty() || self.ops.bin.held() {
            return;
        }
        let generation = self.ops.bin.generation();
        let left = self.ops.bin.remaining(Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            let _ = this.update(cx, |view, cx| {
                if view.ops.bin.generation() == generation {
                    view.commit_deletes(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Con el cursor sobre el aviso la cuenta se detiene.
    pub(super) fn hold_undo(&mut self, held: bool, cx: &mut Context<Self>) {
        if self.ops.bin.hold(held, Instant::now()) {
            self.arm_undo(cx);
            cx.notify();
        }
    }

    fn commit_deletes(&mut self, cx: &mut Context<Self>) {
        let batch = self.ops.bin.take();
        self.ops.undo_open = None;
        if batch.is_empty() {
            return;
        }
        self.ops.deleting.extend(batch.iter().map(|p| p.id.clone()));
        cx.spawn(async move |this, cx| {
            // Si el hilo no llega a correr, cada una se borra al soltarse.
            let results = cx
                .background_spawn(async move { batch.into_iter().map(PendingDelete::run).collect::<Vec<_>>() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let mut failed = Vec::new();
                for (id, result) in results {
                    view.ops.deleting.remove(&id);
                    match result {
                        Ok(()) => {
                            view.ops.failures.remove(&id);
                            view.ops.silent.remove(&id);
                            if view.ops.edit.as_ref().is_some_and(|e| e.id == id) {
                                view.ops.edit = None;
                            }
                            if view.ops.mail.as_ref().is_some_and(|m| m.id == id) {
                                view.ops.mail = None;
                            }
                        }
                        // Vuelve a la lista, con el porqué.
                        Err(error) => {
                            pipeline::shelve(&id, false);
                            failed.push((id, error));
                        }
                    }
                }
                if let Some((_, error)) = failed.first() {
                    let text = match failed.len() {
                        1 => tf("pill.meetings.actions.deleteFailed", &[("error", error)]),
                        n => tf("pill.meetings.pick.deleteFailed", &[("count", &n), ("error", error)]),
                    };
                    view.toast(text, None, cx);
                }
                for (id, error) in failed {
                    view.fail_notice(&id, tf("pill.meetings.actions.deleteFailed", &[("error", &error)]), cx);
                }
                view.reload(cx);
            });
        })
        .detach();
    }

    /// «Deshacer»: vuelven todas tal cual estaban; la que estaba abierta, abierta.
    fn undo_delete(&mut self, cx: &mut Context<Self>) {
        if self.settings.is_some() || self.ops.bin.is_empty() {
            return;
        }
        let restored: Vec<String> = self.ops.bin.take().into_iter().map(PendingDelete::cancel).collect();
        for id in &restored {
            pipeline::shelve(id, false);
        }
        let open = self
            .ops
            .undo_open
            .take()
            .filter(|id| restored.contains(id))
            .or_else(|| (restored.len() == 1).then(|| restored[0].clone()));
        self.reload(cx);
        if let Some(ix) = open.and_then(|id| self.index_of(&id)) {
            if self.selected != Some(ix) {
                self.load_detail(Some(ix), true);
            }
        }
        cx.notify();
    }

    /// Supr: elimina la elegida, o todas las elegidas. Solo con el foco en la
    /// ventana: un ⌘⌫ que ningún campo de texto toma sube hasta aquí y no puede
    /// borrar nada.
    fn delete_selected(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.keys_free(window) {
            return;
        }
        if self.picking() {
            self.delete_picked(cx);
        } else if let Some(id) = self.selected_rec().map(|r| r.id.clone()) {
            self.delete(id, cx);
        }
    }

    /// Las acciones de teclado de eliminar y deshacer, y las de elegir varias,
    /// en la raíz de la ventana.
    pub(super) fn delete_actions(el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let el = el
            .on_action(cx.listener(|v, _: &DeleteSelected, window, cx| v.delete_selected(window, cx)))
            .on_action(cx.listener(|v, _: &UndoDelete, _, cx| v.undo_delete(cx)));
        Self::multi_actions(el, cx)
    }

    /// Un aviso sobre la lista, que se va solo.
    pub(super) fn toast(&mut self, text: impl Into<SharedString>, reveal: Option<PathBuf>, cx: &mut Context<Self>) {
        self.ops.toast_seq += 1;
        let seq = self.ops.toast_seq;
        self.ops.toast = Some(Toast { text: text.into(), reveal, seq });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TTL).await;
            let _ = this.update(cx, |view, cx| {
                if view.ops.toast.as_ref().is_some_and(|t| t.seq == seq) {
                    view.ops.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Recalcula qué reuniones transcritas no tienen voz. Lee solo las que
    /// están «Transcrita» (las otras o no tienen texto o ya tienen resumen),
    /// en otro hilo: con varias reuniones largas, leerlas todas al volver a
    /// la ventana la dejaba pegada.
    pub(super) fn refresh_silent(&mut self, cx: &mut Context<Self>) {
        let Some(source) = &self.source else {
            return;
        };
        let ids: Vec<String> = self
            .items
            .iter()
            .filter(|r| r.status == atic_core::RecordingStatus::Transcribed)
            .map(|r| r.id.clone())
            .collect();
        let Some(paths) = source.paths().cloned() else {
            // Los datos de muestra están en memoria.
            self.ops.silent = ids
                .into_iter()
                .filter(|id| source.transcript(id).ok().flatten().is_some_and(|t| pipeline::is_silent(&t)))
                .collect();
            return;
        };
        self.ops.silent_epoch += 1;
        let epoch = self.ops.silent_epoch;
        let seen = self.ops.silent_seen.clone();
        cx.spawn(async move |this, cx| {
            let silent = cx
                .background_spawn(async move {
                    ids.into_iter()
                        .filter(|id| silent_on_disk(&paths, id, &seen))
                        .collect::<std::collections::HashSet<_>>()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.ops.silent_epoch == epoch && view.ops.silent != silent {
                    view.ops.silent = silent;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // --- Leer el resumen guardado (copiar, editar, correo) ---

    /// Lee el resumen en un hilo y sigue con `then` en la ventana.
    fn with_summary(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Option<Summary>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let input = self.export_input();
        cx.spawn_in(window, async move |this, cx| {
            let summary = match input {
                ExportInput::Loaded(_, summary) => summary,
                ExportInput::Disk(paths) => {
                    cx.background_spawn(async move { Summary::load(&paths.summary_path(&id)).ok().flatten() })
                        .await
                }
            };
            let _ = this.update_in(cx, |view, window, cx| then(view, summary, window, cx));
        })
        .detach();
    }

    fn export_input(&self) -> ExportInput {
        match (self.paths(), self.source.as_ref(), self.selected_rec()) {
            (Some(paths), _, _) => ExportInput::Disk(paths),
            (None, Some(source), Some(rec)) => ExportInput::Loaded(
                source.transcript(&rec.id).ok().flatten(),
                source.summary(&rec.id).ok().flatten(),
            ),
            _ => ExportInput::Loaded(None, None),
        }
    }

    fn copy_summary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_rec().map(|r| r.id.clone()) else {
            return;
        };
        self.ops.menu = None;
        self.with_summary(id.clone(), window, cx, move |view, summary, _, cx| match summary {
            Some(summary) => {
                cx.write_to_clipboard(ClipboardItem::new_string(summary.body));
                view.notice(&id, t("pill.meetings.actions.summaryCopied"), None, cx);
            }
            None => view.notice(&id, t("pill.meetings.actions.noSummaryToCopy"), None, cx),
        });
    }

    /// Manda el resumen al celular por el registro de acciones (`phone.send_text`):
    /// en un hilo, y el resultado sale en el aviso de la reunión.
    fn send_summary_to_phone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = self.selected_rec().cloned() else {
            return;
        };
        self.ops.menu = None;
        let id = rec.id.clone();
        let file_name = export::file_name(&rec.title, Format::Markdown);
        self.with_summary(rec.id, window, cx, move |view, summary, _, cx| {
            let Some(summary) = summary else {
                view.notice(&id, t("pill.phoneShare.noSummary"), None, cx);
                return;
            };
            // Uno largo va como archivo, que termina de llegar después.
            let as_file = summary.body.len() > atic_sync::MAX_CLIP_BYTES;
            cx.spawn(async move |this, cx| {
                let sent = cx
                    .background_spawn(async move { crate::phone_share::send_text("meetings", &summary.body, &file_name) })
                    .await;
                let _ = this.update(cx, |view, cx| match sent {
                    Ok(()) if as_file => view.notice(&id, t("pill.phoneShare.sendingFile"), None, cx),
                    Ok(()) => view.notice(&id, t("pill.phoneShare.summarySent"), None, cx),
                    Err(error) => view.notice(&id, error, None, cx),
                });
            })
            .detach();
        });
    }

    fn begin_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_rec().map(|r| r.id.clone()) else {
            return;
        };
        self.ops.mail = None;
        self.with_summary(id.clone(), window, cx, move |view, summary, window, cx| {
            let body = summary.as_ref().map(|s| s.body.clone()).unwrap_or_default();
            let area = cx.new(|cx| {
                let mut area = TextArea::new(t("pill.meetings.actions.summaryPlaceholder"), hsla(super::BODY), hsla(MUTED), hsla(TEXT), cx);
                area.set_text(&body, cx);
                area
            });
            window.focus(&area.focus_handle(cx), cx);
            view.ops.edit = Some(Edit { id, area, previous: summary });
            cx.notify();
        });
    }

    fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.ops.edit.take() else {
            return;
        };
        window.focus(&self.focus, cx);
        let body = edit.area.read(cx).text().to_string();
        let unchanged = edit.previous.as_ref().is_some_and(|s| s.body.trim_end() == body.trim_end());
        let (Some(paths), Some(title)) = (
            self.paths(),
            self.items.iter().find(|r| r.id == edit.id).map(|r| r.title.clone()),
        ) else {
            return;
        };
        if unchanged || body.trim().is_empty() {
            cx.notify();
            return;
        }
        let summary = pipeline::edited_summary(edit.previous.as_ref(), &body, self.ops.template(), &title);
        let id = edit.id;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = id.clone();
                    async move { pipeline::save_summary(&paths, &id, &summary) }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(()) => view.notice(&id, t("pill.meetings.actions.summarySaved"), None, cx),
                    Err(error) => view.fail_notice(&id, tf("pill.meetings.pipeline.saveSummaryFailed", &[("error", &error)]), cx),
                }
                view.reload(cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ops.edit.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    // --- Correo ---

    fn open_mail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_rec().map(|r| r.id.clone()) else {
            return;
        };
        if self.ops.mail.as_ref().is_some_and(|m| m.id == id) {
            self.ops.mail = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        let input = cx.new(|cx| TextInput::new(t("pill.meetings.actions.recipientsPlaceholder"), hsla(TEXT), hsla(MUTED), hsla(TEXT), cx));
        window.focus(&input.focus_handle(cx), cx);
        self.ops.mail = Some(Mail { id, input, error: None, sending: false });
        cx.notify();
    }

    fn close_mail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ops.mail.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn send_mail(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = self.paths() else {
            return;
        };
        let Some(mail) = self.ops.mail.as_mut().filter(|m| !m.sending) else {
            return;
        };
        let to = match pipeline::parse_recipients(mail.input.read(cx).text()) {
            Ok(to) => to,
            Err(error) => {
                mail.error = Some(error);
                cx.notify();
                return;
            }
        };
        mail.error = None;
        mail.sending = true;
        let id = mail.id.clone();
        let title = self.items.iter().find(|r| r.id == id).map(|r| r.title.clone()).unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = id.clone();
                    async move {
                        // Se manda lo guardado: el archivo y el correo dicen lo mismo.
                        let summary = Summary::load(&paths.summary_path(&id))
                            .map_err(|e| e.to_string())?
                            .ok_or(t("pill.meetings.actions.noSummaryToSend"))?;
                        let mail = OutgoingMail {
                            to,
                            subject: pipeline::mail_subject(Some(&summary), &title),
                            body: summary.body.clone(),
                        };
                        pipeline::send_mail(&paths, &mail)
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(outcome) => {
                        view.ops.mail = None;
                        let text = match outcome {
                            MailOutcome::Draft(url) => {
                                cx.open_url(&url);
                                t("pill.meetings.actions.draftOpened").to_string()
                            }
                            MailOutcome::Sent(text) => text,
                        };
                        view.notice(&id, text, None, cx);
                    }
                    Err(error) => {
                        if let Some(mail) = view.ops.mail.as_mut() {
                            mail.sending = false;
                            mail.error = Some(error);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// La reunión entera (resumen si hay, y la transcripción) en Markdown al
    /// portapapeles: lo mismo que «Exportar» a .md, listo para pegar en Claude.
    fn copy_for_claude(&mut self, cx: &mut Context<Self>) {
        let Some(rec) = self.selected_rec().cloned() else {
            return;
        };
        self.ops.menu = None;
        let input = self.export_input();
        cx.spawn(async move |this, cx| {
            let id = rec.id.clone();
            let result = cx
                .background_spawn(async move {
                    let (transcript, summary) = match input {
                        ExportInput::Loaded(t, s) => (t, s),
                        ExportInput::Disk(paths) => (
                            Transcript::load(&paths.transcript_path(&rec.id))?,
                            Summary::load(&paths.summary_path(&rec.id))?,
                        ),
                    };
                    anyhow::ensure!(transcript.is_some() || summary.is_some(), crate::i18n::t("pill.meetings.actions.noTranscript"));
                    let doc = export::Document {
                        recording: &rec,
                        transcript: transcript.as_ref(),
                        summary: summary.as_ref(),
                    };
                    Ok(export::markdown(&doc))
                })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    view.notice(&id, crate::keymap::hint(t("pill.meetings.actions.copiedForClaude")), None, cx);
                }
                Err(error) => view.fail_notice(&id, tf("pill.meetings.actions.copyFailed", &[("error", &error)]), cx),
            });
        })
        .detach();
        cx.notify();
    }

    /// «Pegar llave» del aviso: guarda la llave de Groq del portapapeles y
    /// vuelve a transcribir, sin pasar por Ajustes.
    fn paste_groq_key(&mut self, id: String, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
        let problem = if !super::settings::looks_like_key(&text) {
            t("pill.meetings.actions.noKeyInClipboard").to_string()
        } else {
            match atic_core::secrets::set_secret(atic_core::SecretKind::GroqApiKey, text.trim()) {
                Ok(()) => {
                    super::settings::key_saved(atic_core::SecretKind::GroqApiKey, text.trim());
                    return self.start_transcribe(id, cx);
                }
                Err(error) => tf("pill.meetings.actions.keySaveFailed", &[("error", &error)]),
            }
        };
        // «Reintentar» vuelve a transcribir: sin llave, reaparecen los botones.
        let failure = Failure::Message(problem);
        self.ops.failures.insert(id, Failed { job: Job::Transcribe, failure });
        cx.notify();
    }

    /// Relee si el resumen tiene su llave: al abrir, al volver a la ventana
    /// y al cerrar Ajustes.
    pub(super) fn refresh_summary_ready(&mut self) {
        self.ops.summary_ready = self.paths().is_none_or(|paths| pipeline::summary_ready(&paths));
        self.ops.models = self.paths().map(|paths| pipeline::summary_models(&paths)).unwrap_or_default();
    }

    // --- Exportar ---

    fn export(&mut self, format: Format, cx: &mut Context<Self>) {
        let Some(rec) = self.selected_rec().cloned() else {
            return;
        };
        self.ops.menu = None;
        let input = self.export_input();
        let dir = downloads_dir();
        let name = export::file_name(&rec.title, format);
        let picked = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |this, cx| {
            // Si el diálogo de Windows falla, a Descargas (y se avisa dónde).
            let (target, fallback) = match picked.await {
                Ok(Ok(Some(path))) => (path, false),
                Ok(Ok(None)) => return,
                _ => (unique_path(&dir.join(&name)), true),
            };
            let id = rec.id.clone();
            let result = cx
                .background_spawn(async move {
                    let (transcript, summary) = match input {
                        ExportInput::Loaded(t, s) => (t, s),
                        ExportInput::Disk(paths) => (
                            Transcript::load(&paths.transcript_path(&rec.id))?,
                            Summary::load(&paths.summary_path(&rec.id))?,
                        ),
                    };
                    let doc = export::Document {
                        recording: &rec,
                        transcript: transcript.as_ref(),
                        summary: summary.as_ref(),
                    };
                    export::write(&doc, format, &target)
                })
                .await;
            let _ = this.update(cx, |view, cx| match result {
                Ok(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let text = if fallback {
                        tf("pill.meetings.actions.savedToDownloads", &[("name", &name)])
                    } else {
                        tf("pill.meetings.actions.exported", &[("name", &name)])
                    };
                    view.notice(&id, text, Some(path), cx);
                }
                Err(error) => view.fail_notice(&id, tf("page.meetings.exportFail", &[("error", &error)]), cx),
            });
        })
        .detach();
        cx.notify();
    }
}

impl Running {
    fn new(job: Job) -> Self {
        Self { job, progress: 0.0, stage: None, draft: String::new(), sections: Vec::new(), arrivals: Default::default() }
    }
}

// --- Elementos ---------------------------------------------------------------------

impl MeetingsView {
    /// El título de la cabecera: un clic lo vuelve un campo para renombrar.
    pub(super) fn title_view(&self, rec: &Recording, cx: &mut Context<Self>) -> AnyElement {
        if let Some((_, input)) = self.ops.rename.as_ref().filter(|(id, _)| *id == rec.id) {
            return div()
                .key_context(FIELD_CONTEXT)
                .on_action(cx.listener(|v, _: &FieldConfirm, window, cx| v.commit_rename(window, cx)))
                .on_action(cx.listener(|v, _: &FieldCancel, window, cx| v.cancel_rename(window, cx)))
                .on_action(cx.listener(|_, _: &Swallow, _, _| {}))
                .on_mouse_down_out(cx.listener(|v, _, window, cx| v.commit_rename(window, cx)))
                // El texto queda donde estaba el título: el fondo sale hacia afuera.
                .ml(px(-10.))
                .px(px(10.))
                .h(px(32.))
                .flex()
                .items_center()
                .rounded(gpui_m3::theme::corner::S)
                .bg(hsla(ITEM))
                // Con la letra del título que reemplaza: al renombrar no cambia de tamaño.
                .map(|el| match crate::theme::expressive() {
                    Some(_) => el.type_emphasized(type_scale::HEADLINE_SMALL),
                    None => el.text_size(px(20.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD),
                })
                .child(input.clone())
                .into_any_element();
        }
        let editable = self.paths().is_some();
        // Expressive: el titular de M3, más grande y sin negrita.
        let expressive = crate::theme::expressive().is_some();
        let title = div()
            .id("meeting-title")
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .map(|el| {
                // El título de la reunión es el héroe de la vista: el titular enfatizado de M3.
                if expressive {
                    el.type_emphasized(gpui_m3::theme::type_scale::HEADLINE_SMALL)
                } else {
                    el.text_size(px(20.)).line_height(px(28.)).font_weight(FontWeight::SEMIBOLD)
                }
            })
            .child(div().min_w_0().truncate().child(SharedString::from(rec.title.clone())))
            .when(editable, |el| {
                el.cursor_pointer()
                    .tooltip(hover::tip(t("pill.meetings.actions.renameTip")))
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| v.begin_rename(window, cx)))
            });
        if !editable {
            return title.into_any_element();
        }
        title
            .fx("meeting-title-fx", |el, h| {
                el.child(
                    svg()
                        .path("icons/pencil.svg")
                        .size(px(14.))
                        .flex_none()
                        .text_color(hsla(MUTED).opacity(h.over)),
                )
            })
            .into_any_element()
    }

    /// Hay un aviso sobre la lista.
    pub(super) fn undo_shown(&self) -> bool {
        !self.ops.bin.is_empty() || self.ops.toast.is_some()
    }

    /// Los avisos sobre el pie de la lista: el del momento y, debajo, el de lo
    /// eliminado, con «Deshacer».
    pub(super) fn undo_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.undo_shown() {
            return None;
        }
        let inset = super::gutter() + 8.;
        let mut stack = div()
            .absolute()
            .left(px(inset))
            .bottom(px(inset))
            .w(px(self.list_w - 16.))
            .flex()
            .flex_col()
            .gap(px(6.));
        if let Some(toast) = &self.ops.toast {
            let card = toast_card("list-toast", cx)
                .child(div().flex_1().min_w_0().child(toast.text.clone()))
                .when_some(toast.reveal.clone(), |el, path| {
                    el.child(link_button("toast-reveal", t("pill.meetings.actions.reveal"), move |_, _, cx: &mut App| {
                        cx.reveal_path(&path)
                    }))
                })
                .child(super::close_button(
                    "toast-close",
                    t("page.common.close"),
                    cx.listener(|v, _: &ClickEvent, window, cx| {
                        window.focus(&v.focus, cx);
                        v.ops.toast = None;
                        cx.notify();
                    }),
                ));
            stack = stack.child(toast_in(card, gpui::ElementId::NamedInteger("toast-in".into(), toast.seq), cx));
        }
        if !self.ops.bin.is_empty() {
            stack = stack.child(self.deleted_toast(cx));
        }
        Some(stack.into_any_element())
    }

    fn deleted_toast(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.ops.bin.items().len();
        let text: SharedString = match count {
            1 => t("pill.meetings.actions.deleted").into(),
            n => tf("pill.meetings.pick.deleted", &[("count", &n)]).into(),
        };
        let now = Instant::now();
        let countdown = Countdown { left: self.ops.bin.remaining(now), since: (!self.ops.bin.held()).then_some(now) };
        let card = toast_card("undo-toast", cx)
            .on_hover(cx.listener(|v, hovered: &bool, _, cx| v.hold_undo(*hovered, cx)))
            // Con varias, el texto necesita el ancho.
            .when(count == 1, |el| el.child(svg().path("icons/trash.svg").size(px(14.)).flex_none().text_color(hsla(MUTED))))
            .child(div().flex_1().min_w_0().child(text))
            .child(link_button("undo-delete", t("overlay.windowFlip.undo"), cx.listener(|v, _: &ClickEvent, window, cx| {
                window.focus(&v.focus, cx);
                v.undo_delete(cx);
            })))
            .child(
                // La cuenta regresiva: una línea fina que se acorta hacia la
                // izquierda; puntas redondas, lejos de las esquinas.
                div()
                    .absolute()
                    .left(px(14.))
                    .right(px(14.))
                    .bottom(px(5.))
                    .h(px(2.))
                    .rounded_full()
                    .bg(hsla(TEXT).opacity(0.07))
                    .child(countdown),
            );
        toast_in(card, "undo-in".into(), cx)
    }

    /// La fila de acciones de la cabecera, a la derecha.
    pub(super) fn header_actions(&self, rec: &Recording, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let id = rec.id.clone();
        let has_audio = rec.mic_path.is_some() || rec.system_path.is_some();
        let writable = self.paths().is_some();
        let running = self.ops.jobs.get(&id);
        let outside_busy = running.is_none() && pipeline::busy(rec.status);
        let has_summary = !detail.sections.is_empty();
        // Sin voz no hay nada que resumir: «Transcribir de nuevo» queda en ⋯.
        let silent = detail.has_transcript && detail.blocks.is_empty();

        // 2 px: centrada con la línea del título (32 px), no con su borde.
        let mut row = div().mt(px(2.)).flex().flex_none().flex_wrap().items_center().gap(px(6.));
        if pipeline::queued(&id) {
            row = row.child(queued_pill());
            if writable && pipeline::can_hurry(&id) {
                let id = id.clone();
                row = row.child(ghost_pill("meeting-hurry", t("pill.meetings.queue.first"), cx.listener(
                    move |v, _: &ClickEvent, _, cx| v.start_transcribe(id.clone(), cx),
                )));
            }
        } else if let Some(run) = running {
            row = row.child(progress_pill(run));
        } else if writable && !outside_busy {
            if !detail.has_transcript && has_audio {
                let id = id.clone();
                row = row.child(primary_pill("meeting-transcribe", "icons/audio-lines.svg", t("page.meetings.transcribe"), "", cx.listener(
                    move |v, _: &ClickEvent, _, cx| v.start_transcribe(id.clone(), cx),
                )));
            } else if detail.has_transcript && !has_summary && !silent && self.ops.summary_ready {
                let id = id.clone();
                row = row.child(primary_pill("meeting-summarize", "icons/sparkles.svg", t("page.meetings.summarize"), crate::keymap::hint("Ctrl+Enter"), cx.listener(
                    move |v, _: &ClickEvent, _, cx| v.start_summarize(id.clone(), cx),
                )));
            }
        }

        // Sin llave para resumir, lo primero es llevarse la reunión a Claude.
        if detail.has_transcript && !silent {
            let on_click = cx.listener(|v, _: &ClickEvent, _, cx| v.copy_for_claude(cx));
            if !has_summary && !self.ops.summary_ready && running.is_none() {
                row = row.child(primary_pill("meeting-claude", "icons/copy.svg", t("pill.meetings.actions.copyForClaude"), "", on_click));
            } else {
                row = row.child(ghost_pill("meeting-claude", t("pill.meetings.actions.copyForClaude"), on_click));
            }
        }

        let can_export = detail.has_transcript || has_summary;
        let export_open = self.ops.menu == Some(Menu::Export);
        let styled = crate::theme::styled().is_some();
        // Con estilo, un chip de elegir de gpui-m3: su flecha se da vuelta al abrir.
        let export_button = if styled {
            let chip = gpui_m3::Chip::new("meeting-export", t("page.meetings.export")).open(export_open);
            let chip = if can_export {
                chip.on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_menu(Menu::Export, cx)))
            } else {
                chip.muted(true).inert(true)
            };
            div()
                .id("meeting-export-tip")
                .when(can_export, |el| el.tooltip(hover::tip(crate::keymap::hint(t("pill.meetings.actions.exportTip")))))
                .map(|el| crate::glass_pieces::behind(el, 8.))
                .child(chip)
                .into_any_element()
        } else {
            self.atic_export_button(can_export, export_open, cx)
        };
        let mut export = div().relative().child(export_button);
        if export_open {
            export = export.children(self.menu_panel(Menu::Export, 200., false, cx));
        }
        row = row.child(export);

        let more_open = self.ops.menu == Some(Menu::More);
        let more_button = if styled {
            super::icon_button(
                "meeting-more",
                "icons/ellipsis.svg",
                crate::keymap::hint(t("pill.meetings.peek.more")),
                more_open,
                cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_menu(Menu::More, cx)),
            )
        } else {
            div()
                .id("meeting-more")
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(14.))
                .cursor_pointer()
                .tooltip(hover::tip(crate::keymap::hint(t("pill.meetings.peek.more"))))
                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_menu(Menu::More, cx)))
                .child(svg().path("icons/ellipsis.svg").size(px(14.)).text_color(hsla(TEXT)))
                .hover_bg("meeting-more-fx", hsla(ITEM), hsla(SURFACE_ON))
                .lit(more_open)
                .into_any_element()
        };
        let mut more = div().relative().child(more_button);
        if more_open {
            more = more.children(self.menu_panel(Menu::More, 240., false, cx));
        }
        row.child(more).into_any_element()
    }

    /// El «Exportar ⌄» de «Atic».
    fn atic_export_button(&self, can_export: bool, export_open: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("meeting-export")
            .h(px(28.))
            .pl(px(12.))
            .pr(px(9.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(14.))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .when(!can_export, |el| el.text_color(hsla(FAINT)))
            .when(can_export, |el| {
                el.cursor_pointer()
                    .tooltip(hover::tip(crate::keymap::hint(t("pill.meetings.actions.exportTip"))))
                    .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_menu(Menu::Export, cx)))
            })
            .child(t("page.meetings.export"))
            .child(svg().path("icons/chevron-down.svg").size(px(12.)).text_color(hsla(MUTED)))
            .hover_bg("meeting-export-fx", hsla(ITEM), hsla(if can_export { SURFACE_ON } else { ITEM }))
            .lit(export_open)
            .into_any_element()
    }

    /// Bajo la fecha: el error del último trabajo (con «Reintentar») o un
    /// aviso corto (copiado, exportado…).
    pub(super) fn notice_line(&self, rec: &Recording, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(failed) = self.ops.failures.get(&rec.id) {
            let what = match (failed.job, &failed.failure) {
                (_, Failure::MissingGroqKey) => String::new(),
                (Job::Transcribe, _) => t("pill.meetings.actions.transcribeFailedPrefix").into(),
                (Job::Summarize, _) => String::new(),
            };
            let id = rec.id.clone();
            // Con estilo, el contenedor de error de M3.
            let (bg, fg) = match crate::theme::styled() {
                Some(_) => {
                    let s = gpui_m3::Theme::of(cx);
                    (s.error_container, s.on_error_container)
                }
                None => (hsla(RED).opacity(0.12), hsla(0xf0a497)),
            };
            let mut line = div()
                .mt(px(4.))
                .px(px(12.))
                .py(px(7.))
                .rounded(px(crate::theme::styled().map_or(12., |t| t.r_pop)))
                .bg(bg)
                .flex()
                .items_center()
                .gap(px(10.))
                .type_style(type_scale::BODY_SMALL)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(fg)
                        .child(format!("{what}{}", failed.failure.text())),
                );
            let job = failed.job;
            let retry = matches!(failed.failure, Failure::Message(_)) && self.paths().is_some();
            if failed.failure == Failure::MissingGroqKey {
                line = line.child(link_button("notice-groq-get", t("pill.meetings.actions.getKey"), cx.listener(
                    |v, _: &ClickEvent, _, cx| {
                        cx.open_url(GROQ_KEYS_URL);
                        v.ops.groq_guide.get_or_insert(0);
                        cx.notify();
                    },
                )));
                let id = id.clone();
                line = line.child(link_button("notice-groq-paste", t("pill.meetingsSettings.pasteKey"), cx.listener(
                    move |v, _: &ClickEvent, _, cx| v.paste_groq_key(id.clone(), cx),
                )));
            } else if retry && self.selected_rec().is_some_and(|r| r.id == id) {
                let id = id.clone();
                line = line.child(link_button("notice-retry", t("pill.meetingsSettings.retry"), cx.listener(
                    move |v, _: &ClickEvent, _, cx| match job {
                        Job::Transcribe => v.start_transcribe(id.clone(), cx),
                        Job::Summarize => v.start_summarize(id.clone(), cx),
                    },
                )));
            }
            let id = rec.id.clone();
            line = line.child(
                super::icon_button("notice-close", "icons/x.svg", "", false, cx.listener(
                    move |v, _: &ClickEvent, _, cx| {
                        v.ops.failures.remove(&id);
                        v.ops.groq_guide = None;
                        cx.notify();
                    },
                )),
            );
            if let Some(step) = self.ops.groq_guide.filter(|_| failed.failure == Failure::MissingGroqKey) {
                let guide = self.groq_guide(step, cx);
                return Some(div().flex().flex_col().child(line).child(guide).into_any_element());
            }
            return Some(line.into_any_element());
        }
        let notice = self.ops.notice.as_ref().filter(|n| n.id == rec.id)?;
        let mut line = div()
            .mt(px(4.))
            .flex()
            .items_center()
            .gap(px(10.))
            .type_style(type_scale::BODY_SMALL)
            .text_color(hsla(MUTED))
            .child(div().size(px(6.)).flex_none().rounded_full().bg(hsla(super::GREEN)))
            .child(div().min_w_0().truncate().child(notice.text.clone()));
        if let Some(path) = notice.reveal.clone() {
            line = line.child(link_button("notice-reveal", t("pill.meetings.actions.reveal"), move |_, _, cx: &mut App| cx.reveal_path(&path)));
        }
        Some(line.into_any_element())
    }

    /// La guía de la llave de Groq en el paso `step` (ver `groq_guide`).
    fn groq_guide(&self, step: usize, cx: &mut Context<Self>) -> AnyElement {
        super::groq_guide::card(
            step,
            guide_to(Some(step.saturating_sub(1)), cx),
            guide_to(Some(step + 1), cx),
            guide_to(None, cx),
        )
    }

    /// El menú abierto bajo su botón: entra fundiéndose y bajando 4 px, y
    /// mientras está tiene el foco (↑/↓, Inicio/Fin, Enter, Esc).
    fn menu_panel(&self, menu: Menu, width: f32, left: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entries = self.entries(menu);
        if entries.is_empty() {
            return None;
        }
        let cursor = self.ops.menu_cursor;
        let items = entries.into_iter().enumerate().map(|(ix, entry)| {
            let cmd = entry.cmd;
            menu_item(
                entry.id,
                entry.icon,
                entry.label,
                entry.detail,
                cursor == Some(ix),
                cx.listener(move |v, _: &ClickEvent, window, cx| v.run_cmd(menu, cmd.clone(), window, cx)),
                // El cursor sigue al mouse: nunca quedan dos ítems encendidos.
                cx.listener(move |v, hovered: &bool, _, cx| {
                    if *hovered && v.ops.menu_cursor != Some(ix) {
                        v.ops.menu_cursor = Some(ix);
                        cx.notify();
                    }
                }),
            )
        });
        let id = match menu {
            Menu::Export => "menu-export",
            Menu::More => "menu-more",
            Menu::Template => "menu-template",
            Menu::Regenerate => "menu-regenerate",
        };
        // Con estilo, la superficie de menú de M3: su contenedor, su radio y su sombra.
        let styled = crate::theme::styled().map(|t| (t, *gpui_m3::Theme::of(cx)));
        let panel = div()
            .id(id)
            .key_context(MENU_CONTEXT)
            .when_some(self.ops.menu_focus.as_ref(), |el, focus| el.track_focus(focus))
            .on_action(cx.listener(|v, _: &MenuPrev, _, cx| v.menu_step(-1, cx)))
            .on_action(cx.listener(|v, _: &MenuNext, _, cx| v.menu_step(1, cx)))
            .on_action(cx.listener(|v, _: &MenuFirst, _, cx| v.menu_edge(false, cx)))
            .on_action(cx.listener(|v, _: &MenuLast, _, cx| v.menu_edge(true, cx)))
            .on_action(cx.listener(|v, _: &MenuPick, window, cx| v.menu_pick(window, cx)))
            .on_action(cx.listener(|v, _: &MenuClose, _, cx| {
                v.ops.menu = None;
                cx.notify();
            }))
            .absolute()
            .when(left, |el| el.left_0())
            .when(!left, |el| el.right_0())
            .w(px(width))
            .p(px(4.))
            .map(|el| match &styled {
                Some((t, scheme)) => el
                    .rounded(px(t.r_pop))
                    .bg(scheme.surface_container)
                    .shadow(gpui_m3::shadow_pop(scheme)),
                None => el.rounded(px(14.)).bg(hsla(MENU)),
            })
            .flex()
            .flex_col()
            .gap(px(1.))
            .occlude()
            .on_mouse_down_out(cx.listener(|v, _, _, cx| v.close_menu(cx)))
            .children(items);
        // Entra fundiéndose; con movimiento reducido, ya en su lugar.
        let panel = if gpui_m3::MotionSettings::get(cx).reduced {
            panel.top(px(34.)).into_any_element()
        } else {
            panel
                .with_animation(
                    "menu-in",
                    Animation::new(super::motion::FADE).with_easing(gpui::ease_out_quint()),
                    |el, t| el.opacity(t).top(px(34. - super::motion::RISE * (1. - t))),
                )
                .into_any_element()
        };
        Some(gpui::deferred(panel).with_priority(1).into_any_element())
    }

    // --- La pestaña Resumen ---

    pub(super) fn summary_view(&self, rec: &Recording, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        if let Some(edit) = self.ops.edit.as_ref().filter(|e| e.id == rec.id) {
            return self.editor(edit, cx);
        }
        // El prompt: qué se le pide al modelo, para verlo, cambiarlo y resumir con él.
        if let Some((editor, _)) = self.ops.prompt_editor.as_ref() {
            return div().pt(px(8.)).child(editor.clone()).into_any_element();
        }
        if let Some(run) = self.ops.running(&rec.id, Job::Summarize) {
            return streaming(run);
        }
        let writable = self.paths().is_some();
        if detail.sections.is_empty() {
            let busy = self.ops.jobs.contains_key(&rec.id) || pipeline::busy(rec.status);
            let silent = detail.has_transcript && detail.blocks.is_empty();
            let (title, hint) = if rec.status == atic_core::RecordingStatus::Summarizing {
                (t("pill.meetings.pill.summarizing"), t("pill.meetings.actions.streamHint"))
            } else if silent {
                (t("pill.meetings.actions.nothingToSummarize"), t("pill.meetings.actions.nobodyHeard"))
            } else if detail.has_transcript && writable && !busy {
                (t("pill.meetings.actions.noSummaryYet"), t("pill.meetings.actions.chooseHow"))
            } else if detail.has_transcript {
                (t("pill.meetings.actions.noSummaryYet"), t("pill.meetings.actions.waitForIt"))
            } else {
                (t("pill.meetings.actions.noSummary"), t("pill.meetings.actions.transcribeFirst"))
            };
            let can_generate = detail.has_transcript && writable && !busy && !silent;
            // El estado vacío de M3; si se puede resumir, la plantilla y «Generar» son su
            // acción (el único botón lleno de la vista).
            let mut empty = super::empty_state("summary-empty", "icons/sparkles.svg", title.into(), hint.into());
            if can_generate {
                let id = rec.id.clone();
                empty = empty.action(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        // El estado vacío centra su texto: el menú de plantillas no.
                        .text_left()
                        .child(self.template_picker(Menu::Template, cx))
                        .child(primary_pill("summary-generate", "icons/sparkles.svg", t("page.summary.generate"), crate::keymap::hint("Ctrl+Enter"), cx.listener(
                            move |v, _: &ClickEvent, _, cx| v.start_summarize(id.clone(), cx),
                        ))),
                );
            }
            return div()
                .flex_1()
                .py(px(24.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(empty)
                .into_any_element();
        }

        let mut column = div().flex().flex_col().gap(px(10.));
        // Arriba: de qué es el resumen y lo que se hace con él.
        let mut bar = div().flex().items_center().gap(px(2.)).child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .type_style(type_scale::BODY_SMALL)
                .text_color(hsla(MUTED))
                .child(detail.summary_meta.clone().unwrap_or_default()),
        );
        if writable {
            bar = bar
                .child(super::icon_button("summary-edit", "icons/pencil.svg", t("page.meetings.edit"), false, cx.listener(
                    |v, _: &ClickEvent, window, cx| v.begin_edit(window, cx),
                )))
                .child(super::icon_button("summary-copy", "icons/copy.svg", crate::keymap::hint(t("pill.meetings.actions.copyTip")), false, cx.listener(
                    |v, _: &ClickEvent, window, cx| v.copy_summary(window, cx),
                )))
                .child(super::icon_button(
                    "summary-mail",
                    "icons/mail.svg",
                    t("pill.meetings.actions.sendMail"),
                    self.ops.mail.as_ref().is_some_and(|m| m.id == rec.id),
                    cx.listener(|v, _: &ClickEvent, window, cx| v.open_mail(window, cx)),
                ))
                .child(self.regenerate_button(cx));
        } else {
            bar = bar.child(super::icon_button("summary-copy", "icons/copy.svg", crate::keymap::hint(t("pill.meetings.actions.copyTip")), false, cx.listener(
                |v, _: &ClickEvent, window, cx| v.copy_summary(window, cx),
            )));
        }
        column = column.child(bar);
        if let Some(mail) = self.ops.mail.as_ref().filter(|m| m.id == rec.id) {
            column = column.child(self.mail_card(mail, rec, detail, cx));
        }
        if let Some(subject) = &detail.subject {
            column = column.child(
                div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(tf("pill.meetings.actions.subject", &[("subject", &subject)])),
            );
        }
        // Las primeras tarjetas entran escalonadas al cambiar de reunión (ver `swap`).
        let mut tail = super::fade::Tail::still();
        for (ix, section) in detail.sections.iter().enumerate() {
            let lead = ix == 0 && section.kind == Kind::Summary;
            column = column.child(self.enter_block(ix, section_card(section, lead, false, &mut tail)));
        }
        column.into_any_element()
    }

    fn template_picker(&self, menu: Menu, cx: &mut Context<Self>) -> AnyElement {
        let open = self.ops.menu == Some(menu);
        if crate::theme::styled().is_some() {
            let chip = gpui_m3::Chip::new("summary-template", self.ops.choice_label())
                .open(open)
                .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.toggle_menu(menu, cx)));
            let mut wrap = div().relative().child(chip);
            if open {
                wrap = wrap.children(self.menu_panel(Menu::Template, 300., true, cx));
            }
            return wrap.into_any_element();
        }
        let button = div()
            .id("summary-template")
            .h(px(28.))
            .pl(px(12.))
            .pr(px(9.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(14.))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.toggle_menu(menu, cx)))
            .child(self.ops.choice_label())
            .child(svg().path("icons/chevron-down.svg").size(px(12.)).text_color(hsla(MUTED)))
            .hover_bg("summary-template-fx", hsla(ITEM), hsla(SURFACE_ON))
            .lit(open);
        let mut wrap = div().relative().child(button);
        if open {
            // Bajo el selector, a la izquierda: elegir solo elige.
            wrap = wrap.children(self.menu_panel(Menu::Template, 300., true, cx));
        }
        wrap.into_any_element()
    }

    fn regenerate_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.ops.menu == Some(Menu::Regenerate);
        let mut wrap = div().relative().child(super::icon_button(
            "summary-regenerate",
            "icons/rotate-cw.svg",
            t("pill.meetings.actions.regenerate"),
            open,
            cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_menu(Menu::Regenerate, cx)),
        ));
        if open {
            // A la derecha: elegir ya genera de nuevo.
            wrap = wrap.children(self.menu_panel(Menu::Regenerate, 300., false, cx));
        }
        wrap.into_any_element()
    }

    fn mail_card(&self, mail: &Mail, rec: &Recording, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let subject = detail
            .subject
            .clone()
            .unwrap_or_else(|| tf("pill.meetings.pipeline.followupSubject", &[("title", &rec.title)]));
        div()
            .p(px(14.))
            .rounded(px(super::card_radius()))
            .bg(hsla(ITEM))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .key_context(FIELD_CONTEXT)
                    .on_action(cx.listener(|v, _: &FieldConfirm, _, cx| v.send_mail(cx)))
                    .on_action(cx.listener(|v, _: &FieldCancel, window, cx| v.close_mail(window, cx)))
                    .on_action(cx.listener(|_, _: &Swallow, _, _| {}))
                    .h(px(34.))
                    .px(px(12.))
                    .rounded(gpui_m3::theme::corner::S)
                    // Expressive: un escalón sobre la tarjeta (`FIELD` ahí es su mismo tono).
                    .bg(crate::theme::expressive().map_or_else(|| hsla(FIELD), |t| t.control2))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .type_style(type_scale::BODY_MEDIUM)
                    .child(div().flex_none().text_color(hsla(MUTED)).child(t("pill.meetings.actions.mailTo")))
                    .child(mail.input.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(if mail.error.is_some() { hsla(0xf0a497) } else { hsla(MUTED) })
                            .child(mail.error.clone().unwrap_or_else(|| tf("pill.meetings.actions.subject", &[("subject", &subject)]))),
                    )
                    .child(ghost_pill("mail-cancel", t("pill.settings.cancel"), cx.listener(
                        |v, _: &ClickEvent, window, cx| v.close_mail(window, cx),
                    )))
                    .child(if mail.sending {
                        busy_pill(t("pill.meetings.actions.sending")).into_any_element()
                    } else {
                        primary_pill("mail-send", "icons/mail.svg", t("pill.meetings.actions.send"), "Enter", cx.listener(
                            |v, _: &ClickEvent, _, cx| v.send_mail(cx),
                        ))
                        .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn editor(&self, edit: &Edit, cx: &mut Context<Self>) -> AnyElement {
        div()
            .key_context(EDITOR_CONTEXT)
            .on_action(cx.listener(|v, _: &EditorSave, window, cx| v.save_edit(window, cx)))
            .on_action(cx.listener(|v, _: &EditorCancel, window, cx| v.cancel_edit(window, cx)))
            .on_action(cx.listener(|_, _: &Swallow, _, _| {}))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .h(px(440.))
                    .p(px(16.))
                    .rounded(px(super::card_radius()))
                    .bg(hsla(ITEM))
                    .text_size(px(14.))
                    .line_height(px(22.))
                    .child(edit.area.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(hsla(MUTED))
                            .child(crate::keymap::hint(t("pill.meetings.actions.markdownHint"))),
                    )
                    .child(ghost_pill("edit-cancel", t("pill.settings.cancel"), cx.listener(
                        |v, _: &ClickEvent, window, cx| v.cancel_edit(window, cx),
                    )))
                    .child(primary_pill("edit-save", "icons/check.svg", t("page.common.save"), crate::keymap::hint("Ctrl+Enter"), cx.listener(
                        |v, _: &ClickEvent, window, cx| v.save_edit(window, cx),
                    ))),
            )
            .into_any_element()
    }
}

/// El resumen mientras llega: lo escrito hasta ahora, lo último entrando con su
/// fundido (ver `fade`), la forma de la última sección cambiada y en qué va.
fn streaming(run: &Running) -> AnyElement {
    let status = run.stage.map(|s| s.label()).unwrap_or_else(|| {
        if run.draft.is_empty() { t("pill.meetings.recorder.preparing").into() } else { t("pill.activity.writing").into() }
    });
    if run.sections.is_empty() {
        // Expressive: el indicador de carga de M3 (una forma que gira y cambia).
        if crate::theme::styled().is_some() {
            return div()
                .flex_1()
                .py(px(48.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(div().pb(px(8.)).child(gpui_m3::LoadingIndicator::new().size(px(56.)).contained(true)))
                .child(div().type_style(type_scale::TITLE_MEDIUM).child(t("pill.meetings.pill.summarizing")))
                .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(status))
                .into_any_element();
        }
        return div()
            .flex_1()
            .py(px(48.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(pulse_dot(super::AMBER))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(t("pill.meetings.pill.summarizing"))),
            )
            .child(div().text_size(px(13.)).text_color(hsla(MUTED)).child(status))
            .into_any_element();
    }
    let last = run.sections.len() - 1;
    let mut column = div().flex().flex_col().gap(px(10.));
    let mut tail = super::fade::Tail::new(run.arrivals.chunks(Instant::now()));
    for (ix, section) in run.sections.iter().enumerate() {
        let lead = ix == 0 && section.kind == Kind::Summary;
        column = column.child(section_card(section, lead, ix == last, &mut tail));
    }
    column
        .child(div().pt(px(2.)).type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(status))
        .into_any_element()
}

/// El punto que late mientras algo trabaja (transcribir puede tardar
/// minutos). A 15 cuadros por segundo y no a los de la pantalla: cada cuadro
/// vuelve a armar la ventana entera, con la transcripción.
pub(super) fn pulse_dot(color: u32) -> impl IntoElement {
    PulseDot { color }
}

#[derive(IntoElement)]
struct PulseDot {
    color: u32,
}

impl RenderOnce for PulseDot {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = gpui_m3::motion::continuous_at(15., window, cx);
        // De 0.3 a 1 y de vuelta, en 1,1 s.
        let wave = 0.5 - 0.5 * ((t / 1.1).fract() * std::f32::consts::TAU).cos();
        div().size(px(7.)).flex_none().rounded_full().bg(hsla(self.color)).opacity(0.3 + 0.7 * wave)
    }
}

/// La superficie de un aviso sobre la lista. Crece si el texto ocupa dos líneas.
fn toast_card(id: &'static str, cx: &App) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .w_full()
        .min_h(px(44.))
        .pl(px(14.))
        .pr(px(7.))
        .py(px(8.))
        // Dentro del panel de la lista (radio 20, margen 8).
        .rounded(px(12.))
        // Expressive: flota sobre la lista; un escalón de superficie más y la sombra de
        // nivel 3 (la de un snackbar) que lo refuerza.
        .map(|el| match crate::theme::expressive() {
            Some(_) => {
                let s = gpui_m3::Theme::of(cx);
                el.bg(s.surface_container_high).shadow(gpui_m3::Elevation::Level3.shadow(s))
            }
            None => el.bg(hsla(TOAST)),
        })
        .occlude()
        .flex()
        .items_center()
        .gap(px(10.))
        .type_style(type_scale::BODY_MEDIUM)
}

/// El aviso aparece subiendo un poco; con movimiento reducido, ya está.
fn toast_in(card: gpui::Stateful<gpui::Div>, id: gpui::ElementId, cx: &App) -> AnyElement {
    if gpui_m3::MotionSettings::get(cx).reduced {
        return card.into_any_element();
    }
    card.with_animation(
        id,
        Animation::new(Duration::from_millis(180)).with_easing(gpui::ease_out_quint()),
        |el, t| el.opacity(t).top(px(6. * (1. - t))),
    )
    .into_any_element()
}

/// La barrita de «Deshacer», que se vacía en `UNDO_TTL`. A 12 cuadros por
/// segundo; detenida (el cursor encima) no pide ninguno.
#[derive(IntoElement)]
struct Countdown {
    /// Lo que quedaba en `since`.
    left: Duration,
    /// `None`: detenida.
    since: Option<Instant>,
}

impl RenderOnce for Countdown {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let remaining = self.since.map_or(self.left, |since| self.left.saturating_sub(since.elapsed()));
        let left = (remaining.as_secs_f32() / UNDO_TTL.as_secs_f32()).min(1.0);
        if self.since.is_some() && left > 0.0 {
            gpui_m3::motion::continuous_at(12., window, cx);
        }
        div().h_full().rounded_full().bg(hsla(TEXT).opacity(0.32)).w(gpui::relative(left))
    }
}

/// La píldora de la que espera su turno para transcribirse: quieta, sin
/// indicador que gire.
fn queued_pill() -> AnyElement {
    div()
        .h(px(28.))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(hsla(ITEM))
        .type_style(type_scale::LABEL_MEDIUM)
        .text_color(hsla(MUTED))
        .child(t("pill.meetings.queue.waiting"))
        .into_any_element()
}

fn progress_pill(run: &Running) -> AnyElement {
    let (label, value) = match run.job {
        Job::Transcribe if run.progress > 0.0 => (
            tf("pill.meetings.actions.transcribingPct", &[("pct", &((run.progress * 100.0).round() as i32))]),
            Some(run.progress),
        ),
        Job::Transcribe => (t("pill.meetings.pill.transcribing").to_string(), None),
        Job::Summarize => (t("pill.meetings.pill.summarizing").to_string(), None),
    };
    let mut pill = div()
        .h(px(28.))
        .px(px(12.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded_full()
        .bg(hsla(ITEM))
        .type_style(type_scale::LABEL_MEDIUM)
        .text_color(hsla(MUTED))
        .child(if crate::theme::styled().is_some() {
            gpui_m3::LoadingIndicator::new().size(px(18.)).into_any_element()
        } else {
            pulse_dot(super::AMBER).into_any_element()
        })
        .child(label);
    if let (Some(value), true) = (value, crate::theme::styled().is_some()) {
        // Con estilo, el progreso ondulado de M3, quieto (`still`): la onda no anima sola y
        // solo se mueve el relleno cuando cambia el valor, sin cuadros continuos.
        pill = pill.child(div().w(px(56.)).child(gpui_m3::WavyProgress::new("job-progress", Some(value)).still(true)));
    } else if let Some(value) = value {
        // La barra va con puntas redondas en ambos lados: con el relleno
        // más ancho que alto nunca queda una esquina cuadrada.
        let fill = (56.0 * value.clamp(0.0, 1.0)).max(4.0);
        pill = pill.child(
            div()
                .w(px(56.))
                .h(px(4.))
                .rounded_full()
                .bg(hsla(0x3a3a37))
                .child(div().w(px(fill)).h_full().rounded_full().bg(hsla(super::AMBER))),
        );
    }
    pill.into_any_element()
}

/// Qué tal es un modelo de resumen, en una frase (clave de i18n). Solo los
/// que conocemos; otro va sin nada.
fn model_trait(backend: &str, model: &str) -> Option<&'static str> {
    let m = model.to_ascii_lowercase();
    // El orden importa: «gpt-oss-120b» contiene «20b» y «gpt-4.1-mini», «gpt-4».
    if backend == "ollama" {
        Some("pill.prompts.traitLocal")
    } else if m.contains("opus") {
        Some("pill.prompts.traitBest")
    } else if m.contains("qwen") {
        Some("pill.prompts.traitAdvanced")
    } else if m.contains("haiku") || m.contains("mini") || m.contains("-20b") {
        Some("pill.prompts.traitFast")
    } else if m.contains("sonnet") || m.contains("gpt-4") || m.contains("120b") || m.contains("minimax") {
        Some("pill.prompts.traitBalanced")
    } else {
        None
    }
}

fn template_item_id(template: SummaryTemplate, run: bool) -> &'static str {
    match (template, run) {
        (SummaryTemplate::SummaryKeyPoints, false) => "pick-key-points",
        (SummaryTemplate::ExecutiveMinutes, false) => "pick-minutes",
        (SummaryTemplate::ActionItems, false) => "pick-actions",
        (SummaryTemplate::FollowupEmail, false) => "pick-email",
        (SummaryTemplate::SummaryKeyPoints, true) => "regen-key-points",
        (SummaryTemplate::ExecutiveMinutes, true) => "regen-minutes",
        (SummaryTemplate::ActionItems, true) => "regen-actions",
        (SummaryTemplate::FollowupEmail, true) => "regen-email",
    }
}

/// Lleva la guía de Groq al paso `to` (`None` la cierra).
fn guide_to(to: Option<usize>, cx: &mut Context<MeetingsView>) -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
    Box::new(cx.listener(move |v, _: &ClickEvent, _, cx| {
        v.ops.groq_guide = to;
        cx.notify();
    }))
}

fn primary_pill(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    // El atajo, en el globito (vacío: sin globito).
    keys: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    // Con estilo, el botón relleno de gpui-m3: su forma se aprieta al presionarlo.
    if crate::theme::styled().is_some() {
        return gpui_m3::Button::new(id, label)
            .filled()
            .icon(icon)
            .size(gpui_m3::ButtonSize::Small)
            .when(!keys.is_empty(), |el| el.tooltip(keys))
            .on_click(on_click)
            .into_any_element();
    }
    div()
        .id(id)
        .when(!keys.is_empty(), |el| el.tooltip(hover::tip(keys)))
        .h(px(28.))
        .pl(px(11.))
        .pr(px(13.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .rounded(px(14.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(hsla(INK))
        .cursor_pointer()
        .on_click(on_click)
        .child(svg().path(icon).size(px(13.)).text_color(hsla(INK)))
        .child(label)
        .hover_bg(id, hsla(PRIMARY), hsla(PRIMARY_HOVER))
        .into_any_element()
}

fn ghost_pill(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if crate::theme::styled().is_some() {
        return gpui_m3::Button::new(id, label)
            .outlined()
            .size(gpui_m3::ButtonSize::Small)
            .on_click(on_click)
            .into_any_element();
    }
    div()
        .id(id)
        .h(px(28.))
        .px(px(13.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(14.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
        .hover_bg(id, hsla(TEXT).opacity(0.0), hsla(TEXT).opacity(0.08))
        .into_any_element()
}

fn busy_pill(label: &'static str) -> impl IntoElement {
    div()
        .h(px(28.))
        .px(px(13.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .rounded_full()
        .bg(hsla(SURFACE_ON))
        .type_style(type_scale::LABEL_MEDIUM)
        .text_color(hsla(MUTED))
        .child(if crate::theme::styled().is_some() {
            gpui_m3::LoadingIndicator::new().size(px(18.)).into_any_element()
        } else {
            pulse_dot(super::AMBER).into_any_element()
        })
        .child(label)
}

pub(super) fn link_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if crate::theme::styled().is_some() {
        return gpui_m3::Button::new(id, label)
            .text()
            .size(gpui_m3::ButtonSize::Tiny)
            .on_click(on_click)
            .into_any_element();
    }
    div()
        .id(id)
        .flex_none()
        .h(px(24.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(12.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(hsla(TEXT))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
        .hover_bg(id, hsla(TEXT).opacity(0.06), hsla(TEXT).opacity(0.14))
        .into_any_element()
}

/// Una fila de menú: ícono (o su hueco, para alinear), texto y, a la
/// derecha, un detalle tenue (la extensión o el atajo). `lit`: la marcada
/// con el teclado.
fn menu_item(
    id: SharedString,
    icon: Option<&'static str>,
    label: SharedString,
    detail: Option<SharedString>,
    lit: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    // Con estilo, la fila de menú de gpui-m3; el hover sigue moviendo el cursor
    // del teclado, así que va en una capa alrededor.
    if crate::theme::styled().is_some() {
        let item = gpui_m3::MenuItem::new(id.clone(), label).highlighted(lit).on_click(on_click);
        let item = match icon {
            Some("") => item.leading(div().size(px(16.)).flex_none()),
            Some(icon) => item.icon(icon),
            None => item,
        };
        let item = match detail {
            Some(detail) => item.shortcut(detail),
            None => item,
        };
        return div()
            .id(gpui::ElementId::Name(format!("{id}-hover").into()))
            .on_hover(on_hover)
            .child(item)
            .into_any_element();
    }
    div()
        .id(id.clone())
        .h(px(32.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(10.))
        .text_size(px(13.))
        .text_color(hsla(TEXT))
        .cursor_pointer()
        .on_click(on_click)
        .on_hover(on_hover)
        .when_some(icon, |el, icon| {
            el.child(if icon.is_empty() {
                div().size(px(14.)).flex_none().into_any_element()
            } else {
                svg().path(icon).size(px(14.)).flex_none().text_color(hsla(MUTED)).into_any_element()
            })
        })
        .child(div().flex_1().min_w_0().truncate().child(label))
        .when_some(detail, |el, detail| {
            el.child(div().flex_none().text_size(px(12.)).text_color(hsla(FAINT)).child(detail))
        })
        .hover_bg(id, hsla(MENU), hsla(MENU_HOVER))
        .lit(lit)
        .into_any_element()
}

/// Si la transcripción guardada de `id` es «Sin voz», leyéndola solo si
/// cambió desde la última vez.
fn silent_on_disk(
    paths: &Paths,
    id: &str,
    seen: &std::sync::Mutex<HashMap<String, (std::time::SystemTime, bool)>>,
) -> bool {
    let path = paths.transcript_path(id);
    let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
        return false;
    };
    if let Some(&(at, silent)) = seen.lock().ok().as_ref().and_then(|s| s.get(id)) {
        if at == modified {
            return silent;
        }
    }
    let silent = Transcript::load(&path).ok().flatten().is_some_and(|t| pipeline::is_silent(&t));
    if let Ok(mut seen) = seen.lock() {
        seen.insert(id.to_string(), (modified, silent));
    }
    silent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_modelo_dice_lo_suyo() {
        assert_eq!(model_trait("groq", "openai/gpt-oss-120b"), Some("pill.prompts.traitBalanced"));
        assert_eq!(model_trait("groq", "openai/gpt-oss-20b"), Some("pill.prompts.traitFast"));
        assert_eq!(model_trait("groq", "qwen/qwen3.8-27b"), Some("pill.prompts.traitAdvanced"));
        assert_eq!(model_trait("openai", "gpt-4.1-mini"), Some("pill.prompts.traitFast"));
        assert_eq!(model_trait("openai", "gpt-4.1"), Some("pill.prompts.traitBalanced"));
        assert_eq!(model_trait("claude", "claude-opus-4-8"), Some("pill.prompts.traitBest"));
        assert_eq!(model_trait("ollama", "llama3.2"), Some("pill.prompts.traitLocal"));
    }

    #[test]
    fn el_respaldo_no_pisa_archivos() {
        let dir = std::env::temp_dir().join(format!("meetings-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("acta.pdf");
        assert_eq!(unique_path(&first), first);
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(unique_path(&first), dir.join("acta (2).pdf"));
        std::fs::write(dir.join("acta (2).pdf"), b"x").unwrap();
        assert_eq!(unique_path(&first), dir.join("acta (3).pdf"));
        std::fs::remove_dir_all(dir).ok();
    }
}

