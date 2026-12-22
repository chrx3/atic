//! La ventana de Reuniones: las grabaciones de Atic, con su resumen y su
//! transcripción. Es una ventana normal (como el Espacio), no el notch: es para
//! leer con calma.
//!
//! Primera etapa: solo lectura de los datos de Atic (ver `data`). Grabar,
//! transcribir, resumir, el reproductor y la edición vienen después.

pub(crate) mod data;
/// Las reuniones como las importa Flip (resumen por secciones y tareas).
pub(crate) mod digest;
mod actions;
pub(crate) mod export;
pub(crate) mod pipeline;
pub(crate) mod settings;
mod player;
pub(crate) use player::in_use as track_playing;
mod player_view;
mod savings;
mod stretch;
mod find;
mod query;
mod chip_menu;
mod groq_guide;
mod speakers;
pub(crate) mod chime;
mod live;
mod motion;
mod fade;
mod swap;
mod recorder;
mod mic_picker;
mod detect;
mod pill;
mod notch;

pub use recorder::{stopwatch, studio, Stage, Studio};
pub use pill::{meet_tool_hint, peek_height, Ink};
pub use notch::{bind_keys as bind_notch_keys, MeetingsNotch, MeetingsNotchEvent};
pub(crate) use pill::{body_m3, body_with, peek_height_m3, OpenMeeting};
pub(crate) use pill::{actions_row, button, head_row};

/// El rojo de grabar: el punto del tab y el de la ventana.
pub const RECORD_RED: u32 = RED;
/// El orden de la lista y sus grupos.
mod order;
mod multi;
mod picks;
mod row_peek;
pub(crate) mod search;
mod sort_menu;
mod import;
pub(crate) mod summary;
pub(crate) mod text;

use atic_core::{Recording, RecordingStatus};
use chrono::{Local, NaiveDate};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use gpui::{
    actions, div, point, prelude::*, px, size, svg, App, Bounds, ClickEvent, Context, ElementId,
    FocusHandle, FontWeight, Hsla, KeyBinding, ScrollHandle, SharedString, Window,
    WindowHandle,
};

use crate::hover::HoverExt;
use crate::i18n::{t, tf};
use crate::kit::chrome;
use data::Source;
use summary::{Block as SummaryBlock, Kind, Section};
use text::Block;

actions!(meetings, [SelectPrev, SelectNext, ShowSummary, ShowTranscript, FocusNext, FocusPrev, LeaveControl, Reload]);

const KEY_CONTEXT: &str = "Meetings";

/// La guía de primera vez de Reuniones (`coach.rs`).
static GUIDE: crate::coach::Guide = crate::coach::Guide {
    id: "meetings",
    marks: &[
        crate::coach::Mark { anchor: "meetings.record", title: "pill.coach.meetings.record.title", body: "pill.coach.meetings.record.body" },
        crate::coach::Mark { anchor: "meetings.list", title: "pill.coach.meetings.list.title", body: "pill.coach.meetings.list.body" },
        crate::coach::Mark { anchor: "meetings.detail", title: "pill.coach.meetings.detail.title", body: "pill.coach.meetings.detail.body" },
        crate::coach::Mark { anchor: "meetings.settings", title: "pill.coach.meetings.settings.title", body: "pill.coach.meetings.settings.body" },
    ],
};

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-1"), ShowSummary, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-2"), ShowTranscript, context),
        // Tab recorre los controles; Esc devuelve el teclado a la lista.
        KeyBinding::new("tab", FocusNext, context),
        KeyBinding::new("shift-tab", FocusPrev, context),
        KeyBinding::new("escape", LeaveControl, context),
        KeyBinding::new("f5", Reload, context),
    ]);
    recorder::bind_keys(cx);
    actions::bind_keys(cx);
    player_view::bind_keys(cx);
    settings::bind_keys(cx);
    search::bind_keys(cx);
    sort_menu::bind_keys(cx);
    multi::bind_keys(cx);
}

// Medidas y colores: los del Mando (ver `space/mando.rs`), planos y sin bordes.
const TOP_H: f32 = 48.0;
const GUTTER: f32 = 16.0;
const LIST_W: f32 = 320.0;
const R_PANEL: f32 = 20.0;
const R_CARD: f32 = 16.0;
const R_ITEM: f32 = 14.0;
/// El alto de una fila de la lista: con o sin cursor, con o sin búsqueda.
const ROW_H: f32 = 58.0;
/// El pie de la lista, donde va el botón de grabar.
const FOOT_H: f32 = 72.0;
/// La casilla de elegir y lo que le hace sitio al texto de la fila.
const PICK_BOX: f32 = 18.0;
const PICK_LEAD: f32 = PICK_BOX + 8.0;
/// El ancho de lectura del resumen y la transcripción, alineados con el título.
const READ_W: f32 = 760.0;

/// El teclado está en un botón u otro control al que se llega con Tab (no en
/// la lista, un campo de texto ni un menú).
fn on_control(window: &Window, cx: &App) -> bool {
    window.focused(cx).is_some_and(|focus| focus.tab_stop)
}

// Los colores son los del tema (`theme`): cambian con él.
use crate::theme::{AMBER, BODY, FAINT, GREEN, INK, ITEM, MUTED, SURFACE, SURFACE_HOVER, SURFACE_ON, TEXT};
const BLUE: u32 = 0x7fa8f0;
const RED: u32 = 0xe5705f;
const LILAC: u32 = 0xc4a3f0;

fn hsla(color: u32) -> Hsla {
    crate::theme::hsla(color)
}

/// El radio de la lista y el detalle: en Expressive, el grande de sus paneles.
fn panel_radius() -> f32 {
    match crate::theme::styled() {
        // Atic: los paneles van pegados al borde y rectos, como Atic Code en ese estilo; uno
        // redondeado no calza con la esquina de 8 px de Windows.
        None => 0.,
        Some(t) if t.style == crate::code::style::Style::Expressive || crate::theme::own_corner().is_some() => t.r_pane,
        Some(_) => R_PANEL,
    }
}

/// La separación de los paneles al borde de la ventana: con esquina propia, la de Atic Code
/// (así su radio calza con la esquina); en Atic, ninguna.
fn gutter() -> f32 {
    match crate::theme::styled() {
        None => 0.,
        Some(_) if crate::theme::own_corner_inset() > 0. => crate::theme::own_corner_inset(),
        Some(_) => GUTTER,
    }
}

/// El radio de una fila elegida (o con el cursor) de la lista: el del panel menos el margen
/// de la lista (8 px), para que las esquinas sean concéntricas.
fn row_radius() -> f32 {
    (panel_radius() - 8.).max(f32::from(gpui_m3::theme::corner::M))
}

/// El radio de las tarjetas dentro del detalle (resumen, correo, edición). En Expressive,
/// el LI de la escala de M3 (el del panel menos 4, 24, no estaba en ella).
fn card_radius() -> f32 {
    crate::theme::expressive().map_or(R_CARD, |_| f32::from(gpui_m3::theme::corner::LI))
}

/// Un botón redondo de ícono: el de gpui-m3 con estilo (se vuelve squircle al
/// encenderse), el de siempre en «Atic».
pub(super) fn icon_button(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    icon_button_in(id, icon, tip, active, MUTED, on_click)
}

/// Como `icon_button`, con el ícono más tenue en «Atic»: cerrar un aviso.
pub(super) fn close_button(
    id: &'static str,
    tip: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    icon_button_in(id, "icons/x.svg", tip, false, FAINT, on_click)
}

fn icon_button_in(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    active: bool,
    faint: u32,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    if crate::theme::styled().is_some() {
        return gpui_m3::IconButton::new(id, icon)
            // Se apreta en 40 px sin verse más grande.
            .target(px(40.))
            .when(active, |el| el.selected(true))
            .when(!tip.is_empty(), |el| el.tooltip(tip))
            .on_click(on_click)
            .into_any_element();
    }
    crate::hover::round_button(id, icon, tip, active, hsla(TEXT), hsla(faint), on_click).into_any_element()
}

/// Los ajustes de Reuniones, para la sección de la ventana de Ajustes.
/// `None` si no se encuentra la carpeta de datos de Atic.
pub fn settings_pane(cx: &mut App) -> Option<gpui::AnyView> {
    let paths = data::Paths::resolve().ok()?;
    Some(cx.new(|cx| settings::SettingsView::new_embedded(paths, cx)).into())
}

