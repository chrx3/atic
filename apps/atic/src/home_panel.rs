//! El inicio de Atic en el notch (`NotchTool::Inicio`): un clic en la cara lo
//! abre. Un buscador arriba y todas las herramientas en una grilla de fichas
//! horizontales (ícono a la izquierda; nombre y, debajo, el atajo); al final
//! los Ajustes. Son 3 columnas en el panel de 440 px y 2 en un costado.
//!
//! Dos grupos como la tira: «En la tira» (el primer nivel, en el orden de la
//! persona) y «Más herramientas» (lo que hay detrás de «Más»), y un tercero,
//! «Atic», con los Ajustes. Escribir filtra por nombre (sin tildes ni
//! mayúsculas), ↑↓ mueven la selección, Enter abre y Esc cierra. Abrir una
//! herramienta es lo mismo que tocar su ficha en la tira: el panel solo avisa
//! qué se eligió (`HomeEvent::Open`) y la pill lo ejecuta.
//!
//! Sin notch (`menu_mode.rs`) es el panel del ícono de la barra de menús: arriba
//! van grabar una reunión y lo que espera respuesta (`MenuStatus`), y en «Atic»
//! también Novedades y salir.
//!
//! No anima nada propio: el notch crece con su resorte de siempre y lo único
//! que se funde es el hover de cada ficha (`hover.rs`).

use std::collections::HashMap;

use gpui::{
    actions, div, prelude::*, px, svg, AnyElement, App, ClickEvent, Context, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Hsla, KeyBinding, ScrollHandle, Subscription, Window,
};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use crate::clipboard::MarkGapExt;
use crate::clipboard::{fold, BAND_H};
use crate::hover::HoverExt;
use crate::i18n::{t, tf};
use crate::meetings::Stage;
use crate::pill_tools::{self, Layout};
use crate::text_input::{self, TextInput};

/// Margen a los lados del contenido (el de los demás paneles).
const SIDE: f32 = 8.0;
/// Entre fichas, y entre filas.
const GAP: f32 = 6.0;
/// Alto de una ficha: el ícono con su aire.
const TILE_H: f32 = 44.0;
/// El ícono y su contenedor, y lo que lo separa del borde y del nombre. El
/// radio del contenedor es el de la ficha menos el aire (16 − 5): concéntricos.
const ICON_BOX: f32 = 32.0;
const TILE_PAD_L: f32 = 5.0;
const TILE_PAD_R: f32 = 6.0;
const TILE_GAP: f32 = 8.0;
/// Para que haya 3 columnas en 440 px y 2 en 380: con el nombre a 13 px,
/// «Portapapeles» (83,6 px) entra en la ficha de 137 px; «Mouse compartido»
/// (118 px) no, y se corta con elipsis.
const TILE_MIN_W: f32 = 120.0;
/// El rótulo de cada grupo, con su aire de arriba.
const TITLE_H: f32 = 24.0;
/// Aire entre la franja del buscador y el primer grupo.
const BODY_TOP: f32 = 2.0;
/// La franja de pistas del pie, y el aire de abajo.
const FOOT_H: f32 = 34.0;
const FOOT_GAP: f32 = 8.0;
const PAD_BOTTOM: f32 = 12.0;
/// Sin notch: la ficha de grabar y cada aviso bajo ella.
const RECORD_H: f32 = 64.0;
const NOTICE_H: f32 = 44.0;
/// Sin notch: la fila con el uso de los agentes y lo que suena.
const GLANCE_H: f32 = 52.0;
const GLANCE_RING: f32 = 30.0;
/// Los anillos que caben junto a lo que suena.
const GLANCE_RINGS: usize = 5;

actions!(home_panel, [SelectPrev, SelectNext, Confirm, Dismiss]);

const KEY_CONTEXT: &str = "HomePanel";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("enter", Confirm, context),
        KeyBinding::new("escape", Dismiss, context),
    ]);
}

/// Lo que se puede elegir en el inicio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// Una herramienta del catálogo (`pill_tools::CATALOG`).
    Tool(usize),
    Settings,
    /// Solo sin notch: lo que con él está en el menú del ícono.
    WhatsNew,
    Quit,
    /// Solo sin notch: muestra u oculta «Más herramientas» (`true`: abiertas).
    More(bool),
}

/// Lo que el panel muestra sobre las herramientas cuando no hay notch.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuStatus {
    pub can_record: bool,
    pub stage: Stage,
    /// El cronómetro y el título de la grabación en curso.
    pub clock: String,
    pub title: String,
    /// Por qué no se pudo grabar la última vez.
    pub error: Option<String>,
    /// La versión nueva de Atic, si hay.
    pub update: Option<String>,
    /// Cuántos agentes y pedidos del celular esperan respuesta.
    pub agents: usize,
    pub phone: usize,
    pub glance: Glance,
}

/// Lo que sin notch se veía al pasar por el tab: el uso de los agentes, los
/// que trabajan y lo que suena.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Glance {
    pub usage: Vec<UsageRing>,
    pub working: usize,
    pub track: Option<TrackGlance>,
}

