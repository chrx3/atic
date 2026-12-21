//! La ventana de Ajustes: una sección por tema, con la lista a la izquierda.
//!
//! Angosta (menos de `SIDEBAR_MIN_W`), la lista pasa a ser una fila de
//! pestañas arriba. Cada sección es su propia vista (`appearance.rs`) o una
//! función que arma su contenido; para agregar una, basta con sumarla a
//! `Section` y a `Section::ALL`.
//!
//! Se abre desde «Ajustes» en el inicio de la pill (clic en la cara), el menú
//! de la app, el lanzador, Personalizar o con `PILL_OPEN=settings`.

use std::path::PathBuf;

use gpui::{
    div, prelude::*, px, size, svg, AnyView, App, Bounds, ClickEvent, Context, Entity, Hsla,
    SharedString, Window, WindowBounds, WindowKind, WindowOptions,
};

use crate::appearance::AppearancePane;
use crate::general_settings::{CapturesPane, GeneralPane, LauncherPane};
use crate::dictation_settings::{self, DictationPane};
use crate::pill_settings::{self, ClipboardPane, PillPane};
use crate::kit::chrome;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

const WINDOW_W: f32 = 860.0;
const WINDOW_H: f32 = 720.0;
const TOP_H: f32 = 44.0;
const GUTTER: f32 = 22.0;
const SIDEBAR_W: f32 = 210.0;
/// Por debajo de este ancho la lista de secciones va arriba, en fila.
const SIDEBAR_MIN_W: f32 = 700.0;
/// El contenido no se estira más que esto en ventanas anchas.
const CONTENT_MAX_W: f32 = 640.0;
/// El alto de una entrada de la lista (`NavItem` normal): la píldora que se desliza
/// tiene sus mismas puntas.
const NAV_ITEM_H: f32 = 40.0;

// Los colores son los del tema (`theme`): cambian con él.
pub(crate) use crate::theme::{AMBER, FAINT, FILL, INK, MUTED, SURFACE, TEXT};
pub(crate) const TRACK: u32 = crate::theme::SURFACE_ON;

pub(crate) fn hsla(color: u32) -> Hsla {
    crate::theme::hsla(color)
}

/// La guía de primera vez de Ajustes (`coach.rs`).
pub(crate) static GUIDE: crate::coach::Guide = crate::coach::Guide {
    id: "settings",
    marks: &[
        crate::coach::Mark { anchor: "settings.nav", title: "pill.coach.settings.nav.title", body: "pill.coach.settings.nav.body" },
        crate::coach::Mark { anchor: "settings.content", title: "pill.coach.settings.content.title", body: "pill.coach.settings.content.body" },
        crate::coach::Mark { anchor: "settings.shortcuts", title: "pill.coach.settings.shortcuts.title", body: "pill.coach.settings.shortcuts.body" },
        crate::coach::Mark { anchor: "settings.guides", title: "pill.coach.settings.guides.title", body: "pill.coach.settings.guides.body" },
    ],
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    General,
    Appearance,
    Pill,
    Clipboard,
    Dictation,
    Meetings,
    Captures,
    Launcher,
    Shortcuts,
    Agents,
    Phone,
    /// El mouse y el teclado compartidos con otro computador (`computers.rs`).
    Computers,
    /// «Cuando pase X, haz Y» sobre las acciones de Atic (`automations.rs`).
    Automations,
    /// Los permisos de privacidad de macOS.
    Permissions,
    /// Guías con el cursor de ejemplo sobre la pill (`onboarding::guides`).
    Guides,
    About,
}

impl Section {
    #[cfg(target_os = "macos")]
    pub(crate) const ALL: [Section; 16] = [
        Section::General,
        Section::Permissions,
        Section::Appearance,
        Section::Pill,
        Section::Clipboard,
        Section::Dictation,
        Section::Meetings,
        Section::Captures,
        Section::Launcher,
        Section::Shortcuts,
        Section::Agents,
        Section::Phone,
        Section::Computers,
        Section::Automations,
        Section::Guides,
        Section::About,
    ];