/// Muestra la ventana de Reuniones; la abre si no está.
pub fn show(cx: &mut App) {
    let existing = cx.windows().into_iter().find_map(|w| w.downcast::<MeetingsView>());
    if let Some(handle) = existing {
        let alive = handle
            .update(cx, |view, window, cx| {
                // En macOS, `activate_window` con la app inactiva traba a GPUI: ahí
                // alcanza con `bring_to_front`.
                if crate::win::FOCUS_ON_OPEN {
                    window.activate_window();
                }
                crate::win::bring_to_front(window);
                view.reload(cx);
            })
            .is_ok();
        if alive {
            return;
        }
    }
    match open_window(cx) {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
        }
        Err(error) => eprintln!("reuniones: no se pudo abrir la ventana: {error}"),
    }
}

/// Una reunión grabada en el celular, ya en `folder` (su audio y su
/// transcripción llegan aparte, con el mismo `id` en `meta`): el audio entra a
/// Reuniones como una grabación más, con su título y su hora, y la
/// transcripción del celular queda a su lado (`celular.md`). Se puede llamar
/// con cada archivo que llega: importa una sola vez. Devuelve el título si la
/// importó ahora; `Ok(None)` si falta el audio o ya estaba.
pub(crate) fn import_phone_meeting(meta: Option<&str>, folder: &std::path::Path, received: &std::path::Path) -> Result<Option<String>, String> {
    let meta: serde_json::Value = meta.and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
    let Some(phone_id) = meta.get("id").and_then(|v| v.as_str()).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let paths = data::Paths::resolve().map_err(|e| tf("pill.meetings.noAtic", &[("error", &e)]))?;
    let index_path = paths.recordings_dir().with_file_name("phone-meetings.json");
    let mut index: std::collections::HashMap<String, String> =
        std::fs::read(&index_path).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_default();
    let files: Vec<std::path::PathBuf> = std::fs::read_dir(folder).map_err(|e| e.to_string())?.flatten().map(|f| f.path()).collect();
    let mut imported = None;
    if !index.contains_key(phone_id) {
        // El que acaba de llegar primero: dos reuniones con el mismo título en
        // el mismo minuto comparten carpeta.
        let Some(audio) = std::iter::once(received).chain(files.iter().map(|p| p.as_path())).find(|path| import::is_audio(path)) else {
            return Ok(None);
        };
        let title = meta.get("title").and_then(|v| v.as_str()).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let started = meta
            .get("startedAt")
            .and_then(|v| v.as_i64())
            .and_then(chrono::DateTime::from_timestamp_millis)
            .unwrap_or_else(|| import::started_at(audio));
        let db = paths.db().map_err(|e| tf("pill.meetings.import.dbFailed", &[("error", &e)]))?;
        let rec = import::import_as(audio, &paths.recordings_dir(), &db, title, started)?;
        index.insert(phone_id.to_string(), rec.id.clone());
        let raw = serde_json::to_vec_pretty(&index).map_err(|e| e.to_string())?;
        atic_core::write_atomic(&index_path, &raw).map_err(|e| e.to_string())?;
        imported = Some(rec.title);
    }
    // La transcripción del celular, al lado del audio (llegue antes o después).
    let dir = paths.recording_dir(&index[phone_id]);
    let is_md = |p: &&std::path::Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if let Some(md) = std::iter::once(received).chain(files.iter().map(|p| p.as_path())).find(is_md) {
        if dir.is_dir() {
            let _ = std::fs::copy(md, dir.join("celular.md"));
        }
    }
    Ok(imported)
}

/// Si `path` es un audio que Reuniones sabe importar.
pub(crate) fn is_audio_name(path: &std::path::Path) -> bool {
    import::is_audio(path)
}

/// Si la ventana está abierta, relee la lista: llegaron reuniones de otro equipo.
pub(crate) fn reload_if_open(cx: &mut App) {
    if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<MeetingsView>()) {
        let _ = handle.update(cx, |view, _, cx| view.reload_in_place(cx));
    }
}

/// ¿Se está importando un audio? (Para que el ahorro de espacio espere.)
pub(crate) fn importing(cx: &mut App) -> bool {
    import::jobs(cx).read(cx).busy()
}

/// Muestra la ventana con esa reunión elegida.
pub fn show_meeting(id: String, cx: &mut App) {
    show(cx);
    let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<MeetingsView>()) else {
        return;
    };
    let _ = handle.update(cx, |view, _, cx| {
        view.reload(cx);
        if let Some(ix) = view.items.iter().position(|r| r.id == id) {
            view.select(ix, cx);
            view.reveal_row(ix, false);
        }
    });
}

/// ¿Es un audio que Reuniones sabe transcribir?
pub fn is_audio_file(path: &std::path::Path) -> bool {
    import::is_audio(path)
}

/// Abre Reuniones (o la trae al frente) e importa estos audios, que se transcriben
/// según lo configurado.
pub fn import_audio(files: Vec<std::path::PathBuf>, cx: &mut App) {
    let existing = cx.windows().into_iter().find_map(|w| w.downcast::<MeetingsView>());
    let handle = match existing {
        Some(handle) => handle,
        None => match open_window(cx) {
            Ok(handle) => handle,
            Err(error) => {
                tracing::warn!(%error, "reuniones: no se pudo abrir para importar");
                return;
            }
        },
    };
    let _ = handle.update(cx, |view, window, cx| {
        crate::win::bring_to_front(window);
        view.import_files(files, cx);
    });
}

pub fn open_window(cx: &mut App) -> anyhow::Result<WindowHandle<MeetingsView>> {
    let options = gpui::WindowOptions {
        titlebar: Some(chrome::titlebar(t("pill.meetings.windowTitle"), TOP_H)),
        window_min_size: Some(size(px(760.), px(520.))),
        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1180.), px(780.)),
            cx,
        ))),
        focus: crate::win::FOCUS_ON_OPEN,
        show: true,
        kind: gpui::WindowKind::Normal,
        // Sin el tope de 30 fps de GPUI 0.3 para ventanas inactivas (ver main.rs).
        inactive_frame_interval: None,
        ..Default::default()
    };
    Ok(cx.open_window_sync(options, |window, cx| {
        chrome::setup(window);
        cx.new(|cx| MeetingsView::new(window, cx))
    })?)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Summary,
    Transcript,
}

/// Lo que se muestra de la reunión elegida, leído al elegirla.
struct Detail {
    id: String,
    blocks: Vec<Block>,
    has_transcript: bool,
    sections: Vec<Section>,
    summary_meta: Option<String>,
    subject: Option<String>,
    error: Option<String>,
}

pub struct MeetingsView {
    /// El material del sistema puesto detrás (`theme::sync_backdrop`).
    backdrop: Option<bool>,
    source: Option<Source>,
    items: Vec<Recording>,
    error: Option<String>,
    selected: Option<usize>,
    tab: Tab,
    detail: Option<Detail>,
    focus: FocusHandle,
    detail_scroll: ScrollHandle,
    /// La grabadora de la app (`recorder::Studio`), compartida con la pill.
    studio: gpui::Entity<recorder::Studio>,
    player: player_view::PlayerUi,
    ops: actions::Ops,
    /// Los ajustes abiertos en lugar de la lista y el detalle.
    settings: Option<(gpui::Entity<settings::SettingsView>, gpui::Subscription)>,
    /// El hover de las filas: acciones rápidas y vistazo (ver `row_peek`).
    row_peeks: row_peek::RowPeeks,
    /// Buscar en la transcripción (Ctrl+F) y renombrar hablantes.
    find: find::Find,
    speakers: speakers::Speakers,
    /// Buscar en la lista (Ctrl+K) e importar audio (ver `search`, `import`).
    search: search::Search,
    sort_menu: sort_menu::SortMenu,
    /// Las elegidas de la lista y su barra (ver `multi`).
    multi: multi::Multi,
    imports: import::Imports,
    /// Elegir y probar el micrófono (ver `mic_picker`).
    mic_picker: Option<mic_picker::MicPicker>,
    /// El ancho de la lista: sigue al de la ventana (ver `list_width`).
    list_w: f32,
    /// La ventana es angosta: las acciones de la cabecera bajan bajo el título.
    narrow: bool,
    /// `PILL_FPS=1`: cuántas veces por segundo se arma la ventana.
    meter: crate::meter::Meter,
    /// El cambio de reunión (fade through, ver `swap`), la reunión que sale mientras se
    /// desvanece y los segundos desde el cambio en este cuadro (`None`: quieto).
    swap: Option<swap::Swap>,
    ghost: Option<Ghost>,
    swap_t: Option<f32>,
    /// Los subtítulos de la grabación con lo que le llegó a cada línea (ver `fade`).
    caption_fades: fade::Lines,
    /// Hay un tick pendiente para terminar un fundido (ver `fade_tick`).
    fade_tick_pending: bool,
}