/// Un agente: su logo y su peor ventana (`None` sin cifras).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsageRing {
    pub logo: &'static str,
    pub fraction: Option<f32>,
    pub color: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrackGlance {
    pub title: String,
    pub artist: String,
    pub playing: bool,
}

impl Glance {
    fn is_empty(&self) -> bool {
        self.usage.is_empty() && self.working == 0 && self.track.is_none()
    }
}

impl MenuStatus {
    fn notices(&self) -> usize {
        usize::from(self.agents > 0) + usize::from(self.phone > 0) + usize::from(self.update.is_some())
    }

    /// Lo que ocupa arriba de las herramientas.
    fn height(&self) -> f32 {
        let record = if self.can_record { RECORD_H + GAP } else { 0.0 };
        let glance = if self.glance.is_empty() { 0.0 } else { GLANCE_H + GAP };
        glance + record + self.notices() as f32 * (NOTICE_H + GAP)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Group {
    /// El primer nivel de la pill.
    Strip,
    /// Detrás de «Más».
    More,
    /// Lo de Atic que no es una herramienta: los Ajustes.
    App,
}

pub(crate) type Sections = Vec<(Group, Vec<Entry>)>;

pub enum HomeEvent {
    Close,
    Open(Entry),
    /// Empezar a grabar una reunión o detenerla.
    Record,
    /// Instalar la versión nueva.
    Install,
    /// Pausar o seguir lo que suena.
    MediaToggle,
}

// --- La lógica, sin pantalla ---------------------------------------------------

/// Los grupos en su orden: a la vista, «Más» y Atic. Un grupo sin nada no
/// sale (sin nada en «Más» no hay rótulo huérfano).
pub(crate) fn sections_for(ring: &[usize], more: &[usize]) -> Sections {
    let tools = |list: &[usize]| list.iter().map(|&tool| Entry::Tool(tool)).collect::<Vec<_>>();
    [
        (Group::Strip, tools(ring)),
        (Group::More, tools(more)),
        (Group::App, vec![Entry::Settings]),
    ]
    .into_iter()
    .filter(|(_, entries)| !entries.is_empty())
    .collect()
}

/// Sin notch, «Más herramientas» va plegado: una ficha al final de las
/// herramientas propias las muestra (y ahí mismo, abiertas, las oculta). Así
/// quien usa Atic para una sola cosa ve solo esa.
pub(crate) fn fold_more(sections: &Sections, open: bool) -> Sections {
    if !sections.iter().any(|(group, _)| *group == Group::More) {
        return sections.clone();
    }
    let mut out = Sections::new();
    if !sections.iter().any(|(group, _)| *group == Group::Strip) {
        out.push((Group::Strip, vec![Entry::More(open)]));
    }
    for (group, entries) in sections {
        match group {
            Group::Strip => out.push((Group::Strip, entries.iter().copied().chain([Entry::More(open)]).collect())),
            Group::More if !open => {}
            _ => out.push((*group, entries.clone())),
        }
    }
    out
}

/// ¿`name` contiene lo escrito? Sin tildes ni mayúsculas, y una búsqueda
/// vacía deja pasar todo.
pub(crate) fn matches(name: &str, query: &str) -> bool {
    let query = fold(query.trim());
    query.is_empty() || fold(name).contains(&query)
}

/// Lo que queda con `query`, en el mismo orden y sin los grupos que se vacían.
pub(crate) fn filter_sections(sections: &Sections, query: &str, name: impl Fn(Entry) -> String) -> Sections {
    sections
        .iter()
        .map(|(group, entries)| (*group, entries.iter().copied().filter(|&entry| matches(&name(entry), query)).collect::<Vec<_>>()))
        .filter(|(_, entries)| !entries.is_empty())
        .collect()
}

/// Todas las entradas en el orden en que se ven (el que recorren las flechas).
pub(crate) fn flatten(sections: &Sections) -> Vec<Entry> {
    sections.iter().flat_map(|(_, entries)| entries.iter().copied()).collect()
}

/// La selección tras una flecha: sin selección, ↓ va a la primera y ↑ a la
/// última; en los extremos se queda (no da la vuelta).
pub(crate) fn step(selected: Option<usize>, forward: bool, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (selected, forward) {
        (None, true) => 0,
        (None, false) => len - 1,
        (Some(index), true) => (index + 1).min(len - 1),
        (Some(index), false) => index.min(len - 1).saturating_sub(1),
    })
}

/// Cuántas columnas caben: tres en el panel de siempre, dos en un costado.
pub(crate) fn columns(width: f32) -> usize {
    (((width - SIDE * 2.0 + GAP) / (TILE_MIN_W + GAP)).floor() as usize).clamp(2, 3)
}

/// Lo que mide el panel con estos grupos (sin tope): franja, grupos y pie.
pub(crate) fn content_height(sections: &Sections, cols: usize) -> f32 {
    let groups: f32 = sections
        .iter()
        .map(|(_, entries)| TITLE_H + entries.len().div_ceil(cols.max(1)) as f32 * (TILE_H + GAP))
        .sum();
    BAND_H + BODY_TOP + groups + FOOT_GAP + FOOT_H + PAD_BOTTOM
}

/// El atajo de la herramienta en la config, si tiene.
pub(crate) fn shortcut_field(config: &atic_core::Config, tool: usize) -> Option<&str> {
    let keys = match tool {
        crate::REUNIONES_TOOL => &config.global_shortcut,
        crate::CLIPBOARD_TOOL => &config.clipboard_shortcut,
        crate::TEXTOS_TOOL => &config.snippets_shortcut,
        crate::AGENTES_TOOL => &config.agents_shortcut,
        crate::capture::TOOL => &config.screenshot_shortcut,
        crate::board::TOOL => &config.board_shortcut,
        crate::color::TOOL => &config.color_shortcut,
        crate::flip::TOOL => &config.window_flip_shortcut,
        crate::CODE_TOOL => &config.code_shortcut,
        _ => return None,
    };
    Some(keys.trim()).filter(|keys| !keys.is_empty())
}

fn entry_name(entry: Entry) -> String {
    match entry {
        Entry::WhatsNew => t("pill.tray.whatsNew").to_string(),
        Entry::Quit => t("pill.tray.quit").to_string(),
        Entry::Tool(tool) => pill_tools::name(tool).to_string(),
        Entry::Settings => t("pill.home.settings").to_string(),
        Entry::More(false) => t("pill.home.more").to_string(),
        Entry::More(true) => t("pill.home.less").to_string(),
    }
}

fn entry_icon(entry: Entry) -> &'static str {
    match entry {
        Entry::Tool(tool) => pill_tools::icon(tool),
        Entry::Settings => "icons/settings-2.svg",
        Entry::WhatsNew => "icons/sparkles.svg",
        Entry::Quit => "icons/power.svg",
        Entry::More(false) => "icons/chevron-down.svg",
        Entry::More(true) => "icons/chevron-up.svg",
    }
}