    #[cfg(not(target_os = "macos"))]
    pub(crate) const ALL: [Section; 15] = [
        Section::General,
        Section::Appearance,
        Section::Pill,
        Section::Clipboard,
        Section::Dictation,
        Section::Meetings,
        Section::Captures,
        Section::Launcher,
        Section::Shortcuts,
        Section::Agents,
        Section::Phone,
        Section::Computers,
        Section::Automations,
        Section::Guides,
        Section::About,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Section::General => crate::i18n::t("settings.nav.general"),
            Section::Captures => crate::i18n::t("settings.nav.captures"),
            Section::Launcher => crate::i18n::t("settings.nav.launcher"),
            Section::Shortcuts => crate::i18n::t("settings.nav.shortcuts"),
            Section::Agents => crate::i18n::t("settings.nav.agents"),
            Section::Phone => crate::i18n::t("settings.nav.phone"),
            Section::Computers => crate::i18n::t("pill.kvm.nav"),
            Section::Automations => crate::i18n::t("pill.automations.nav"),
            Section::Appearance => crate::i18n::t("settings.appearance.title"),
            Section::Pill => crate::i18n::t("settings.nav.pill"),
            Section::Clipboard => crate::i18n::t("settings.phone.clipboard"),
            Section::Dictation => crate::i18n::t("settings.nav.dictation"),
            Section::Meetings => crate::i18n::t("settings.nav.meetings"),
            Section::Permissions => crate::i18n::t("pill.settings.navPermissions"),
            Section::Guides => crate::i18n::t("pill.settings.navGuides"),
            Section::About => crate::i18n::t("pill.settings.navAbout"),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Section::General => crate::i18n::t("pill.settings.generalHint"),
            Section::Captures => crate::i18n::t("pill.settings.capturesHint"),
            Section::Launcher => crate::i18n::t("pill.settings.launcherHint"),
            Section::Shortcuts => crate::i18n::t("settings.shortcuts.title"),
            Section::Agents => crate::i18n::t("settings.agents.aticMcpTitle"),
            Section::Phone => crate::i18n::t("pill.phone.sectionHint"),
            Section::Computers => crate::i18n::t("pill.kvm.sectionHint"),
            Section::Automations => crate::i18n::t("pill.automations.hint"),
            Section::Appearance => crate::i18n::t("pill.settings.appearanceHint"),
            Section::Pill => crate::i18n::t("pill.settings.pillHint"),
            Section::Clipboard => crate::i18n::t("pill.settings.clipboardHint"),
            Section::Dictation => crate::i18n::t("pill.settings.sharedHint"),
            Section::Meetings => crate::i18n::t("pill.settings.sharedHint"),
            Section::Permissions => crate::i18n::t("pill.settings.permissionsHint"),
            Section::Guides => crate::i18n::t("pill.settings.guidesHint"),
            Section::About => crate::i18n::t("pill.settings.aboutHint"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::General => "icons/settings-2.svg",
            Section::Captures => "icons/scan.svg",
            Section::Launcher => "icons/search.svg",
            Section::Shortcuts => "icons/type.svg",
            Section::Agents => "icons/bot.svg",
            Section::Phone => "icons/laptop.svg",
            Section::Computers => "icons/mouse.svg",
            Section::Automations => "icons/play.svg",
            Section::Appearance => "icons/sparkles.svg",
            Section::Pill => "icons/layers.svg",
            Section::Clipboard => "icons/clipboard.svg",
            Section::Dictation => "icons/mic.svg",
            Section::Meetings => "icons/audio-waveform.svg",
            Section::Permissions => "icons/lock.svg",
            Section::Guides => "icons/sparkles.svg",
            Section::About => "icons/circle-dot.svg",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Section::General => "settings-general",
            Section::Captures => "settings-captures",
            Section::Launcher => "settings-launcher",
            Section::Shortcuts => "settings-shortcuts",
            Section::Agents => "settings-agents",
            Section::Phone => "settings-phone",
            Section::Computers => "settings-computers",
            Section::Automations => "settings-automations",
            Section::Appearance => "settings-appearance",
            Section::Pill => "settings-pill",
            Section::Clipboard => "settings-clipboard",
            Section::Dictation => "settings-dictation",
            Section::Meetings => "settings-meetings",
            Section::Permissions => "settings-permissions",
            Section::Guides => "settings-guides",
            Section::About => "settings-about",
        }
    }
}

/// Abre los Ajustes, o los trae al frente si ya están abiertos.
pub fn open(cx: &mut App) {
    let existing = cx.windows().into_iter().find_map(|w| w.downcast::<SettingsView>());
    if let Some(handle) = existing {
        if handle
            .update(cx, |_, window, _| {
                // En macOS, `activate_window` con la app inactiva traba a GPUI: ahí
                // alcanza con `bring_to_front`.
                if crate::win::FOCUS_ON_OPEN {
                    window.activate_window();
                }
                crate::win::bring_to_front(window);
            })
            .is_ok()
        {
            return;
        }
    }
    let options = WindowOptions {
        titlebar: Some(chrome::titlebar(crate::i18n::t("pill.settings.windowTitle"), TOP_H)),
        window_min_size: Some(size(px(420.), px(520.))),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(WINDOW_W), px(WINDOW_H)),
            cx,
        ))),
        focus: crate::win::FOCUS_ON_OPEN,
        show: true,
        kind: WindowKind::Normal,
        // Sin el tope de 30 fps de GPUI 0.3 para ventanas inactivas (ver main.rs).
        inactive_frame_interval: None,
        ..Default::default()
    };
    let opened = cx.open_window_sync(options, |window, cx| {
        chrome::setup(window);
        cx.new(SettingsView::new)
    });
    match opened {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
        }
        Err(error) => eprintln!("ajustes: no se pudo abrir la ventana: {error}"),
    }
}