/// La reunión que sale al cambiar de reunión: se dibuja quieta y desvaneciéndose debajo
/// de la nueva (`swap`).
struct Ghost {
    detail: Detail,
    tab: Tab,
    title: String,
    meta: String,
    /// Dónde iba el scroll del cuerpo.
    scroll_y: f32,
}

/// La lista se angosta en ventanas chicas y se ensancha en las grandes.
fn list_width(window_w: f32) -> f32 {
    if window_w < 980. {
        280.
    } else if window_w >= 1320. {
        360.
    } else {
        LIST_W
    }
}

impl MeetingsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Al volver a la ventana se relee: Atic puede haber grabado o resumido
        // algo mientras tanto.
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.reload(cx);
            }
        })
        .detach();
        // Lo enfocado se fue de la pantalla (un botón que cumplió, un campo que
        // se cerró): sin esto los atajos quedaban mudos hasta un clic.
        cx.on_focus_lost(window, |view, window, cx| {
            view.player.dismiss_menu();
            let back = window.focus_lost_restore_target(cx).unwrap_or_else(|| view.focus.clone());
            window.focus(&back, cx);
        })
        .detach();
        let (source, error) = match Source::open() {
            Ok(source) => (Some(source), None),
            Err(error) => (None, Some(tf("pill.meetings.noAtic", &[("error", &error)]))),
        };
        let mut view = Self {
            backdrop: None,
            source,
            items: Vec::new(),
            error,
            selected: None,
            tab: Tab::Summary,
            detail: None,
            focus,
            detail_scroll: ScrollHandle::new(),
            studio: recorder::studio(cx),
            player: Default::default(),
            ops: Default::default(),
            settings: None,
            row_peeks: Default::default(),
            find: Default::default(),
            speakers: Default::default(),
            search: Default::default(),
            sort_menu: Default::default(),
            multi: Default::default(),
            imports: Default::default(),
            mic_picker: None,
            list_w: LIST_W,
            narrow: false,
            meter: crate::meter::Meter::new("reuniones"),
            swap: None,
            ghost: None,
            swap_t: None,
            caption_fades: Default::default(),
            fade_tick_pending: false,
        };
        view.install_recorder(window, cx);
        view.install_search(cx);
        view.search.sort = order::SortBy::from_config(&view.saved_sort());
        view.reload(cx);
        view.follow_savings(cx);
        view
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(source) = &self.source else {
            return;
        };
        let previous = self.selected.and_then(|ix| self.items.get(ix)).map(|r| r.id.clone());
        self.row_peeks.clear();
        match source.list() {
            Ok(mut items) => {
                // La eliminada a la espera de «Deshacer» no se ve.
                items.retain(|r| !self.ops.hides(&r.id));
                self.items = items;
                self.error = None;
            }
            Err(error) => self.error = Some(tf("pill.meetings.listFailed", &[("error", &error)])),
        }
        self.refresh_silent(cx);
        self.refresh_summary_ready();
        // Antes de elegir: la primera es la primera que se ve, en su orden.
        self.refresh_search(cx);
        let index = previous
            .and_then(|id| self.items.iter().position(|r| r.id == id))
            .or_else(|| self.visible_rows().first().copied())
            .or((!self.items.is_empty()).then_some(0));
        // Misma reunión: se relee sin mover la pestaña ni el scroll.
        let shown = self.detail.as_ref().map(|d| d.id.as_str());
        let keep_place = index.and_then(|ix| self.items.get(ix)).is_some_and(|r| Some(r.id.as_str()) == shown);
        self.load_detail(index, !keep_place);
        cx.notify();
    }

    /// El orden guardado; con los datos de prueba, el que pida la demo.
    fn saved_sort(&self) -> String {
        match self.source.as_ref().and_then(|s| s.paths()) {
            Some(paths) => atic_core::Config::load(&paths.config_path()).meetings_sort,
            None => data::demo_list().unwrap_or_default(),
        }
    }

    /// Lo excepcional de una reunión (ver `order::flag`). `silent`: ya se sabe
    /// que no se oyó nada.
    fn flag(&self, rec: &Recording, silent: bool) -> Option<order::Flag> {
        let demo_queued = self.source.as_ref().is_some_and(|s| s.paths().is_none()) && rec.id == data::DEMO_QUEUED;
        let queued = pipeline::queued(&rec.id) || demo_queued;
        order::flag(rec.status, queued, silent || self.ops.is_silent(&rec.id))
    }

    /// Dónde está hoy una reunión en la lista.
    fn index_of(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|r| r.id == id)
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.selected == Some(index) || index >= self.items.len() {
            return;
        }
        self.load_detail(Some(index), true);
        cx.notify();
    }

    fn load_detail(&mut self, index: Option<usize>, fresh: bool) {
        self.selected = index;
        let (Some(source), Some(rec)) = (&self.source, index.and_then(|ix| self.items.get(ix)))
        else {
            self.detail = None;
            return;
        };
        let mut error = None;
        let transcript = source.transcript(&rec.id).unwrap_or_else(|e| {
            error = Some(tf("pill.meetings.transcriptFailed", &[("error", &e)]));
            None
        });
        let summary = source.summary(&rec.id).unwrap_or_else(|e| {
            error = Some(tf("pill.meetings.summaryFailed", &[("error", &e)]));
            None
        });
        let sections = summary
            .as_ref()
            .map(|s| summary::parse(&s.body, t("page.summary.title")))
            .unwrap_or_default();
        // Otra reunión: la de antes queda para desvanecerse debajo (ver `swap`); si al final
        // no se anima, se suelta en el próximo dibujo.
        if let Some(old) = self.detail.take().filter(|d| d.id != rec.id) {
            let today = Local::now().date_naive();
            let (title, meta) = self
                .items
                .iter()
                .find(|r| r.id == old.id)
                .map(|r| (r.title.clone(), header_meta(r, today)))
                .unwrap_or_default();
            let scroll_y = f32::from(self.detail_scroll.offset().y);
            self.ghost = Some(Ghost { detail: old, tab: self.tab, title, meta, scroll_y });
        }
        if fresh {
            self.search.forget_aim();
            self.player.dismiss_menu();
            self.tab = if sections.is_empty() { Tab::Transcript } else { Tab::Summary };
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.detail = Some(Detail {
            id: rec.id.clone(),
            has_transcript: transcript.is_some(),
            blocks: transcript.map(|t| text::blocks(&t.segments)).unwrap_or_default(),
            summary_meta: summary.as_ref().map(|s| {
                let when = s.created_at.with_timezone(&Local);
                format!(
                    "{} · {} · {}",
                    template_label(&s.template),
                    backend_label(&s.backend),
                    when.format("%d-%m-%Y %H:%M")
                )
            }),
            subject: summary.and_then(|s| s.subject).filter(|s| !s.trim().is_empty()),
            sections,
            error,
        });
    }

    /// ↑/↓ recorren lo que se ve (con una búsqueda, solo lo que coincide).
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            return;
        }
        let last = rows.len() as isize - 1;
        let next = match self.selected.and_then(|ix| rows.iter().position(|&r| r == ix)) {
            Some(at) => (at as isize + delta).clamp(0, last),
            None => 0,
        };
        let ix = rows[next as usize];
        self.select(ix, cx);
        self.keep_row_in_view(ix);
        // Eligiendo varias, ⇧↑/↓ sigue desde aquí.
        self.pick_follow(ix);
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    /// Tab y Shift+Tab: al control siguiente o al anterior, con su aro de foco.
    fn step_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_sort_menu(window, cx);
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
    }

    /// Los atajos de la reunión valen igual con el foco en un botón.
    fn leave_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if on_control(window, cx) {
            window.focus(&self.focus, cx);
        }
    }

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            self.refresh_summary_ready();
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        let Some(paths) = self.source.as_ref().and_then(|s| s.paths()).cloned() else {
            return;
        };
        self.close_sort_menu(window, cx);
        let view = cx.new(|cx| settings::SettingsView::new(paths, cx));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
            settings::SettingsEvent::Close => {
                this.settings = None;
                this.refresh_summary_ready();
                window.focus(&this.focus, cx);
                cx.notify();
            }
        });
        let handle = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&handle, cx);
        self.settings = Some((view, subscription));
        cx.notify();
    }

    fn open_folder(&self) {
        let Some(path) = self
            .detail
            .as_ref()
            .and_then(|d| self.source.as_ref()?.folder(&d.id))
        else {
            return;
        };
        if let Err(error) = crate::paths::open(path.as_ref()) {
            eprintln!("reuniones: no se pudo abrir la carpeta: {error}");
        }
    }
}