fn group_title(group: Group, menu: bool) -> &'static str {
    match group {
        // Sin notch no hay tira.
        Group::Strip if menu => t("pill.home.groupTools"),
        Group::Strip => t("pill.home.groupStrip"),
        Group::More => t("pill.home.groupMore"),
        Group::App => t("pill.home.groupApp"),
    }
}

// --- El panel ------------------------------------------------------------------

/// Los colores del panel: en Expressive, los roles del esquema de la pill.
struct Palette {
    text: Hsla,
    muted: Hsla,
    tile: Hsla,
    tile_selected: Hsla,
    icon_bg: Hsla,
    icon_fg: Hsla,
    foot_bg: Hsla,
    m3: Option<gpui_m3::Scheme>,
}

impl Palette {
    fn current() -> Self {
        match crate::pill_look::content_scheme() {
            Some(s) => Self {
                text: s.on_surface,
                muted: s.on_surface_variant,
                tile: s.surface_container,
                tile_selected: s.surface_container_highest,
                icon_bg: s.secondary_container,
                icon_fg: s.on_secondary_container,
                foot_bg: s.primary.opacity(0.1),
                m3: Some(s),
            },
            None => {
                let text: Hsla = gpui::rgb(0xf0f0ea).into();
                Self {
                    text,
                    muted: gpui::rgb(0x9a9a90).into(),
                    tile: text.opacity(0.05),
                    tile_selected: text.opacity(0.12),
                    icon_bg: text.opacity(0.1),
                    icon_fg: text,
                    foot_bg: text.opacity(0.05),
                    m3: None,
                }
            }
        }
    }
}

pub struct HomePanel {
    search: Entity<TextInput>,
    /// Todos los grupos, sin filtrar: de ellos sale el alto, que no cambia al
    /// escribir (el notch no salta con cada letra).
    sections: Sections,
    /// El atajo de cada herramienta, ya escrito como se lee en este sistema.
    shortcuts: HashMap<usize, String>,
    /// Sobre las entradas visibles, en el orden en que se ven.
    selected: Option<usize>,
    /// Hay que traer la selección a la vista (se movió con el teclado).
    reveal: bool,
    /// Sin notch, lo que va arriba; con él, `None`.
    menu: Option<MenuStatus>,
    /// La herramienta bajo el cursor: sin notch, su vistazo sale al lado.
    hovered: Option<usize>,
    /// Sin notch, «Más herramientas» desplegado (`fold_more`).
    more_open: bool,
    scroll: ScrollHandle,
    pub width: f32,
    pub max_height: Option<f32>,
    _search_changed: Subscription,
}

impl EventEmitter<HomeEvent> for HomePanel {}