/// Abre los Ajustes en una sección (los trae al frente si ya están abiertos).
/// Llamarlo con `cx.defer` desde dentro de la ventana de Ajustes.
pub fn open_at(section: Section, cx: &mut App) {
    open(cx);
    if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<SettingsView>()) {
        let _ = handle.update(cx, |view, _, cx| view.select(section, cx));
    }
}

pub struct SettingsView {
    section: Section,
    appearance: Entity<AppearancePane>,
    /// Se crean al elegir la sección: Reuniones pide la lista de modelos a
    /// la red, y nada de eso hace falta para ver la Apariencia.
    pill: Entity<PillPane>,
    clipboard: Option<Entity<ClipboardPane>>,
    dictation: Option<Entity<DictationPane>>,
    meetings: Option<AnyView>,
    general: Option<Entity<GeneralPane>>,
    captures: Option<Entity<CapturesPane>>,
    launcher: Option<Entity<LauncherPane>>,
    shortcuts: Option<Entity<crate::shortcuts_settings::ShortcutsPane>>,
    agents: Option<Entity<crate::agents_settings::AgentsPane>>,
    phone: Option<Entity<crate::phone_settings::PhonePane>>,
    computers: Option<Entity<crate::computers_settings::ComputersPane>>,
    automations: Option<Entity<crate::automations_settings::AutomationsPane>>,
    /// El material del sistema puesto detrás (`theme::sync_backdrop`).
    backdrop: Option<bool>,
    /// La píldora de la sección elegida, que se desliza entre las entradas.
    glide: crate::glide::GlideState,
    /// Cuántas veces se cambió de sección: cada cambio hace entrar la nueva (`enter`).
    entered: u64,
}