impl Render for MeetingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = std::time::Instant::now();
        crate::theme::sync_backdrop(window, &mut self.backdrop);
        let m3_scope = crate::theme::scope_m3(cx);
        let maximized = window.is_maximized();
        let window_w = f32::from(window.viewport_size().width);
        self.list_w = list_width(window_w);
        self.narrow = window_w < 1080.;
        self.player.set_window_width(window_w);
        // Antes del reproductor, que busca en la transcripción lo que aquí se ponga.
        self.sync_aim(cx);
        self.sync_player(cx);
        self.sync_menu_focus(window, cx);
        self.sync_swap(window, cx);
        let coach = crate::coach::overlay(&GUIDE, window, cx);
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .map(|el| crate::glass_pieces::root(el, crate::theme::window_bg()))
            .map(|el| crate::theme::window_frame(el, window))
            .text_color(hsla(TEXT))
            // M3 Expressive: Roboto también en lo que no es de gpui-m3.
            .when_some(crate::theme::expressive(), |el, t| el.font_family(t.font))
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &SelectPrev, _, cx| v.step(-1, cx)))
            .on_action(cx.listener(|v, _: &SelectNext, _, cx| v.step(1, cx)))
            .on_action(cx.listener(|v, _: &ShowSummary, _, cx| v.set_tab(Tab::Summary, cx)))
            .on_action(cx.listener(|v, _: &ShowTranscript, _, cx| v.set_tab(Tab::Transcript, cx)))
            .on_action(cx.listener(|v, _: &FocusNext, window, cx| v.step_focus(true, window, cx)))
            .on_action(cx.listener(|v, _: &FocusPrev, window, cx| v.step_focus(false, window, cx)))
            .on_action(cx.listener(|v, _: &LeaveControl, window, cx| {
                if on_control(window, cx) {
                    window.focus(&v.focus, cx);
                } else {
                    cx.propagate();
                }
            }))
            // Antes de que `actions` mire dónde está el teclado.
            .capture_action(cx.listener(|v, _: &actions::RenameMeeting, window, cx| v.leave_control(window, cx)))
            .capture_action(cx.listener(|v, _: &actions::OpenExport, window, cx| v.leave_control(window, cx)))
            .capture_action(cx.listener(|v, _: &actions::CopySummary, window, cx| v.leave_control(window, cx)))
            .capture_action(cx.listener(|v, _: &actions::OpenMore, window, cx| v.leave_control(window, cx)))
            .capture_action(cx.listener(|v, _: &actions::ToggleSettings, window, cx| v.leave_control(window, cx)))
            .capture_action(cx.listener(|v, _: &actions::GenerateSummary, window, cx| v.leave_control(window, cx)))
            .on_action(cx.listener(|v, _: &Reload, _, cx| v.reload(cx)))
            .map(|el| Self::player_actions(el, cx))
            .map(|el| Self::delete_actions(el, cx))
            .map(|el| Self::shortcut_actions(el, cx))
            .map(|el| Self::search_actions(el, cx))
            .map(|el| Self::drop_target(el, cx))
            .on_action(cx.listener(|v, _: &recorder::ToggleRecording, _, cx| v.toggle_recording(cx)))
            .child(self.top_bar(maximized, cx))
            .child(match &self.settings {
                // Los ajustes ocupan el cuerpo entero; la barra (y grabar) siguen.
                Some((view, _)) => div().flex_1().min_h_0().child(view.clone()).into_any_element(),
                None => {
                    // Grabar va en un pie de la lista: no tapa ninguna fila.
                    let foot = self.record_fab(cx);
                    let foot_h = if foot.is_some() { FOOT_H } else { 0. };
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        // Entre los paneles, lo mismo que al borde; en Atic, pegados, la
                        // línea de 1 px que deja ver el fondo los separa.
                        .gap(px(match gutter() { 0. => 1., g if g < GUTTER => g, _ => 12. }))
                        .px(px(gutter()))
                        .pb(px(gutter()))
                        .relative()
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                // Un solo dueño del ancla «meetings.record»: el botón de la barra.
                                .child(crate::coach::anchor("meetings.list", self.list(foot, window, cx))),
                        )
                        .child(crate::coach::anchor("meetings.detail", self.detail_panel(cx)))
                        // El aviso de «Deshacer» flota sobre la lista, encima del pie.
                        .when(self.undo_shown(), |el| {
                            el.child(div().absolute().top_0().left_0().right_0().bottom(px(foot_h)).children(self.undo_toast(cx)))
                        })
                        .into_any_element()
                }
            })
            .child(crate::glass_pieces::commit(crate::theme::is_light()))
            .children(coach)
            .children(m3_scope);
        self.meter.frame(started);
        root
    }
}