impl Focusable for HomePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl HomePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let colors = Palette::current();
        let search = cx.new(|cx| TextInput::new(t("pill.home.search"), colors.text, colors.muted, colors.text, cx));
        let search_changed = cx.subscribe(&search, |panel, _, _: &text_input::Changed, cx| {
            // Con algo escrito, Enter abre el primer resultado.
            let query = panel.query(cx);
            let visible = filter_sections(&panel.sections, &query, entry_name);
            panel.selected = (!query.trim().is_empty() && !flatten(&visible).is_empty()).then_some(0);
            panel.reveal = true;
            cx.notify();
        });
        Self {
            search,
            sections: Vec::new(),
            shortcuts: HashMap::new(),
            selected: None,
            reveal: false,
            menu: None,
            hovered: None,
            more_open: false,
            scroll: ScrollHandle::new(),
            width: crate::CUSTOMIZE_W,
            max_height: None,
            _search_changed: search_changed,
        }
    }

    /// Al abrir: buscador vacío, sin selección y con lo que haya hoy en los
    /// niveles de la pill y en los atajos.
    pub(crate) fn reset(&mut self, layout: &Layout, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.clear(cx));
        self.sections = sections_for(&layout.ring, &layout.more);
        self.shortcuts = load_shortcuts();
        self.selected = None;
        self.reveal = false;
        self.hovered = None;
        self.more_open = false;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// La herramienta bajo el cursor (la pill mira además que el cursor siga
    /// en la tarjeta: el aviso de que salió puede no llegar).
    pub(crate) fn hovered_tool(&self) -> Option<usize> {
        self.hovered
    }

    /// La herramienta está entre las propias (la tira, con notch).
    pub(crate) fn in_strip(&self, tool: usize) -> bool {
        self.sections.iter().any(|(group, entries)| *group == Group::Strip && entries.contains(&Entry::Tool(tool)))
    }

    /// Lo que se ve sin buscar: sin notch, con «Más herramientas» plegado.
    fn arranged(&self) -> Sections {
        match self.menu {
            Some(_) => fold_more(&self.sections, self.more_open),
            None => self.sections.clone(),
        }
    }

    /// Abre una entrada; la ficha de «Más» solo despliega o pliega.
    fn activate(&mut self, entry: Entry, cx: &mut Context<Self>) {
        match entry {
            Entry::More(open) => {
                self.more_open = !open;
                self.selected = None;
                cx.notify();
            }
            entry => cx.emit(HomeEvent::Open(entry)),
        }
    }

    /// Lo que cambia arriba sin notch. La primera vez suma Novedades y salir.
    pub(crate) fn set_menu(&mut self, menu: Option<MenuStatus>, cx: &mut Context<Self>) {
        if let Some((_, entries)) = self.sections.iter_mut().find(|(group, _)| *group == Group::App) {
            *entries = match menu {
                Some(_) => vec![Entry::Settings, Entry::WhatsNew, Entry::Quit],
                None => vec![Entry::Settings],
            };
        }
        if self.menu != menu {
            self.menu = menu;
            cx.notify();
        }
    }

    pub fn desired_height(&self) -> f32 {
        let tools = content_height(&self.arranged(), columns(self.width));
        let height = match &self.menu {
            // El pie habla del notch: sin él no va.
            Some(menu) => tools + menu.height() - FOOT_H - FOOT_GAP,
            None => tools,
        };
        height.min(self.max_height.unwrap_or(f32::MAX))
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).text().to_string()
    }

    fn visible(&self, cx: &App) -> Sections {
        let query = self.query(cx);
        if query.trim().is_empty() {
            return self.arranged();
        }
        // Buscando, entre todas.
        filter_sections(&self.sections, &query, entry_name)
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(false, cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(true, cx);
    }

    fn move_selection(&mut self, forward: bool, cx: &mut Context<Self>) {
        let len = flatten(&self.visible(cx)).len();
        self.selected = step(self.selected, forward, len);
        self.reveal = true;
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let entries = flatten(&self.visible(cx));
        if let Some(&entry) = self.selected.and_then(|index| entries.get(index)) {
            self.activate(entry, cx);
        }
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(HomeEvent::Close);
    }

    /// La franja de arriba: la cara (que la pill dibuja encima) y el buscador.
    fn band(&self, colors: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(BAND_H))
            .flex_none()
            .flex()
            .items_center()
            .mark_gap("home-mark", cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(HomeEvent::Close)), SIDE)
            .child(match colors.m3 {
                Some(s) => crate::hover::m3_search_bar(&s, self.search.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .rounded_full()
                    .bg(colors.tile)
                    .child(svg().path("icons/search.svg").size(px(14.)).flex_none().text_color(colors.muted))
                    .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(16.)).child(self.search.clone()))
                    .into_any_element(),
            })
    }

    fn tile(&self, entry: Entry, index: usize, selected: bool, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (base, on) = (if selected { colors.tile_selected } else { colors.tile }, colors.text);
        let shortcut = match entry {
            Entry::Tool(tool) => self.shortcuts.get(&tool).cloned(),
            Entry::Settings | Entry::WhatsNew | Entry::Quit | Entry::More(_) => None,
        };
        let id: ElementId = ("home-tile", index).into();
        div()
            .id(id.clone())
            .flex_1()
            .min_w_0()
            .h(px(TILE_H))
            .pl(px(TILE_PAD_L))
            .pr(px(TILE_PAD_R))
            .flex()
            .items_center()
            .gap(px(TILE_GAP))
            .overflow_hidden()
            .cursor_pointer()
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| panel.activate(entry, cx)))
            .on_hover(cx.listener(move |panel, over: &bool, _, _| {
                let tool = match entry {
                    Entry::Tool(tool) => Some(tool),
                    _ => None,
                };
                if *over {
                    panel.hovered = tool;
                } else if panel.hovered == tool {
                    panel.hovered = None;
                }
            }))
            .child(
                div()
                    .size(px(ICON_BOX))
                    .flex_none()
                    .rounded(px(11.))
                    .bg(colors.icon_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().path(crate::icons::themed(entry_icon(entry))).size(px(18.)).text_color(colors.icon_fg)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(entry_name(entry)),
                    )
                    .children(shortcut.map(|keys| {
                        crate::peeks::tabular(div())
                            .truncate()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(colors.muted)
                            .child(keys)
                    })),
            )
            .fx(id, move |el, h| el.rounded(px(16.)).bg(crate::hover::m3_layer(base, on, h)))
            .into_any_element()
    }

    /// Los grupos con sus filas, en el orden de la grilla. Devuelve también en
    /// qué hijo del contenedor cae la fila de la selección.
    fn groups(&self, visible: &Sections, colors: &Palette, cx: &mut Context<Self>) -> (Vec<AnyElement>, Option<usize>) {
        let cols = columns(self.width);
        let mut children = Vec::new();
        let mut selected_child = None;
        let mut index = 0;
        for (group, entries) in visible {
            children.push(
                div()
                    .h(px(TITLE_H))
                    .flex_none()
                    .flex()
                    .items_end()
                    .pb(px(5.))
                    .px(px(TILE_PAD_L))
                    .type_emphasized(type_scale::LABEL_MEDIUM)
                    .text_color(colors.muted)
                    .child(group_title(*group, self.menu.is_some()))
                    .into_any_element(),
            );
            for row in entries.chunks(cols) {
                let mut tiles = Vec::with_capacity(cols);
                for &entry in row {
                    let selected = self.selected == Some(index);
                    if selected {
                        selected_child = Some(children.len());
                    }
                    tiles.push(self.tile(entry, index, selected, colors, cx));
                    index += 1;
                }
                // Las filas incompletas guardan el ancho de las columnas.
                tiles.extend((row.len()..cols).map(|_| div().flex_1().min_w_0().into_any_element()));
                children.push(div().flex().flex_none().gap(px(GAP)).mb(px(GAP)).children(tiles).into_any_element());
            }
        }
        (children, selected_child)
    }

    /// Grabar una reunión o, grabando, su reloj y detenerla.
    fn record_tile(&self, menu: &MenuStatus, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let live = matches!(menu.stage, Stage::Recording | Stage::Stopping);
        let busy = matches!(menu.stage, Stage::Starting | Stage::Stopping);
        let (bg, text, muted) = match (live, colors.m3) {
            (true, Some(s)) => (s.error_container, s.on_error_container, s.on_error_container),
            _ => (colors.tile_selected, colors.text, colors.muted),
        };
        let title = if live { menu.clock.clone() } else { t("pill.home.record").to_string() };
        let hint = match (live, &menu.error) {
            (true, _) => menu.title.clone(),
            (false, Some(error)) => error.clone(),
            (false, None) => t("pill.home.recordHint").to_string(),
        };
        let label = match menu.stage {
            Stage::Starting => t("pill.meetings.recorder.preparing"),
            Stage::Stopping => t("pill.meetings.pill.saving"),
            Stage::Recording => t("pill.home.stop"),
            Stage::Idle | Stage::Confirm => t("pill.meetings.pill.record"),
        };
        let button = gpui_m3::Button::new("home-record", label)
            .icon(if live { "icons/square.svg" } else { "icons/mic.svg" })
            .busy(busy);
        div()
            .h(px(RECORD_H))
            .flex_none()
            .mb(px(GAP))
            .pl(px(16.))
            .pr(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(20.))
            .bg(bg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(crate::peeks::tabular(div()).truncate().type_emphasized(type_scale::TITLE_MEDIUM).text_color(text).child(title))
                    .child(div().truncate().type_style(type_scale::BODY_SMALL).text_color(muted).child(hint)),
            )
            .child(if busy { button } else { button.on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(HomeEvent::Record))) })
            .into_any_element()
    }

    /// Un aviso de una línea con su acción.
    fn notice(
        &self,
        id: &'static str,
        icon: &'static str,
        text: String,
        action: &'static str,
        event: fn() -> HomeEvent,
        colors: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .h(px(NOTICE_H))
            .flex_none()
            .mb(px(GAP))
            .pl(px(16.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(16.))
            .bg(colors.tile)
            .child(svg().path(crate::icons::themed(icon)).size(px(18.)).flex_none().text_color(colors.text))
            .child(div().flex_1().min_w_0().truncate().type_style(type_scale::BODY_MEDIUM).text_color(colors.text).child(text))
            .child(
                gpui_m3::Button::new(id, action)
                    .tonal()
                    .size(gpui_m3::ButtonSize::Small)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(event()))),
            )
            .into_any_element()
    }

    /// Lo de arriba sin notch: grabar y lo que espera.
    fn menu_rows(&self, menu: &MenuStatus, colors: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if !menu.glance.is_empty() {
            rows.push(self.glance_row(&menu.glance, colors, cx));
        }
        if menu.can_record {
            rows.push(self.record_tile(menu, colors, cx));
        }
        if menu.agents > 0 {
            let text = match menu.agents {
                1 => t("pill.home.agentWaiting").to_string(),
                count => tf("pill.home.agentsWaiting", &[("count", &count)]),
            };
            rows.push(self.notice("home-agents", "icons/bot.svg", text, t("pill.tray.view"), || HomeEvent::Open(Entry::Tool(crate::AGENTES_TOOL)), colors, cx));
        }
        if menu.phone > 0 {
            let text = t("pill.home.phoneWaiting").to_string();
            rows.push(self.notice("home-phone", "icons/smartphone.svg", text, t("pill.tray.view"), || HomeEvent::Open(Entry::Tool(crate::CELULAR_TOOL)), colors, cx));
        }
        if let Some(version) = &menu.update {
            let text = tf("pill.tray.updateTitle", &[("version", version)]);
            rows.push(self.notice("home-update", "icons/download.svg", text, t("pill.tray.install"), || HomeEvent::Install, colors, cx));
        }
        rows
    }
}