impl SettingsView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            section: Section::General,
            appearance: cx.new(|_| AppearancePane::default()),
            pill: cx.new(|_| PillPane::new()),
            clipboard: None,
            dictation: None,
            meetings: None,
            general: crate::general_settings::general_pane(cx),
            captures: None,
            launcher: None,
            shortcuts: None,
            agents: None,
            phone: None,
            computers: None,
            automations: None,
            backdrop: None,
            glide: crate::glide::state(),
            entered: 0,
        }
    }

    fn select(&mut self, section: Section, cx: &mut Context<Self>) {
        match section {
            Section::Clipboard if self.clipboard.is_none() => self.clipboard = pill_settings::clipboard_pane(cx),
            Section::Dictation if self.dictation.is_none() => self.dictation = dictation_settings::pane(cx),
            Section::Meetings if self.meetings.is_none() => self.meetings = crate::meetings::settings_pane(cx),
            Section::General if self.general.is_none() => self.general = crate::general_settings::general_pane(cx),
            Section::Captures if self.captures.is_none() => self.captures = crate::general_settings::captures_pane(cx),
            Section::Launcher if self.launcher.is_none() => self.launcher = crate::general_settings::launcher_pane(cx),
            Section::Shortcuts if self.shortcuts.is_none() => self.shortcuts = crate::shortcuts_settings::shortcuts_pane(cx),
            Section::Agents if self.agents.is_none() => self.agents = Some(crate::agents_settings::agents_pane(cx)),
            Section::Phone if self.phone.is_none() => self.phone = Some(crate::phone_settings::phone_pane(cx)),
            Section::Computers if self.computers.is_none() => self.computers = Some(crate::computers_settings::computers_pane(cx)),
            Section::Automations if self.automations.is_none() => self.automations = Some(crate::automations_settings::automations_pane(cx)),
            _ => {}
        }
        if section != self.section {
            self.entered += 1;
        }
        self.section = section;
        cx.notify();
    }

    fn top_bar(&self, maximized: bool) -> impl IntoElement {
        div()
            .h(px(TOP_H))
            .flex_none()
            .pl(px(GUTTER - 6.0))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(chrome::lights())
            .child(chrome::logo(24.0))
            .child(div().type_style(type_scale::TITLE_MEDIUM).child(crate::i18n::t("chrome.settings")))
            .child(chrome::drag(TOP_H))
            .child(crate::coach::help_button(&GUIDE, px(32.)))
            .child(chrome::controls(maximized, TOP_H))
            .pr(px(crate::theme::own_corner_inset()))
    }

    /// Una entrada de la lista (o de la fila de pestañas, si `compact`).
    fn nav_item(&self, section: Section, compact: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let selected = self.section == section;
        let on_click = cx.listener(move |view, _: &ClickEvent, _, cx| view.select(section, cx));
        // Angosta, una fila de chips de filtro.
        if compact {
            return gpui_m3::Chip::new(section.id(), section.label())
                .icon(section.icon())
                .filter(selected)
                .on_click(on_click)
                .into_any_element();
        }
        // El cajón de navegación de gpui-m3 sin su propio indicador: lo pone la píldora
        // que se desliza entre las entradas (`nav_glide`), como en la barra de Atic Code.
        div()
            .relative()
            .child(crate::glide::mark(self.glide.clone(), section as u64))
            .child(
                gpui_m3::NavItem::new(section.id(), section.label())
                    .icon(section.icon())
                    .indicator(false)
                    // 40 px: el área de clic mínima de M3 (antes 34).
                    .height(px(NAV_ITEM_H))
                    .selected(selected)
                    .on_click(on_click),
            )
            .into_any_element()
    }

    /// La píldora de la sección elegida, bajo las entradas de la lista: viaja de una a
    /// otra y se asienta (solo pide cuadros mientras se mueve; con movimiento reducido,
    /// salta).
    fn nav_glide(&self, cx: &App) -> gpui::AnyElement {
        let fill = gpui_m3::Theme::of(cx).secondary_container;
        let look = crate::glide::Look { fill, radius: NAV_ITEM_H / 2., edge: None };
        crate::glide::indicator(self.glide.clone(), Some(self.section as u64), look).into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.section {
            Section::Appearance => self.appearance.clone().into_any_element(),
            Section::Pill => self.pill.clone().into_any_element(),
            Section::Clipboard => pane_or_missing(&self.clipboard, cx),
            Section::Dictation => pane_or_missing(&self.dictation, cx),
            Section::Meetings => match &self.meetings {
                Some(pane) => pane.clone().into_any_element(),
                None => missing_data(cx),
            },
            Section::General => pane_or_missing(&self.general, cx),
            Section::Captures => pane_or_missing(&self.captures, cx),
            Section::Launcher => pane_or_missing(&self.launcher, cx),
            Section::Shortcuts => pane_or_missing(&self.shortcuts, cx),
            Section::Agents => pane_or_missing(&self.agents, cx),
            Section::Phone => pane_or_missing(&self.phone, cx),
            Section::Computers => pane_or_missing(&self.computers, cx),
            Section::Automations => pane_or_missing(&self.automations, cx),
            Section::Permissions => permissions(cx).into_any_element(),
            Section::Guides => crate::onboarding::guides(cx).into_any_element(),
            Section::About => about(cx).into_any_element(),
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::theme::sync_backdrop(window, &mut self.backdrop);
        let m3_scope = crate::theme::scope_m3(cx);
        // Compacta (M3): pestañas arriba. La lista al lado sale dentro de la mediana, desde
        // `SIDEBAR_MIN_W`.
        let wide = crate::theme::WindowClass::of(window) != crate::theme::WindowClass::Compact
            && f32::from(window.viewport_size().width) >= SIDEBAR_MIN_W;
        let section = self.section;

        // Un scroll por sección: al cambiar, la nueva empieza arriba (antes
        // heredaba el desplazamiento de la anterior y saltaba al entrar).
        let scroll = window
            .use_keyed_state(SharedString::from(format!("settings-scroll-{}", section.id())), cx, |_, _| {
                gpui::ScrollHandle::new()
            })
            .read(cx)
            .clone();
        let content = div()
            .id(SharedString::from(format!("settings-content-{}", section.id())))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .px(px(GUTTER))
            .pt(px(if wide { 10. } else { 4. }))
            .pb(px(GUTTER))
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(
                        div()
                            .flex().mb(px(8.))
                            .items_center()
                            .gap(px(16.))
                            .children(section_badge(section))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            // El titular de la sección es lo que manda en la vista: enfatizado, un nivel bajo el
                                            // de la guía móvil (Ajustes es densa).
                                            .type_emphasized(type_scale::HEADLINE_SMALL)
                                            .child(section.label()),
                                    )
                                    .child(
                                        div()
                                            .text_color(hsla(MUTED))
                                            .type_style(type_scale::BODY_MEDIUM)
                                            .child(section.hint()),
                                    ),
                            ),
                    )
                    .child(self.body(cx))
                    .map(|el| enter(el, self.entered, window, cx)),
            );
        // La barra flota sobre el contenido: sin ella no se notaba que había
        // más abajo.
        let content = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(content)
            .child(gpui_m3::Scrollbar::new(
                SharedString::from(format!("settings-scrollbar-{}", section.id())),
                scroll,
            ));

        let nav: Vec<_> = Section::ALL
            .iter()
            .map(|&s| {
                let item = self.nav_item(s, !wide, cx);
                match s {
                    Section::Shortcuts => crate::coach::anchor("settings.shortcuts", item),
                    Section::Guides => crate::coach::anchor("settings.guides", item),
                    _ => item,
                }
            })
            .collect();
        let main = if wide {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(crate::coach::anchor(
                    "settings.nav",
                    div()
                        .w(px(SIDEBAR_W))
                        .flex_none()
                        .px(px(12.))
                        .pt(px(10.))
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(self.nav_glide(cx))
                        .children(nav),
                ))
                .child(crate::coach::anchor("settings.content", crate::theme::own_pane(content, false)))
        } else {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(crate::coach::anchor(
                    "settings.nav",
                    div()
                        .id("settings-tabs")
                        .flex_none()
                        .px(px(GUTTER - 8.0))
                        .pb(px(10.))
                        .flex()
                        .gap(px(4.))
                        .overflow_x_scroll()
                        .children(nav),
                ))
                .child(crate::coach::anchor("settings.content", crate::theme::own_pane(content, true)))
        };
        let coach = crate::coach::overlay(&GUIDE, window, cx);

        div()
            .size_full()
            .flex()
            .flex_col()
            .map(|el| crate::theme::window_frame(el, window))
            .bg(crate::theme::window_bg())
            .font_family(crate::theme::font())
            .text_color(hsla(TEXT))
            .child(self.top_bar(window.is_maximized()))
            .child(main)
            .child(crate::appearance::reveal_layer(window))
            .children(coach)
            .children(m3_scope)
    }
}