impl MeetingsView {
    /// Anota la reunión que se dibuja y, mientras dura el cambio (`swap`), pide el cuadro
    /// siguiente: son ~0,6 s y se corta solo. La anterior se suelta al terminar su salida.
    fn sync_swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reduced = gpui_m3::MotionSettings::get(cx).reduced;
        let key = self.detail.as_ref().map(|d| d.id.clone());
        swap::note(&mut self.swap, key.as_deref(), reduced);
        self.swap_t = swap::elapsed(&self.swap, std::time::Instant::now());
        if self.swap_t.is_some() {
            window.request_animation_frame();
        }
        if self.swap_t.is_none_or(|t| t >= swap::GHOST_SECS) {
            self.ghost = None;
        }
    }

    /// El cuadro del cambio de reunión ahora (`Frame::REST` en reposo).
    fn swap_frame(&self) -> swap::Frame {
        self.swap_t.map_or(swap::Frame::REST, swap::frame)
    }

    /// El bloque `order` del cuerpo, con su parte del escalonado del cambio de reunión.
    /// Siempre con el mismo envoltorio, para que nada se rearme al terminar.
    fn enter_block(&self, order: usize, el: impl IntoElement) -> gpui::AnyElement {
        let (opacity, rise) = self.swap_t.map_or((1., 0.), |t| swap::block(t, order));
        div().relative().top(px(rise)).opacity(opacity).child(el).into_any_element()
    }

    /// Termina los fundidos de lo que llegó en vivo (ver `fade`): un aviso más en la
    /// grilla compartida de 15 fps mientras algo todavía entra; después, nada.
    pub(super) fn fade_tick(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.fade_tick_pending, true) {
            return;
        }
        let delay = gpui_m3::motion::tick_delay(15.);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| {
                view.fade_tick_pending = false;
                cx.notify();
                if view.ops.summary_fading() {
                    view.fade_tick(cx);
                }
            });
        })
        .detach();
    }

    fn top_bar(&self, maximized: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let count = match self.items.len() {
            0 => String::new(),
            1 => t("pill.meetings.countOne").into(),
            n => tf("page.meetings.count", &[("count", &n)]),
        };
        div()
            .h(px(TOP_H))
            .flex_none()
            .pl(px(GUTTER))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(chrome::lights())
            .child(chrome::logo(28.0))
            .child(div().map(|el| match crate::theme::expressive() {
                // El título de la barra: enfatizado pero más chico que el de la reunión (el héroe).
                Some(_) => el.type_emphasized(gpui_m3::theme::type_scale::TITLE_MEDIUM),
                None => el.text_size(px(14.)).font_weight(FontWeight::SEMIBOLD),
            }).child(t("pill.tray.meetings")))
            .child(div().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(count))
            .child(chrome::drag(TOP_H))
            .children(self.mic_button(cx))
            .children(self.record_button(cx).map(|button| crate::coach::anchor("meetings.record", button)))
            .when(self.source.as_ref().is_some_and(|s| s.paths().is_some()), |el| {
                el.child(crate::coach::anchor(
                    "meetings.settings",
                    icon_button(
                        "meetings-settings",
                        "icons/settings-2.svg",
                        crate::keymap::hint(t("pill.meetings.settingsHint")),
                        self.settings.is_some(),
                        cx.listener(|v, _: &ClickEvent, window, cx| v.toggle_settings(window, cx)),
                    ),
                ))
            })
            .child(crate::coach::help_button(&GUIDE, px(32.)))
            .child(div().w(px(4.)))
            .child(chrome::controls(maximized, TOP_H))
            .pr(px(crate::theme::own_corner_inset()))
    }

    fn list(&self, foot: Option<gpui::AnyElement>, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let today = Local::now().date_naive();
        // Lo que se corre el texto de las filas para la casilla: entra y sale
        // con un resorte, en vez de saltar.
        let picking = if self.picking() { 1. } else { 0. };
        let reveal = gpui_m3::motion::animate_f32("meetings-pick-reveal", gpui_m3::Spring::EFFECTS_SLOW, picking, window, cx);
        let panel = div()
            .w(px(self.list_w))
            .flex_none()
            .flex()
            .flex_col()
            .relative()
            .rounded(px(panel_radius()))
            // Con Liquid Glass por piezas, la lista es un vidrio que flota.
            .map(|el| crate::glass_pieces::panel(el, panel_radius(), crate::theme::panel_bg(SURFACE)))
            // Encima de los días: lo que se está grabando.
            .children(self.mic_card(cx))
            .children(self.live_card(cx))
            // Lo que se ahorró de espacio (ver `savings`).
            .children(self.savings_card(window, cx));
        if self.items.is_empty() && !self.imports.busy() {
            let panel = match &self.error {
                // El error con su acción: volver a leer las reuniones.
                Some(error) => panel.child(
                    div().flex_1().py(px(24.)).flex().flex_col().items_center().justify_center().child(
                        empty_state("read-failed", "icons/audio-lines.svg", t("pill.meetings.readFailed").into(), error.clone().into())
                            .action(
                                gpui_m3::Button::new("read-failed-retry", t("pill.meetingsSettings.retry"))
                                    .tonal()
                                    .size(gpui_m3::ButtonSize::Small)
                                    .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.reload(cx))),
                            ),
                    ),
                ),
                None => panel
                    .child(self.invite(cx))
                    .children(self.import_rows(cx)),
            };
            return panel.children(foot).children(self.drop_veil(cx));
        }
        let panel = panel
            .children(self.search_bar(cx))
            // Con elegidas, sus acciones ocupan el lugar del orden (mismo alto).
            .children((!self.visible_rows().is_empty()).then(|| if self.picking() { self.pick_bar(cx) } else { self.sort_bar(cx) }))
            // Lo que se está importando, sobre la lista: ahí va a quedar.
            .children(self.import_rows(cx));
        if self.visible_rows().is_empty() {
            let panel = if self.searching() { panel.child(self.no_results(cx)) } else { panel.child(div().flex_1()) };
            return panel.children(foot).children(self.drop_veil(cx));
        }
        // Encabezados y filas son hijos directos del scroll: sus medidas dicen
        // qué grupo va pegado arriba (ver `search::sticky_day`).
        let mut column = div()
            .id("meetings-list")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.search.scroll)
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(8.))
            .pt(px(8.))
            // Expressive: la elegida es una píldora del contenedor del acento que se desliza
            // de una fila a otra (como la barra de Atic Code); pinta solo mientras viaja.
            // Va primero: corre los índices de los demás hijos (ver `scroll_child`).
            .children(crate::theme::expressive().map(|t| {
                crate::glide::indicator_marked(self.list_glide(cx), crate::glide::Look { fill: t.accent_soft, radius: row_radius(), edge: None })
            }));
        let mut heads = Vec::new();
        for (at, slot) in self.list_slots().iter().enumerate() {
            column = match *slot {
                order::Slot::Head(group) => {
                    let label = group_label(group, today);
                    heads.push((at, label.clone()));
                    column.child(search::day_header(label, at == 0))
                }
                order::Slot::Row(ix) => column.child(self.row(ix, &self.items[ix], reveal, cx)),
            };
        }
        let (sticky, cut) = match self.sticky_day(&heads) {
            Some((header, cut)) => (Some(header), cut),
            None => (None, 0.),
        };
        let has_foot = foot.is_some();
        panel
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    // El corte del scroll queda dentro de las esquinas del panel (sin
                    // pie); el encabezado fijo, empujado, sale por arriba sin tapar el
                    // buscador.
                    .when(!has_foot, |el| el.mb(px(8.)))
                    .relative()
                    .overflow_hidden()
                    // Las filas se cortan bajo el encabezado fijo: el de afuera
                    // recorta `cut` de arriba y el de adentro devuelve la lista a
                    // su lugar, así el scroll no cambia de tamaño.
                    .child(
                        div().absolute().top(px(cut)).left_0().right_0().bottom_0().overflow_hidden().child(
                            div().absolute().top(px(-cut)).left_0().right_0().bottom_0().child(column),
                        ),
                    )
                    .children(sticky)
                    .child(gpui_m3::Scrollbar::new("meetings-list-bar", self.search.scroll.clone())),
            )
            .children(foot)
            .children(self.drop_veil(cx))
    }

    /// El indicador de la fila elegida de la lista (ver `glide`).
    pub(super) fn list_glide(&self, cx: &Context<Self>) -> crate::glide::GlideState {
        crate::glide::named(format!("meetings-list-{}", cx.entity_id()))
    }

    /// Una fila: el título y la hora (o la fecha); debajo, de qué se trata y
    /// cuánto dura.
    /// `reveal`: cuánto se ve la casilla de elegir (0 a 1).
    fn row(&self, ix: usize, rec: &Recording, reveal: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.selected == Some(ix);
        let picking = self.picking();
        // Lo secundario: la hora y la línea de abajo.
        let quiet = match crate::theme::expressive() {
            Some(t) if on => t.on_accent_soft.opacity(0.8),
            Some(t) => t.muted,
            None => hsla(MUTED),
        };
        let texts = self.search.rows.get(ix).cloned().unwrap_or_else(|| {
            search::RowText::new(rec, self.search.sort, Local::now().date_naive())
        });
        // Recién renombrada, el título nuevo se ve antes de releer.
        let title = if *texts.raw == *rec.title { texts.title } else { search::list_title(&rec.title).into() };
        // Por la reunión, no por la posición: la lista se corre cuando llega
        // una grabación o se borra una, y un clic o un hover viejo caía en la
        // fila vecina.
        let rec_id = rec.id.clone();
        let row = div()
            .id(ElementId::Name(format!("meeting-{}", rec.id).into()))
            .h(px(ROW_H))
            .flex_none()
            .pl(px(12. + PICK_LEAD * reveal))
            .pr(px(12.))
            .rounded(px(R_ITEM))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .when(!on || picking, |el| el.cursor_pointer())
            .on_click(cx.listener(move |v, event: &ClickEvent, window, cx| {
                // Elegida con el mouse, el teclado vuelve a la lista.
                v.leave_search(window, cx);
                if v.click_picks(&rec_id, event.modifiers(), window, cx) {
                    return;
                }
                if let Some(ix) = v.index_of(&rec_id) {
                    v.select(ix, cx)
                }
            }))
            // La casilla va aparte del flujo: la fila no cambia de alto. El
            // clic lo recibe la fila entera.
            .children((reveal > 0.).then(|| {
                div()
                    .absolute()
                    .left(px(12.))
                    .top(px((ROW_H - PICK_BOX) / 2.))
                    .opacity(reveal.min(1.))
                    .child(gpui_m3::Checkbox::new(ElementId::Name(format!("meeting-pick-{}", rec.id).into()), self.picked(&rec.id)))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().truncate().type_style(type_scale::TITLE_SMALL).child(title))
                    .child(div().flex_none().type_style(type_scale::BODY_SMALL).text_color(quiet).child(texts.when)),
            );

        let doc = self.doc(&rec.id);
        // Coincide por lo que se dijo o se resumió: el pedazo ocupa la línea entera.
        let snippet = self.snippet_line(ix);
        let found = snippet.is_some();
        let flag = self.flag(rec, doc.is_some_and(|d| d.silent)).filter(|_| !found);
        let audio_of = texts.audio_of.filter(|_| !found);
        let line = match snippet {
            Some(snippet) => Some(snippet.into_any_element()),
            None => doc
                .and_then(|d| d.line.clone())
                // Sin nada que mostrar ni que avisar, el estado: la línea no queda vacía.
                .or_else(|| (doc.is_some() && flag.is_none()).then(|| status_label(rec.status, false).0.into()))
                .map(IntoElement::into_any_element),
        };
        let separator = || div().flex_none().child("·");
        let mut parts = Vec::new();
        if let Some(audio) = audio_of {
            parts.push(div().flex_none().child(audio));
        }
        if let Some(flag) = flag {
            let (label, color) = flag_label(flag);
            parts.push(div().flex_none().flex().items_center().gap(px(5.)).child(dot(color)).child(label));
        }
        if let Some(line) = line {
            parts.push(div().flex_1().min_w_0().truncate().child(line));
        }
        let mut text = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .overflow_hidden()
            .whitespace_nowrap()
            .type_style(type_scale::BODY_SMALL)
            .text_color(quiet);
        for (n, part) in parts.into_iter().enumerate() {
            text = text.when(n > 0, |el| el.child(separator())).child(part);
        }
        let duration = div().type_style(type_scale::BODY_SMALL).text_color(quiet).child(texts.duration);
        // El fondo, la duración que se cruza con acciones y el vistazo.
        self.row_reveal(rec, on, row, text, duration, cx)
    }

    fn detail_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .relative()
            .rounded(px(panel_radius()))
            .bg(crate::theme::panel_bg(SURFACE));
        let (Some(rec), Some(detail)) = (self.selected.and_then(|ix| self.items.get(ix)), &self.detail)
        else {
            if self.items.is_empty() {
                return panel;
            }
            return panel.child(empty("pick-one", "icons/audio-lines.svg", t("pill.meetings.pickOne").into(), t("pill.meetings.pickOneHint").into()));
        };
        let today = Local::now().date_naive();
        let expressive = crate::theme::expressive();
        // El estado, solo si es excepcional: transcrita o resumida ya se ve abajo.
        let silent = detail.has_transcript && detail.blocks.is_empty();
        let status_el = self.flag(rec, silent).map(|flag| {
            let (status, color) = flag_label(flag);
            // Expressive: el estado en una píldora tonal de su color. En claro, el texto va en una
            // versión oscura del color: el celeste de «Transcrita» sobre su propio tinte no se leía.
            // «Grabada» y «Sin voz» tienen el punto en `outline`: su texto va en `on_surface_variant`,
            // que sí llega a 4,5:1.
            let ink = {
                let mut ink = hsla(if color == FAINT { MUTED } else { color });
                if crate::theme::is_light() {
                    ink.l = (ink.l * 0.55).min(0.38);
                }
                ink
            };
            match &expressive {
                Some(_) => div()
                    .h(px(24.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded_full()
                    .bg(hsla(color).opacity(0.16))
                    .type_style(type_scale::LABEL_MEDIUM)
                    .text_color(ink)
                    .child(dot(color))
                    .child(status)
                    .into_any_element(),
                None => div().flex().items_center().gap(px(8.)).child(dot(color)).child(status).into_any_element(),
            }
        });
        let header = div()
            .flex_none()
            .px(px(24.))
            .pt(px(24.))
            .pb(px(16.))
            .flex()
            .gap(px(16.))
            // Angosta, las acciones bajan bajo el título y no lo aprietan.
            .map(|el| if self.narrow { el.flex_col().gap(px(10.)) } else { el.items_start() })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(self.title_view(rec, cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            // Alta como la píldora, esté o no: nada salta al cambiar de estado.
                            .min_h(px(24.))
                            .type_style(type_scale::BODY_MEDIUM)
                            .text_color(hsla(MUTED))
                            .child(div().min_w_0().child(header_meta(rec, today)))
                            .children(status_el.map(|el| div().ml(px(4.)).child(el))),
                    )
                    .children(self.notice_line(rec, cx)),
            )
            .child(self.header_actions(rec, detail, cx));

        let transcript_label: SharedString = t("page.meetings.transcriptTitle").into();
        let active = if self.tab == Tab::Summary { 0 } else { 1 };
        let tabs = div().flex_none().px(px(24.)).pb(px(14.)).flex().items_center().gap(px(8.));
        // Con estilo, los botones segmentados de gpui-m3 (traen su propio movimiento).
        let tabs = if crate::theme::styled().is_some() {
            let view = cx.entity().downgrade();
            let segments = gpui_m3::SegmentedButtons::new(
                "detail-tabs",
                [gpui_m3::Segment::label(t("page.summary.title")), gpui_m3::Segment::label(transcript_label)],
                active,
            )
            .sliding(crate::theme::sliding_segments())
            .on_change(move |ix, _, cx| {
                let target = if ix == 0 { Tab::Summary } else { Tab::Transcript };
                let _ = view.update(cx, |v, cx| v.set_tab(target, cx));
            });
            tabs.child(
                div()
                    .id("detail-tabs-tip")
                    .tooltip(crate::hover::tip(crate::keymap::hint(t("pill.meetings.tabsTip"))))
                    .child(crate::glass_pieces::behind(div(), 20.).child(segments)),
            )
        } else {
            self.atic_tabs(tabs, active, transcript_label, cx)
        };
        // La lupa de la transcripción, solo si hay dónde buscar.
        let tabs = tabs.when(!detail.blocks.is_empty(), |el| {
            el.child(icon_button(
                "detail-find",
                "icons/search.svg",
                crate::keymap::hint(t("pill.meetings.find.open")),
                false,
                cx.listener(|v, _: &ClickEvent, window, cx| v.open_find(window, cx)),
            ))
        });

        let body = match self.tab {
            Tab::Summary => self.summary_body(rec, detail, cx),
            Tab::Transcript => self.transcript_body(rec, detail, cx),
        };
        // Al cambiar de reunión, la cabecera y el cuerpo entran con el fade through
        // (`swap`): la anterior se va rápido y esta se funde y sube un poco.
        let frame = self.swap_frame();
        let header = div().flex_none().relative().top(px(frame.rise)).opacity(frame.opacity).child(header);
        // Al cambiar de pestaña el cuerpo entra desde su lado (el id cambia con ella).
        let dx = self.ops.slide.observe(&rec.id, active, gpui_m3::MotionSettings::get(cx).reduced);
        let body = if dx == 0. {
            div()
                .flex()
                .flex_col()
                .flex_grow(1.)
                .relative()
                .top(px(frame.rise))
                .opacity(frame.opacity)
                .child(body)
                .into_any_element()
        } else {
            motion::slide_in(ElementId::Name(format!("body-{}-{active}", rec.id).into()), dx, 0., body)
        };
        // El texto, a lo ancho de lectura; los estados vacíos siguen centrados.
        let reading = match self.tab {
            Tab::Summary => !detail.sections.is_empty() || rec.status == RecordingStatus::Summarizing,
            Tab::Transcript => !detail.blocks.is_empty(),
        };
        let body = div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .w_full()
            .when(reading, |el| el.max_w(px(READ_W)))
            .child(body);
        let ghost = frame.ghost.zip(self.ghost.as_ref());
        panel.child(header).child(tabs)
        // Buscar (Ctrl+F): fija arriba del contenido, no se va con el scroll.
        .children(self.find_bar(cx))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .relative()
                .child(
                    div()
                        .id("meeting-detail")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .track_scroll(&self.detail_scroll)
                        .on_scroll(self.player_wheel(cx))
                        // El corte del scroll queda sobre el panel, no contra su borde.
                        .mb(px(14.))
                        .px(px(24.))
                        .pb(px(10.))
                        .when_some(detail.error.clone(), |el, error| {
                            el.child(div().pb(px(12.)).type_style(type_scale::BODY_MEDIUM).text_color(hsla(RED)).child(error))
                        })
                        .child(body),
                )
                .child(gpui_m3::Scrollbar::new("meeting-detail-bar", self.detail_scroll.clone()))
                // La reunión que sale, encima y desvaneciéndose, donde estaba su scroll.
                .children(ghost.map(|(opacity, ghost)| {
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .bottom(px(14.))
                        .px(px(24.))
                        .overflow_hidden()
                        .opacity(opacity)
                        .child(div().max_w(px(READ_W)).relative().top(px(ghost.scroll_y)).child(ghost_body(ghost)))
                })),
        )
        // Su cabecera, sobre la nueva mientras esta todavía no se ve.
        .children(ghost.map(|(opacity, ghost)| ghost_header(ghost).opacity(opacity)))
        // El reproductor, al pie: no se va con el scroll.
        .children(self.player_bar(cx))
    }

    /// Las pestañas de «Atic»: la píldora encendida se desliza al cambiar
    /// (`crate::glide`), como las demás pestañas de la app.
    fn atic_tabs(&self, tabs: gpui::Div, active: usize, transcript_label: SharedString, cx: &mut Context<Self>) -> gpui::Div {
        let glide = crate::glide::named(format!("meetings-detail-tabs-{}", cx.entity_id()));
        let tab_el = |ix: usize, id, label, target, cx: &mut Context<Self>| {
            div().relative().child(crate::glide::mark(glide.clone(), ix as u64)).child(tab(id, label, ix == active, target, cx))
        };
        tabs.child(
            div()
                .relative()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(3.))
                // Concéntrica con las pestañas (13 más el margen de 3).
                .rounded(px(16.))
                .bg(hsla(crate::theme::SUNKEN))
                .child(crate::glide::indicator(
                    glide.clone(),
                    Some(active as u64),
                    crate::glide::Look { fill: hsla(0xe9e9e2), radius: 13., edge: None },
                ))
                .child(tab_el(0, "tab-summary", t("page.summary.title").into(), Tab::Summary, cx))
                .child(tab_el(1, "tab-transcript", transcript_label, Tab::Transcript, cx)),
        )
    }

    /// Generar, leer, editar y mandar el resumen: ver `actions`.
    fn summary_body(&self, rec: &Recording, detail: &Detail, cx: &mut Context<Self>) -> gpui::AnyElement {
        find::with_mark(self.summary_mark(), || self.summary_view(rec, detail, cx))
    }

    fn transcript_body(&self, rec: &Recording, detail: &Detail, cx: &mut Context<Self>) -> gpui::AnyElement {
        if detail.blocks.is_empty() {
            // Transcribir y reintentar están en la cabecera: aquí solo se dice dónde.
            let (title, hint) = match rec.status {
                RecordingStatus::Transcribing => (t("pill.meetings.pill.transcribing"), t("pill.meetings.recorder.emptyFinish")),
                RecordingStatus::Error => (t("pill.meetings.transcriptFailedTitle"), t("pill.meetings.transcriptFailedHint")),
                _ if detail.has_transcript => (t("pill.meetings.nobodyTitle"), t("pill.meetings.nobodyHint")),
                _ => (t("pill.meetings.notYetTitle"), t("pill.meetings.notYetHint")),
            };
            return empty("transcript-empty", "icons/audio-lines.svg", title.into(), hint.into()).into_any_element();
        }
        let mut column = div().flex().flex_col().gap(px(4.));
        for (ix, block) in detail.blocks.iter().enumerate() {
            // Los párrafos seguidos del mismo hablante no repiten su nombre.
            let same_speaker = ix > 0 && detail.blocks[ix - 1].label == block.label;
            let content = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                // Un clic le pone nombre al hablante (ver `speakers`).
                .when(!same_speaker, |el| el.child(self.speaker_label(ix, block, cx)))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(22.))
                        .text_color(hsla(BODY))
                        // Con lo buscado resaltado (ver `find`).
                        .child(self.block_text(ix, block)),
                );
            // La hora y el resaltado del que suena son del reproductor. Los primeros entran
            // escalonados al cambiar de reunión.
            let block = self.transcript_block(ix, block, content, cx);
            column = column.child(if ix < swap::STAGGER_BLOCKS { self.enter_block(ix, block) } else { block });
        }
        self.find_measure(column).into_any_element()
    }
}