impl HomePanel {
    /// Sin notch, lo que con él se veía al pasar por el tab: a la izquierda los
    /// anillos de uso y cuántos agentes trabajan (abre Agentes); a la derecha lo
    /// que suena, con su pausa (abre Ahora suena).
    fn glance_row(&self, glance: &Glance, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (base, on) = (colors.tile, colors.text);
        let agents = (!glance.usage.is_empty() || glance.working > 0).then(|| {
            let working = (glance.working > 0).then(|| {
                div()
                    .min_w_0()
                    .truncate()
                    .type_style(type_scale::BODY_SMALL)
                    .text_color(colors.muted)
                    .child(tf("pill.agentsList.working", &[("w", &glance.working)]))
            });
            div()
                .id("home-usage")
                .flex_1()
                .min_w_0()
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(6.))
                .overflow_hidden()
                .cursor_pointer()
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(HomeEvent::Open(Entry::Tool(crate::AGENTES_TOOL)))))
                .children(glance.usage.iter().take(GLANCE_RINGS).map(|ring| usage_ring(ring, colors)))
                .children(working)
                .fx("home-usage-fx", move |el, h| el.rounded(px(16.)).bg(crate::hover::m3_layer(base, on, h)))
        });
        let track = glance.track.as_ref().map(|track| {
            let icon = if track.playing { "icons/pause.svg" } else { "icons/play.svg" };
            div()
                .id("home-track")
                .flex_1()
                .min_w_0()
                .h_full()
                .pl(px(12.))
                .pr(px(6.))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(HomeEvent::Open(Entry::Tool(crate::MEDIA_TOOL)))))
                .child(svg().path(crate::icons::themed("icons/music-2.svg")).size(px(18.)).flex_none().text_color(colors.text))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().truncate().type_style(type_scale::LABEL_LARGE).text_color(colors.text).child(track.title.clone()))
                        .when(!track.artist.is_empty(), |el| {
                            el.child(div().truncate().type_style(type_scale::BODY_SMALL).text_color(colors.muted).child(track.artist.clone()))
                        }),
                )
                .child(gpui_m3::IconButton::new("home-track-toggle", icon).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(HomeEvent::MediaToggle);
                })))
                .fx("home-track-fx", move |el, h| el.rounded(px(16.)).bg(crate::hover::m3_layer(base, on, h)))
        });
        div()
            .h(px(GLANCE_H))
            .flex_none()
            .mb(px(GAP))
            .flex()
            .gap(px(GAP))
            .children(agents)
            .children(track)
            .into_any_element()
    }
}