// --- Piezas comunes de las secciones -----------------------------------------------

/// Un grupo de ajustes sobre su propio fondo.
pub(crate) fn card() -> gpui::Div {
    // Un grupo de lista segmentada de M3 (como `ListGroup`); cada hijo, su propia baldosa.
    let tile = crate::theme::expressive().map_or_else(|| hsla(SURFACE), |t| tile_bg(&t));
    segmented_group(div().px(px(16.)).py(px(12.)).flex().flex_col(), tile, 12.)
}

/// Expressive: el color de las baldosas de un grupo. En claro, la superficie
/// más clara que el fondo de la ventana; en oscuro, el contenedor alto, que
/// también se despega del fondo (como los ajustes de Android).
pub(crate) fn tile_bg(t: &crate::code::style::Tokens) -> Hsla {
    // En claro la ventana es `pane`: la baldosa es el contenedor de superficie.
    if t.light { t.bg } else { t.control }
}

/// Expressive: lo que va encima de una baldosa (un campo, un chip) y tiene que
/// distinguirse de ella.
pub(crate) fn on_tile_bg(t: &crate::code::style::Tokens) -> Hsla {
    t.control2
}

/// Expressive: pinta cada hijo de `el` como una baldosa de un grupo de lista
/// segmentada de M3: 2 px entre baldosas, esquinas de 16 por fuera del grupo y
/// de 4 por dentro. Las baldosas toman todo el ancho del grupo y `pad_y` más
/// arriba y abajo del hijo (el relleno que el grupo le da). Cada fila se arma
/// por su cuenta y no sabe si es la primera o la última: por eso las esquinas
/// se pintan aquí, con las medidas de los hijos ya ubicados.
pub(crate) fn segmented_group(el: gpui::Div, color: Hsla, pad_y: f32) -> gpui::Div {
    use gpui_m3::corner;
    use std::cell::RefCell;
    use std::rc::Rc;
    let placed: Rc<RefCell<Vec<Bounds<gpui::Pixels>>>> = Rc::default();
    let seen = placed.clone();
    el.gap(px(2. + pad_y * 2.))
        .on_children_prepainted(move |bounds, _, _| *seen.borrow_mut() = bounds)
        .child(
            gpui::canvas(
                |_, _, _| {},
                move |area, _, window, _| {
                    // El primero es este mismo lienzo; un hijo sin alto no lleva baldosa.
                    let rows: Vec<Bounds<gpui::Pixels>> =
                        placed.borrow().iter().skip(1).filter(|b| b.size.height > px(0.)).copied().collect();
                    let last = rows.len().saturating_sub(1);
                    for (ix, row) in rows.iter().enumerate() {
                        let top = if ix == 0 { corner::L } else { corner::XS };
                        let bottom = if ix == last { corner::L } else { corner::XS };
                        let tile = Bounds::new(
                            gpui::point(area.origin.x, row.origin.y - px(pad_y)),
                            size(area.size.width, row.size.height + px(pad_y * 2.)),
                        );
                        window.paint_quad(gpui::fill(tile, color).corner_radii(gpui::Corners {
                            top_left: top,
                            top_right: top,
                            bottom_right: bottom,
                            bottom_left: bottom,
                        }));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
}

/// Título, valor a la derecha, el control y una línea de ayuda, con la letra de las
/// listas de M3 (titular y texto de apoyo).
pub(crate) fn row(
    title: &'static str,
    hint: &'static str,
    value: Option<SharedString>,
    control: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(div().flex_1().min_w_0().text_color(hsla(TEXT)).type_style(type_scale::BODY_LARGE).child(title))
                .children(value.map(|value| {
                    div().flex_none().text_color(hsla(MUTED)).type_style(type_scale::LABEL_LARGE).child(value)
                })),
        )
        .child(control)
        .child(hint_text(hint))
}

/// El texto de apoyo de una fila: en el color secundario del tema (`on_surface_variant`),
/// que se lee sobre la baldosa en claro y en oscuro.
fn hint_text(hint: impl Into<SharedString>) -> gpui::Div {
    div().text_color(hsla(MUTED)).type_style(type_scale::BODY_MEDIUM).child(hint.into())
}

/// Título y ayuda a la izquierda y lo que va a la derecha (un interruptor, un botón).
fn trailing_row(title: impl Into<SharedString>, hint: impl Into<SharedString>, trailing: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .min_h(px(32.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_color(hsla(TEXT)).type_style(type_scale::BODY_LARGE).child(title.into()))
                .child(hint_text(hint)),
        )
        .child(div().flex_none().child(trailing))
}

/// Título y ayuda a la izquierda, el interruptor a la derecha.
pub(crate) fn switch_row(
    id: &'static str,
    title: &'static str,
    hint: &'static str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    trailing_row(title, hint, switch(id, on, on_click))
}

/// El interruptor de gpui-m3, con su propio clic y foco de teclado (`Switch::on_toggle`).
/// `on_click` recibe un `ClickEvent` vacío: quienes lo llaman solo invierten el valor.
pub(crate) fn switch(
    id: &'static str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    gpui_m3::Switch::new(id, on)
        .on_toggle(move |_, window, cx| on_click(&ClickEvent::default(), window, cx))
        .into_any_element()
}

/// Expressive: el ícono de la sección dentro de una forma de M3 propia de ella,
/// que respira hacia otra con el cursor encima.
fn section_badge(section: Section) -> Option<gpui::AnyElement> {
    use gpui_m3::ShapeName;
    let t = crate::theme::expressive()?;
    const SHAPES: [ShapeName; 6] = [
        ShapeName::Cookie9,
        ShapeName::Clover4,
        ShapeName::Sunny,
        ShapeName::Cookie6,
        ShapeName::Pentagon,
        ShapeName::SoftBurst,
    ];
    let ix = Section::ALL.iter().position(|&s| s == section).unwrap_or(0);
    Some(
        gpui_m3::Shape::new(SHAPES[ix % SHAPES.len()])
            .size(px(56.))
            .color(t.accent_soft)
            .breathe_on_hover(SharedString::from(format!("{}-badge", section.id())), ShapeName::Cookie12)
            .child(svg().path(section.icon()).size(px(24.)).text_color(t.on_accent_soft))
            .into_any_element(),
    )
}

/// La entrada del contenido al cambiar de sección. Las secciones son destinos paralelos, sin
/// orden entre ellas: M3 pide *fade through*, no eje compartido. La saliente ya no está (se
/// cambia de una), así que queda la mitad que entra: solo opacidad, con el resorte de efectos
/// (sin rebote), sin moverse; GPUI no escala, así que falta el 92 % → 100 % de la guía. Al abrir
/// la ventana no entra (`on_change` no anima el primer cuadro); con movimiento reducido, nada.
fn enter(el: gpui::Div, entered: u64, window: &mut Window, cx: &mut App) -> gpui::Div {
    use gpui_m3::motion::Enter;
    Enter::new("settings-enter").from(0., 0.).spring(gpui_m3::Spring::EFFECTS).on_change(entered).apply(el, window, cx)
}

/// Un botón de texto discreto: el tonal de gpui-m3.
pub(crate) fn text_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    gpui_m3::Button::new(id, label).tonal().on_click(on_click).into_any_element()
}

fn pane_or_missing<V: Render>(pane: &Option<Entity<V>>, cx: &mut Context<SettingsView>) -> gpui::AnyElement {
    match pane {
        Some(pane) => pane.clone().into_any_element(),
        None => missing_data(cx),
    }
}

/// Sin la carpeta de Atic no hay `config.json` que editar: un estado vacío con la acción de
/// volver a intentarlo (`select` crea la sección si ahora se puede).
fn missing_data(cx: &mut Context<SettingsView>) -> gpui::AnyElement {
    gpui_m3::EmptyState::new("settings-missing-data")
        .icon("folder")
        .text(crate::i18n::t("pill.settings.missingData"))
        .action(gpui_m3::Button::new("settings-missing-data-retry", crate::i18n::t("pill.settings.missingDataRetry")).tonal().on_click(
            cx.listener(|view, _: &ClickEvent, _, cx| view.select(view.section, cx)),
        ))
        .into_any_element()
}

/// Capas de estado de M3: el color del contenido con esta opacidad encima del contenedor
/// (hover 8 %, foco y apretado 10 %, arrastrado 16 %). Reemplazan, no se suman: apretado es
/// 10 %, no 8 + 10.
pub(crate) const STATE_HOVER: f32 = 0.08;
pub(crate) const STATE_PRESSED: f32 = 0.10;

/// La opacidad de la capa de estado de un control hecho a mano con `hover::fx`: la del hover
/// mientras el cursor está encima y la de apretado al apretar, sin sumarlas.
pub(crate) fn state_layer(h: &crate::hover::Hover) -> f32 {
    (STATE_HOVER * h.t).max(STATE_PRESSED * h.press)
}

/// Un control hecho a mano con foco de teclado (Tab; Enter o Espacio lo activan) y el aro de
/// foco de M3 alrededor de lo dibujado (`drawn`), no del área de clic (`hit`), que puede ser
/// más grande para llegar a los 40 px. `radius`: el de lo dibujado.
pub(crate) fn focus_target(
    id: &gpui::ElementId,
    hit: gpui::Stateful<gpui::Div>,
    drawn: gpui::Div,
    radius: gpui::Pixels,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Stateful<gpui::Div> {
    use gpui_m3::interaction;
    let (state, handle, visible) = interaction::use_focus(id, window, cx);
    let ring = interaction::focus_ring(id, visible, gpui::Corners::all(radius), window, cx);
    interaction::focusable(hit, &state, &handle).child(drawn.relative().children(ring))
}

// --- Acerca de ----------------------------------------------------------------------

/// Buscar e instalar actualizaciones (`updater.rs`).
fn updates(cx: &mut Context<SettingsView>) -> impl IntoElement {
    use crate::i18n::{t, tf};
    use crate::updater::{self, Status};
    let status = updater::status();
    let value: Option<SharedString> = match &status {
        Status::Checking => Some(t("about.checking").into()),
        Status::UpToDate => Some(t("about.upToDate").into()),
        Status::Available(update) => Some(tf("about.availableTitle", &[("version", &update.version)]).into()),
        Status::Installing => Some(t("about.installingBody").into()),
        Status::Failed(_) => Some(t("about.checkFailed").into()),
        Status::Unknown => None,
    };
    let control = match status {
        Status::Available(update) => div().flex().child(text_button(
            "settings-update-install",
            t("pill.settings.installUpdate"),
            cx.listener(move |_, _: &ClickEvent, _, cx| {
                let update = update.clone();
                cx.spawn(async move |view, cx| {
                    let restart = cx.background_spawn(async move { updater::install(&update) }).await;
                    let _ = view.update(cx, |_, cx| {
                        if restart {
                            // La versión nueva vuelve a Ajustes → Acerca de.
                            crate::restart::remember(crate::restart::Resume::Settings { section: "about".into() });
                            cx.quit();
                        } else {
                            cx.notify();
                        }
                    });
                })
                .detach();
                cx.notify();
            }),
        )),
        Status::Checking | Status::Installing => div(),
        _ => div().flex().child(text_button(
            "settings-update-check",
            t("about.check"),
            cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.spawn(async move |view, cx| {
                    cx.background_spawn(async { updater::check_now() }).await;
                    let _ = view.update(cx, |_, cx| cx.notify());
                })
                .detach();
                cx.notify();
            }),
        )),
    };
    row(t("about.updates"), t("pill.settings.updatesHint"), value, control)
}

fn data_dir() -> Option<PathBuf> {
    crate::paths::data_dir()
}

/// Un permiso por fila: para qué es, si está y el botón para pedirlo. Se
/// relee cada dos segundos mientras la sección está a la vista (se concede
/// en Ajustes del Sistema, fuera de la pill).
#[cfg(target_os = "macos")]
fn permissions(cx: &mut Context<SettingsView>) -> impl IntoElement {
    use crate::platform::permissions::{self, Permission, State};
    cx.spawn(async move |view, cx| {
        cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
        let _ = view.update(cx, |view, cx| {
            if view.section == Section::Permissions {
                cx.notify();
            }
        });
    })
    .detach();
    let holder: SharedString =
        crate::i18n::tf("pill.settings.permissionsHolder", &[("holder", &permissions::holder())]).into();
    let granted = Permission::ALL
        .into_iter()
        .fold(card(), |card, permission| {
            let state = permissions::state(permission);
            let value: SharedString = match state {
                State::Granted => crate::i18n::t("pill.settings.permGranted").into(),
                State::Denied => crate::i18n::t("pill.settings.permDenied").into(),
                State::NotAsked => crate::i18n::t("pill.settings.permNotAsked").into(),
            };
            let id: &'static str = match permission {
                Permission::Accessibility => "perm-accessibility",
                Permission::InputMonitoring => "perm-input",
                Permission::ScreenRecording => "perm-screen",
                Permission::Microphone => "perm-mic",
                Permission::SystemAudio => "perm-audio",
            };
            let control = if state == State::Granted {
                div().into_any_element()
            } else {
                let label = if state == State::NotAsked {
                    crate::i18n::t("pill.settings.permAsk")
                } else {
                    crate::i18n::t("pill.settings.permOpenSettings")
                };
                div()
                    .flex()
                    .child(text_button(id, label, move |_, _, _| permissions::request(permission)))
                    .into_any_element()
            };
            card.child(row(permission.title(), permission.why(), Some(value), control))
        })
        .child(hint_text(holder))
        .child(div().flex().child(text_button("perm-open-setup", crate::i18n::t("pill.settings.permStepByStep"), |_, _, cx| {
            crate::permission_setup::open(cx)
        })));
    div().flex().flex_col().gap(px(16.)).child(granted).child(apple_features(cx))
}