/// `live`: es la sección que se está escribiendo (su forma cambia). `tail`: lo que todavía
/// entra del resumen que llega (ver `fade`); el guardado va con `Tail::still()`.
fn section_card(section: &Section, lead: bool, live: bool, tail: &mut fade::Tail) -> impl IntoElement {
    let card_opacity = tail.card();
    let title_fades = tail.text(&section.title);
    let marker = match section.kind {
        Kind::Summary => AMBER,
        Kind::Decisions => GREEN,
        Kind::Tasks => BLUE,
        Kind::Topics => MUTED,
        Kind::General => FAINT,
    };
    // Expressive: la primera en el contenedor primario, todas más redondas y
    // con el título más grande.
    let expressive = crate::theme::expressive();
    let (bg, title_color) = match &expressive {
        Some(t) if lead => (t.accent_soft, t.on_accent_soft),
        Some(t) => (t.control, t.text),
        None => (hsla(if lead { SURFACE_ON } else { ITEM }), hsla(TEXT)),
    };
    let mut card = div()
        .p(px(20.))
        .rounded(px(card_radius()))
        .bg(bg)
        // Recién llegada mientras se escribe el resumen: entra entera con su fundido.
        .when(card_opacity < 1., |el| el.opacity(card_opacity))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(match (&expressive, live) {
                    // Expressive: cada tipo de sección con su forma; la que se escribe
                    // cambia una vez hacia otra (y vuelve al terminar). Antes giraba y
                    // respiraba sin parar: la ventana entera se rehacía a 30 fps.
                    (Some(_), _) => gpui_m3::Shape::new(section_shape(section.kind))
                        .size(px(20.))
                        .color(hsla(marker))
                        .breathe_on_hover(SharedString::from(format!("section-shape-{}", section.title)), gpui_m3::ShapeName::Cookie12)
                        .hovered(live)
                        .into_any_element(),
                    (None, true) => actions::pulse_dot(marker).into_any_element(),
                    (None, false) => div().size(px(7.)).flex_none().rounded_full().bg(hsla(marker)).into_any_element(),
                })
                .child(
                    div()
                        .map(|el| match &expressive {
                            Some(_) => el.type_emphasized(type_scale::TITLE_MEDIUM),
                            None => el.text_size(px(14.)).font_weight(FontWeight::SEMIBOLD),
                        })
                        .text_color(title_color)
                        .child(fade::faded_text(SharedString::from(section.title.clone()), &title_fades)),
                ),
        );
    if section.blocks.is_empty() {
        card = card.child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("pill.meetings.noContent")));
    }
    for block in &section.blocks {
        card = card.child(match block {
            SummaryBlock::Paragraph(text) => {
                let fades = tail.text(text);
                body_text(text.clone(), &fades).into_any_element()
            }
            SummaryBlock::List { ordered, items } => {
                let mut list = div().flex().flex_col().gap(px(6.));
                for (n, item) in items.iter().enumerate() {
                    let marker = match (item.checked, ordered) {
                        (Some(done), _) => checkbox(done).into_any_element(),
                        (None, true) => div()
                            .text_size(px(14.))
                            .text_color(hsla(MUTED))
                            .child(format!("{}.", n + 1))
                            .into_any_element(),
                        (None, false) => div()
                            .mt(px(9.))
                            .size(px(5.))
                            .rounded_full()
                            .bg(hsla(MUTED))
                            .into_any_element(),
                    };
                    let done = item.checked == Some(true);
                    let fades = tail.text(&item.text);
                    list = list.child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(div().w(px(18.)).flex_none().flex().justify_center().child(marker))
                            .child(
                                body_text(item.text.clone(), &fades)
                                    .when(done, |el| el.text_color(hsla(MUTED)).line_through()),
                            ),
                    );
                }
                list.into_any_element()
            }
        });
    }
    card
}