/// Un anillo de uso: la peor ventana del agente, con su logo al centro.
fn usage_ring(ring: &UsageRing, colors: &Palette) -> gpui::Div {
    let (fraction, color) = (ring.fraction, ring.color);
    let track = colors.text.opacity(0.12);
    div()
        .relative()
        .size(px(GLANCE_RING))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            gpui::canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let c = bounds.center();
                    let (x, y) = (f32::from(c.x), f32::from(c.y));
                    let r = GLANCE_RING / 2.0 - 2.0;
                    if let Some(path) = crate::usage::arc(x, y, r, 1.0, 3.0) {
                        window.paint_path(path, track);
                    }
                    if let Some(path) = fraction.filter(|f| *f > 0.005).and_then(|f| crate::usage::arc(x, y, r, f, 3.0)) {
                        window.paint_path(path, color);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(svg().path(ring.logo).size(px(13.)).text_color(colors.text))
}

/// Los atajos de las herramientas que tienen, como se leen en este sistema.
fn load_shortcuts() -> HashMap<usize, String> {
    let Ok(dirs) = atic_core::AppDirs::new() else {
        return HashMap::new();
    };
    let config = atic_core::Config::load(&dirs.config_path());
    (0..pill_tools::COUNT)
        .filter_map(|tool| {
            shortcut_field(&config, tool).map(|keys| (tool, crate::dictation_settings::shortcut_label(keys)))
        })
        .collect()
}

impl Render for HomePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::current();
        self.search.update(cx, |input, cx| input.set_colors(colors.text, colors.muted, colors.text, cx));

        let visible = self.visible(cx);
        let body = if visible.is_empty() {
            match colors.m3 {
                Some(s) => crate::hover::m3_empty_state(&s, gpui_m3::ShapeName::Clover4, "icons/search.svg", t("pill.home.empty"))
                    .h(px(crate::hover::M3_EMPTY_H))
                    .flex_none()
                    .into_any_element(),
                None => div()
                    .h(px(crate::hover::M3_EMPTY_H))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(colors.muted)
                    .child(t("pill.home.empty"))
                    .into_any_element(),
            }
        } else {
            let (children, selected_child) = self.groups(&visible, &colors, cx);
            if std::mem::take(&mut self.reveal) {
                if let Some(child) = selected_child {
                    self.scroll.scroll_to_item(child);
                }
            }
            div().flex().flex_col().children(children).into_any_element()
        };

        // Buscando, solo los resultados.
        let menu_rows = match &self.menu {
            Some(menu) if self.query(cx).trim().is_empty() => self.menu_rows(&menu.clone(), &colors, cx),
            _ => Vec::new(),
        };
        div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::dismiss))
            .size_full()
            .flex()
            .flex_col()
            .font_family(crate::fonts::UI)
            .text_color(colors.text)
            .child(self.band(&colors, cx))
            .when(!menu_rows.is_empty(), |el| {
                el.child(div().flex_none().flex().flex_col().mt(px(BODY_TOP)).px(px(SIDE)).children(menu_rows))
            })
            .child(
                div()
                    .id("home-scroll")
                    .flex_1()
                    .min_h_0()
                    .mt(px(BODY_TOP))
                    .px(px(SIDE))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            // El pie habla del notch: sin él, solo el aire de abajo.
            .child(if self.menu.is_some() {
                div().flex_none().h(px(PAD_BOTTOM))
            } else {
                div()
                    .flex_none()
                    .h(px(FOOT_H))
                    .mx(px(SIDE))
                    .mt(px(FOOT_GAP))
                    .mb(px(PAD_BOTTOM))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(14.))
                    .bg(colors.foot_bg)
                    .child(svg().path("icons/mouse-pointer-2.svg").size(px(14.)).flex_none().text_color(colors.muted))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(colors.muted)
                            .child(t("pill.home.hintHover")),
                    )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

/// Lo que mide una ficha de ancho, con `cols` columnas en `width`.
fn tile_width(width: f32, cols: usize) -> f32 {
    (width - SIDE * 2.0 - GAP * (cols as f32 - 1.0)) / cols as f32
}

/// Lo que le queda al nombre dentro de la ficha.
fn name_room(tile_w: f32) -> f32 {
    tile_w - TILE_PAD_L - ICON_BOX - TILE_GAP - TILE_PAD_R
}


    fn name(entry: Entry) -> String {
        match entry {
            Entry::Tool(0) => "Reuniones".into(),
            Entry::Tool(1) => "Portapapeles".into(),
            Entry::Tool(5) => "Capturas".into(),
            Entry::Tool(9) => "Música".into(),
            Entry::Tool(other) => format!("Herramienta {other}"),
            Entry::Settings => "Ajustes".into(),
            Entry::WhatsNew => "Novedades".into(),
            Entry::Quit => "Salir".into(),
            Entry::More(_) => "Más".into(),
        }
    }

    #[test]
    fn groups_follow_the_strip_order_then_more_then_atic() {
        let sections = sections_for(&[5, 1, 0], &[9]);
        let groups: Vec<Group> = sections.iter().map(|(group, _)| *group).collect();
        assert_eq!(groups, [Group::Strip, Group::More, Group::App]);
        assert_eq!(sections[0].1, [Entry::Tool(5), Entry::Tool(1), Entry::Tool(0)]);
        assert_eq!(sections[1].1, [Entry::Tool(9)]);
        assert_eq!(sections[2].1, [Entry::Settings]);
    }

    #[test]
    fn without_the_notch_more_tools_fold_behind_a_tile() {
        let sections = sections_for(&[5, 1], &[9, 4]);
        let folded = fold_more(&sections, false);
        assert_eq!(folded[0], (Group::Strip, vec![Entry::Tool(5), Entry::Tool(1), Entry::More(false)]));
        assert!(folded.iter().all(|(group, _)| *group != Group::More));
        // Abiertas, la ficha queda en su lugar y dice «Menos».
        let open = fold_more(&sections, true);
        assert_eq!(open[0].1.last(), Some(&Entry::More(true)));
        assert_eq!(open[1], (Group::More, vec![Entry::Tool(9), Entry::Tool(4)]));
        // Sin nada más, no hay ficha; sin propias, la ficha va sola.
        assert_eq!(fold_more(&sections_for(&[1], &[]), false), sections_for(&[1], &[]));
        assert_eq!(fold_more(&sections_for(&[], &[9]), false)[0], (Group::Strip, vec![Entry::More(false)]));
    }

    #[test]
    fn an_empty_more_leaves_no_orphan_title() {
        let groups: Vec<Group> = sections_for(&[1], &[]).iter().map(|(group, _)| *group).collect();
        assert_eq!(groups, [Group::Strip, Group::App]);
    }

    #[test]
    fn filter_ignores_case_and_accents() {
        assert!(matches("Música", "musica"));
        assert!(matches("Reuniones", "REUNI"));
        assert!(matches("Portapapeles", "  papel "));
        assert!(!matches("Capturas", "pegar"));
        assert!(matches("Ajustes", ""));
    }

    #[test]
    fn filter_keeps_the_order_and_drops_empty_groups() {
        let sections = sections_for(&[5, 1, 0], &[9]);
        let found = filter_sections(&sections, "mus", name);
        assert_eq!(found, vec![(Group::More, vec![Entry::Tool(9)])]);
        let found = filter_sections(&sections, "r", name);
        // El orden de la tira, no el alfabético; «Música» no lleva «r».
        assert_eq!(flatten(&found), [Entry::Tool(5), Entry::Tool(1), Entry::Tool(0)]);
        assert!(filter_sections(&sections, "zzz", name).is_empty());
    }

    #[test]
    fn settings_are_found_by_name() {
        let found = filter_sections(&sections_for(&[1], &[]), "ajuste", name);
        assert_eq!(flatten(&found), [Entry::Settings]);
    }

    #[test]
    fn arrows_stop_at_the_ends() {
        assert_eq!(step(None, true, 3), Some(0));
        assert_eq!(step(None, false, 3), Some(2));
        assert_eq!(step(Some(0), false, 3), Some(0));
        assert_eq!(step(Some(1), true, 3), Some(2));
        assert_eq!(step(Some(2), true, 3), Some(2));
        assert_eq!(step(Some(7), true, 3), Some(2));
        assert_eq!(step(Some(7), false, 3), Some(1));
        assert_eq!(step(Some(0), true, 0), None);
    }

    #[test]
    fn three_columns_in_the_panel_and_two_on_a_side() {
        assert_eq!(columns(crate::CUSTOMIZE_W), 3);
        assert_eq!(columns(380.0), 2);
        assert_eq!(columns(100.0), 2);
    }

    /// Medidas del nombre a 13 px semibold (SF, CoreText): «Portapapeles» y los
    /// demás nombres de las herramientas caben en la ficha; «Mouse compartido»
    /// (118 px) no y trunca.
    #[test]
    fn long_names_fit_or_truncate() {
        let room = name_room(tile_width(crate::CUSTOMIZE_W, columns(crate::CUSTOMIZE_W)));
        assert!(room > 83.6 + 2.0, "Portapapeles necesita 83,6 px y hay {room}");
        assert!(room < 118.0);
        let side = name_room(tile_width(380.0, columns(380.0)));
        assert!(side > 118.0, "en un costado «Mouse compartido» entra: {side}");
    }

    #[test]
    fn height_grows_by_rows_not_by_tools() {
        let two_rows = content_height(&sections_for(&[0, 1, 2, 3], &[]), 3);
        let same_rows = content_height(&sections_for(&[0, 1, 2, 3, 4, 5], &[]), 3);
        let three_rows = content_height(&sections_for(&[0, 1, 2, 3, 4, 5, 6], &[]), 3);
        assert_eq!(two_rows, same_rows);
        assert!(three_rows > two_rows);
        // Con «Más» hay un rótulo y una fila más.
        assert!(content_height(&sections_for(&[0], &[1]), 3) > content_height(&sections_for(&[0], &[]), 3));
    }

    #[test]
    fn without_the_notch_the_top_grows_with_what_waits() {
        let idle = MenuStatus {
            can_record: true,
            stage: Stage::Idle,
            clock: String::new(),
            title: String::new(),
            error: None,
            update: None,
            agents: 0,
            phone: 0,
            glance: Glance::default(),
        };
        assert_eq!(idle.height(), RECORD_H + GAP);
        // El uso de los agentes o lo que suena suman su fila.
        let track = TrackGlance { title: "Canción".into(), artist: String::new(), playing: true };
        let playing = MenuStatus { glance: Glance { track: Some(track), ..Glance::default() }, ..idle.clone() };
        assert_eq!(playing.height(), idle.height() + GLANCE_H + GAP);
        // Tres agentes son un solo aviso; la versión nueva, otro.
        let waiting = MenuStatus { agents: 3, update: Some("1.0.0".into()), ..idle.clone() };
        assert_eq!(waiting.height(), idle.height() + 2.0 * (NOTICE_H + GAP));
        assert_eq!(MenuStatus { can_record: false, ..idle }.height(), 0.0);
    }

    #[test]
    fn only_tools_with_a_shortcut_show_one() {
        let config = atic_core::Config::default();
        assert!(shortcut_field(&config, crate::CLIPBOARD_TOOL).is_some());
        assert!(shortcut_field(&config, crate::capture::TOOL).is_some());
        assert!(shortcut_field(&config, crate::POMODORO_TOOL).is_none());
        assert!(shortcut_field(&config, crate::SISTEMA_TOOL).is_none());
        let blank = atic_core::Config { clipboard_shortcut: "  ".into(), ..config };
        assert!(shortcut_field(&blank, crate::CLIPBOARD_TOOL).is_none());
    }
}