/// La voz de macOS y Apple Intelligence: no son permisos, pero también se
/// encienden en Ajustes del Sistema. Se relee cada tanto (la sección se redibuja
/// cada 2 s), así se ve el cambio al volver de activarlos.
#[cfg(target_os = "macos")]
fn apple_features(cx: &mut Context<SettingsView>) -> impl IntoElement {
    use crate::apple_settings::{self as apple, Action};
    apple::refresh_if_stale(cx);
    let snap = apple::snapshot();
    let speech = apple::speech_line(&snap);
    let ai = apple::intelligence_line(&snap);
    let control = |id: &'static str, action: Action, cx: &mut Context<SettingsView>| {
        if action == Action::None {
            div().into_any_element()
        } else {
            div().flex().child(text_button(id, action.label(), apple::on_action(action, cx))).into_any_element()
        }
    };
    let speech_control = control("apple-speech", speech.action, cx);
    let ai_control = control("apple-ai", ai.action, cx);
    card()
        .child(row(
            crate::i18n::t("pill.settings.macSpeech"),
            crate::i18n::t("pill.settings.macSpeechHint"),
            Some(speech.value.clone().into()),
            speech_control,
        ))
        .child(row(
            "Apple Intelligence",
            crate::i18n::t("pill.settings.appleAiHint"),
            Some(ai.value.clone().into()),
            ai_control,
        ))
        .when(!speech.ready || !ai.ready, |el| {
            let hint = if speech.ready { ai.hint.clone() } else { speech.hint.clone() };
            el.child(hint_text(hint))
        })
}