/// La forma de M3 de cada tipo de sección del resumen.
fn section_shape(kind: Kind) -> gpui_m3::ShapeName {
    use gpui_m3::ShapeName;
    match kind {
        Kind::Summary => ShapeName::Sunny,
        Kind::Decisions => ShapeName::Cookie4,
        Kind::Tasks => ShapeName::Clover4,
        Kind::Topics => ShapeName::Pebble,
        Kind::General => ShapeName::Circle,
    }
}

/// Un párrafo o un punto del resumen; `fades`, lo que todavía entra de él.
fn body_text(text: String, fades: &[(std::ops::Range<usize>, f32)]) -> gpui::Div {
    let el = div()
        .flex_1()
        .min_w_0()
        .text_size(px(14.))
        .line_height(px(22.))
        .text_color(hsla(BODY));
    // Con lo que trajo la búsqueda resaltado (no mientras el texto entra).
    match fades.is_empty().then(|| find::marked(&text)).flatten() {
        Some((highlights, probe)) => el
            .relative()
            .child(gpui::StyledText::new(SharedString::from(text)).with_highlights(highlights))
            .children(probe),
        None => el.child(fade::faded_text(SharedString::from(text), fades)),
    }
}

fn checkbox(done: bool) -> gpui::AnyElement {
    // Con estilo, la casilla de M3: marcada en el primario, vacía con su borde.
    if let Some(t) = crate::theme::styled() {
        return div()
            .mt(px(3.))
            .size(px(16.))
            .rounded(px(3.))
            .flex()
            .items_center()
            .justify_center()
            .when(done, |el| {
                el.bg(t.accent).child(svg().path("icons/check.svg").size(px(12.)).text_color(t.on_accent))
            })
            .when(!done, |el| el.border_2().border_color(t.muted))
            .into_any_element();
    }
    div()
        .mt(px(4.))
        .size(px(14.))
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .bg(hsla(if done { GREEN } else { 0x3a3a37 }))
        .when(done, |el| {
            el.text_size(px(10.)).font_weight(FontWeight::BOLD).text_color(hsla(INK)).child("✓")
        })
        .into_any_element()
}

fn dot(color: u32) -> impl IntoElement {
    div().size(px(6.)).flex_none().rounded_full().bg(hsla(color))
}

/// Un estado vacío de M3 (`EmptyState`): una forma quieta con el ícono, que cambia hacia
/// otra con el cursor encima (no pide cuadros en reposo), el título y una línea de ayuda.
/// `id` tiene que ser único en la ventana.
pub(super) fn empty_state(id: &'static str, icon: &'static str, title: SharedString, hint: SharedString) -> gpui_m3::EmptyState {
    gpui_m3::EmptyState::new(id)
        .shape(gpui_m3::ShapeName::Cookie9)
        .breathe_on_hover(gpui_m3::ShapeName::SoftBurst)
        .tone(gpui_m3::Tone::Primary)
        .size(px(76.))
        .icon(icon)
        .title(title)
        .text(hint)
}

/// Un estado vacío que llena su lugar y queda centrado.
fn empty(id: &'static str, icon: &'static str, title: String, hint: String) -> impl IntoElement {
    div()
        .flex_1()
        .py(px(24.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(empty_state(id, icon, title.into(), hint.into()))
}

/// La cabecera de la reunión que sale (`Ghost`): su título y su fecha, quietos, donde
/// estaban los de la cabecera real.
fn ghost_header(ghost: &Ghost) -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .px(px(24.))
        .pt(px(24.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .h(px(32.))
                .flex()
                .items_center()
                .type_emphasized(gpui_m3::theme::type_scale::HEADLINE_SMALL)
                .child(SharedString::from(ghost.title.clone())),
        )
        // Como la línea de la cabecera real: alta como la píldora del estado, texto al centro.
        .child(
            div()
                .h(px(24.))
                .flex()
                .items_center()
                .type_style(type_scale::BODY_MEDIUM)
                .text_color(hsla(MUTED))
                .child(SharedString::from(ghost.meta.clone())),
        )
}

/// El cuerpo de la reunión que sale, quieto y sin nada que se pueda apretar: solo dura
/// lo que tarda en desvanecerse.
fn ghost_body(ghost: &Ghost) -> gpui::AnyElement {
    let detail = &ghost.detail;
    match ghost.tab {
        Tab::Summary if !detail.sections.is_empty() => {
            let mut column = div().flex().flex_col().gap(px(10.)).child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .type_style(type_scale::BODY_SMALL)
                    .text_color(hsla(MUTED))
                    .child(SharedString::from(detail.summary_meta.clone().unwrap_or_default())),
            );
            let mut tail = fade::Tail::still();
            for (ix, section) in detail.sections.iter().enumerate() {
                column = column.child(section_card(section, ix == 0 && section.kind == Kind::Summary, false, &mut tail));
            }
            column.into_any_element()
        }
        Tab::Transcript => {
            let mut column = div().flex().flex_col().gap(px(4.));
            // Lo que se alcanza a ver: el resto queda bajo el borde.
            for (ix, block) in detail.blocks.iter().enumerate().take(40) {
                let same_speaker = ix > 0 && detail.blocks[ix - 1].label == block.label;
                column = column.child(
                    div()
                        .mx(px(-12.))
                        .px(px(12.))
                        .py(px(8.))
                        .flex()
                        .gap(px(14.))
                        .child(
                            div()
                                .w(px(56.))
                                .flex_none()
                                .h(px(22.))
                                .mt(px(-2.))
                                .flex()
                                .items_center()
                                .font_family(crate::fonts::MONO)
                                .text_size(px(12.))
                                .text_color(hsla(MUTED))
                                .child(text::clock(block.start_ms)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .when(!same_speaker, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(hsla(if block.me { BLUE } else { LILAC }))
                                            .child(SharedString::from(block.label.clone())),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .line_height(px(22.))
                                        .text_color(hsla(BODY))
                                        .child(SharedString::from(block.text.clone())),
                                ),
                        ),
                );
            }
            column.into_any_element()
        }
        // Un estado vacío: la nueva entra igual, no hace falta dibujar el de antes.
        Tab::Summary => div().into_any_element(),
    }
}

fn tab(
    id: &'static str,
    label: SharedString,
    on: bool,
    target: Tab,
    cx: &mut Context<MeetingsView>,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(26.))
        .px(px(14.))
        .flex()
        .items_center()
        .rounded(px(13.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        // El fondo de la elegida es la píldora de `atic_tabs`.
        .text_color(hsla(if on { INK } else { MUTED }))
        .when(!on, |el| el.cursor_pointer())
        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.set_tab(target, cx)))
        .child(label)
        .fx(id, move |el, h| if on { el } else { el.text_color(h.mix(hsla(MUTED), hsla(TEXT))) })
}

/// La línea bajo el título del detalle. En las que llegaron después de grabarse
/// se distingue cuándo fue el audio de cuándo se agregó.
fn header_meta(rec: &Recording, today: NaiveDate) -> String {
    let local = rec.started_at.with_timezone(&Local);
    let date = text::full_date(local.date_naive(), today);
    let time = local.format("%H:%M").to_string();
    let duration = text::duration(rec.duration_secs);
    if !rec.arrived_later() {
        return format!("{date} · {time} · {duration}");
    }
    let added = text::added_label(rec.added().with_timezone(&Local).date_naive(), today);
    tf(
        "pill.meetings.list.audioHeader",
        &[("date", &text::in_sentence(&date)), ("time", &time), ("duration", &duration), ("added", &added)],
    )
}

/// El encabezado de un grupo de la lista.
fn group_label(group: order::Group, today: NaiveDate) -> String {
    use order::{Group, Length};
    match group {
        Group::Day(day) => text::day_label(day, today),
        Group::Initial(initial) => initial.to_string(),
        Group::Length(Length::Over60) => t("pill.meetings.list.group.over60").into(),
        Group::Length(Length::From30) => t("pill.meetings.list.group.from30").into(),
        Group::Length(Length::From5) => t("pill.meetings.list.group.from5").into(),
        Group::Length(Length::Under5) => t("pill.meetings.list.group.under5").into(),
    }
}

/// Cómo se dice lo excepcional de una reunión y de qué color va su punto.
fn flag_label(flag: order::Flag) -> (&'static str, u32) {
    use order::Flag;
    match flag {
        Flag::NotTranscribed => (t("pill.meetings.list.status.notTranscribed"), FAINT),
        Flag::Queued => (t("pill.meetings.list.status.queued"), FAINT),
        Flag::Transcribing => (t("pill.meetings.list.status.transcribing"), AMBER),
        Flag::Summarizing => (t("pill.meetings.list.status.summarizing"), AMBER),
        Flag::Silent => (t("pill.meetings.noVoice"), FAINT),
        Flag::Error => (t("page.meetings.status.error"), RED),
    }
}

/// `silent`: transcrita, pero nadie habló (ver `pipeline::is_silent`).
fn status_label(status: RecordingStatus, silent: bool) -> (&'static str, u32) {
    match status {
        RecordingStatus::Transcribed if silent => (t("pill.meetings.noVoice"), FAINT),
        RecordingStatus::Recorded => (t("page.meetings.status.recorded"), FAINT),
        RecordingStatus::Transcribing => (t("page.meetings.status.transcribing"), AMBER),
        RecordingStatus::Transcribed => (t("page.meetings.status.transcribed"), BLUE),
        RecordingStatus::Summarizing => (t("pill.meetings.statusSummarizing"), AMBER),
        RecordingStatus::Summarized => (t("pill.meetings.statusSummarized"), GREEN),
        RecordingStatus::Error => (t("page.meetings.status.error"), RED),
    }
}

fn template_label(template: &str) -> &str {
    match template {
        "summary_key_points" => t("pill.meetings.tplKeyPoints"),
        "executive_minutes" => t("pill.meetings.tplMinutes"),
        "action_items" => t("pill.meetings.tplTasks"),
        "followup_email" => t("pill.meetings.tplFollowup"),
        other => other,
    }
}

fn backend_label(backend: &str) -> &str {
    match backend {
        "claude" => "Claude",
        "ollama" => "Ollama",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "groq" => "Groq",
        "manual" => t("pill.meetings.backendManual"),
        other => other,
    }
}