#[cfg(not(target_os = "macos"))]
fn permissions(_: &mut Context<SettingsView>) -> impl IntoElement {
    div()
}

fn about(cx: &mut Context<SettingsView>) -> impl IntoElement {
    let folder: SharedString = data_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_else(|| "—".into())
        .into();
    card()
        .child(row(
            crate::i18n::t("pill.settings.version"),
            crate::i18n::t("pill.settings.versionHint"),
            Some(crate::updater::VERSION.into()),
            div(),
        ))
        // Lo que trajo cada versión, la misma ventana que sale al actualizar.
        // Como la carpeta de datos: el texto a la izquierda y el botón al lado.
        .child(trailing_row(
            crate::i18n::t("pill.whatsNew.title"),
            crate::i18n::t("pill.settings.whatsNewHint"),
            text_button("settings-whats-new", crate::i18n::t("pill.settings.whatsNewOpen"), |_, _, cx| crate::whats_new::open(cx)),
        ))
        // La pill de desarrollo de macOS no se actualiza desde el release.
        .when(crate::updater::supported(), |el| el.child(updates(cx)))
        .child(switch_row(
            "settings-headcount",
            crate::i18n::t("pill.settings.headcount"),
            crate::i18n::t("pill.settings.headcountHint"),
            crate::headcount::on(),
            cx.listener(|_, _: &ClickEvent, _, cx| {
                crate::headcount::answer(!crate::headcount::on());
                cx.notify();
            }),
        ))
        .child(trailing_row(
            crate::i18n::t("settings.data.folder"),
            folder,
            text_button("settings-open-folder", crate::i18n::t("page.common.open"), |_, _, _| {
                if let Some(dir) = data_dir() {
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = crate::paths::open(&dir);
                }
            }),
        ))
        .child(trailing_row(
            crate::i18n::t("pill.settings.aboutGithub"),
            crate::i18n::t("pill.settings.aboutGithubHint"),
            text_button("settings-open-github", crate::i18n::t("page.common.open"), |_, _, cx| {
                cx.open_url("https://github.com/chrx3/atic")
            }),
        ))
        .child(trailing_row(
            crate::i18n::t("pill.settings.aboutAuthor"),
            crate::i18n::t("pill.settings.aboutAuthorHint"),
            text_button("settings-open-author", crate::i18n::t("page.common.open"), |_, _, cx| {
                cx.open_url("https://chrsx3.com")
            }),
        ))
}
