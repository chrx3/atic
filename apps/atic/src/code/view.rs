//! Lo que se dibuja de Atic Code, con la forma de la referencia: a la izquierda la
//! conversación nueva y los proyectos con sus conversaciones; al centro el
//! chat con su encabezado y la caja de texto con la barra de estado; a la
//! derecha, cuando se abre, los cambios o los archivos.
//!
//! No hay barra de ventana aparte: el encabezado de cada columna arrastra la
//! ventana y los botones de Windows van en la de más a la derecha.
//!
//! El texto de Claude se muestra con el `Markdown` de gpui-m3 (listas, citas, tablas,
//! enlaces, bloques de código resaltados). No se puede seleccionar (GPUI no lo trae):
//! cada respuesta y cada bloque tiene «Copiar».

use crate::i18n::tf;
use std::path::PathBuf;

use gpui::{
    canvas, div, prelude::*, px, svg, AnyElement, ClickEvent, ClipboardItem, Context, CursorStyle, Div, DragMoveEvent,
    Focusable, FontWeight, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    SharedString, Stateful, StyleRefinement, Window,
};
use serde_json::Value;

use super::chat::{Item, ToolCall};
use super::transfer::TransferMark;
use super::SessionInfo;
use super::config;
use super::backdrop;
use super::enter::Enter;
use super::git::{FileChange, Repo, Section};
use super::{Attachment, CodeView, Menu, Side, COMPOSER, LOOSE};
use crate::kit::chrome;
use super::split::{controls_pane, fit, zone_in, zone_preview, ChatDrag, Fit};
use super::style::{t, Style};
use crate::kit::Area;

const HEAD_H: f32 = 52.0;

/// La guía de primera vez de Atic Code (`coach.rs`).
pub(super) static GUIDE: crate::coach::Guide = crate::coach::Guide {
    id: "code",
    marks: &[
        crate::coach::Mark { anchor: "code.project", title: "pill.coach.code.project.title", body: "pill.coach.code.project.body" },
        crate::coach::Mark { anchor: "code.composer", title: "pill.coach.code.composer.title", body: "pill.coach.code.composer.body" },
        crate::coach::Mark { anchor: "code.agent", title: "pill.coach.code.agent.title", body: "pill.coach.code.agent.body" },
        crate::coach::Mark { anchor: "code.panel", title: "pill.coach.code.panel.title", body: "pill.coach.code.panel.body" },
        crate::coach::Mark { anchor: "code.chats", title: "pill.coach.code.chats.title", body: "pill.coach.code.chats.body" },
    ],
};
/// El margen de la lista de Cambios y el radio de sus tarjetas (`ExpandableCard` de gpui-m3):
/// juntos dan el radio del panel en Expressive (12 + 16 = 28), y las esquinas del corte inferior
/// quedan concéntricas con las del panel.
const LIST_PAD: f32 = 12.0;
const CARD_R: f32 = 16.0;
const SIDE_W: f32 = 264.0;
/// El ancho del panel derecho hasta que el usuario lo cambie: uno solo para todas sus
/// pestañas, así la tira no se mueve bajo el puntero al cambiar de una a otra.
const RIGHT_W: f32 = 520.0;
/// Alto de Copiar y Marcar bajo un mensaje (Formal y Glass): el mensaje lo guarda debajo.
const ACTIONS_H: f32 = 24.0;
/// Lo menos que puede medir el panel derecho.
const PANEL_MIN_W: f32 = 300.0;
/// Los límites de la barra lateral.
const SIDE_MIN_W: f32 = 200.0;
const SIDE_MAX_W: f32 = 480.0;
/// Lo menos que mide el chat: la barra, el panel derecho y la terminal a la derecha
/// se reparten el resto.
const CHAT_MIN_W: f32 = 420.0;
/// Los rieles (la barra plegada) de Expressive y de Formal y Glass.
pub(super) const RAIL_M3_W: f32 = 80.0;
const RAIL_FLAT_W: f32 = 56.0;
/// Con la barra más angosta que esto, sus filas muestran menos acciones.
pub(super) const SIDE_NARROW_W: f32 = 260.0;

/// Cuánto mide cada columna en este cuadro, repartiendo el ancho de la ventana para que
/// el chat conserve `CHAT_MIN_W`: la barra (o el riel, si no cabe) y el panel derecho (que
/// también lleva la terminal acoplada a la derecha). Los `max` son los topes de sus divisores.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Widths {
    pub side: f32,
    pub side_max: f32,
    /// La barra va plegada: la cerró el usuario o la ventana es muy angosta.
    pub rail: bool,
    pub right: f32,
    pub right_max: f32,
}

/// El reparto (ver `Widths`). `room` es lo que queda fuera del mínimo del chat; cada
/// `*_want` es lo que pide esa columna (0 si no está), `side_want` ya dentro de sus topes.
pub(super) fn split_widths(room: f32, sidebar_open: bool, side_want: f32, rail_w: f32, right_want: f32) -> Widths {
    let right_min = if right_want > 0. { PANEL_MIN_W } else { 0. };
    // Sin lugar para la barra completa junto al mínimo del panel: el riel.
    let rail = !sidebar_open || room - right_min < SIDE_MIN_W;
    let side = if rail { rail_w } else { side_want.min(room - right_min) };
    let right_max = (room - side).max(PANEL_MIN_W);
    let right = if right_want > 0. { right_want.clamp(PANEL_MIN_W, right_max) } else { 0. };
    let side_max = (room - right).clamp(SIDE_MIN_W, SIDE_MAX_W);
    Widths { side, side_max, rail, right, right_max }
}
pub(super) const THREAD_W: f32 = 860.0;
/// La columna de la pantalla de inicio de Expressive.
const HERO_W: f32 = 720.0;
/// Cuántas partes del final del hilo entran animadas.
pub(super) const ENTER_MAX: usize = 3;
const HERO_PLACEHOLDER: &str = "pill.code.view.heroPlaceholder";
/// Sin proyecto no hay archivos que mencionar.
const HERO_PLACEHOLDER_LOOSE: &str = "pill.code.view.heroPlaceholderLoose";
/// Las claves de las anclas del panel derecho (`side_morph`).
const SIDE_CHANGES: u64 = 0;
const SIDE_FILES: u64 = 1;
/// Las sugerencias del inicio: ícono, etiqueta y lo que dejan escrito.
const SUGGESTIONS: [(&str, &str, &str); 4] = [
    ("layers", "pill.code.view.chipExplainLabel", "pill.code.view.chipExplainPrompt"),
    ("diff", "pill.code.view.chipReviewLabel", "pill.code.view.chipReviewPrompt"),
    ("check", "pill.code.view.chipTestsLabel", "pill.code.view.chipTestsPrompt"),
    ("search", "pill.code.view.chipBugsLabel", "pill.code.view.chipBugsPrompt"),
];
/// Lo que se muestra del resultado de una herramienta abierta.
const RESULT_LINES: usize = 40;

thread_local! {
    /// El alto de la caja de escribir vacía, para la caja de los paneles sin foco.
    static REST_CARD_H: std::cell::Cell<f32> = const { std::cell::Cell::new(0.) };
}

/// Lo que un panel necesita saber de sí mismo para dibujarse.
#[derive(Clone, Copy)]
struct PaneCtx {
    pane: usize,
    fit: Fit,
    /// Ancho del panel, para repartir el encabezado.
    width: f32,
    /// Lleva los botones de la ventana (el de arriba a la derecha, sin panel derecho).
    controls: bool,
    maximized: bool,
    /// Hay más de un panel: se puede cerrar este.
    closable: bool,
}

impl PaneCtx {
    /// Margen a los lados del hilo y de la caja.
    fn side_pad(&self) -> f32 {
        match self.fit {
            Fit::Wide => 32.,
            Fit::Narrow => 20.,
            Fit::Tight => 14.,
        }
    }
}

fn fg() -> Hsla {
    t().text
}
fn muted() -> Hsla {
    t().muted
}
fn faint() -> Hsla {
    t().faint
}
fn on_accent() -> Hsla {
    t().on_accent
}
/// La barra lateral: sobre el fondo de la ventana cuando los paneles flotan.
fn side_bg() -> Hsla {
    let t = t();
    if t.gap > 0. { gpui::transparent_black() } else { t.pane }
}
fn center_bg() -> Hsla {
    t().editor
}
/// El fondo de un panel del chat; con Liquid Glass por piezas lo pone AppKit
/// (si GPUI lo pintara, taparía el vidrio de la caja de texto).
fn center_fill(el: Div, radius: f32) -> Div {
    if backdrop::pieces() {
        el.child(backdrop::slot(backdrop::Piece::Fill { radius, color: center_bg() }))
    } else {
        el.bg(center_bg())
    }
}
/// La marca de cambio de modelo: una línea con el nombre al centro, como en
/// la referencia. Pendiente, más tenue (se grabará con el próximo mensaje). En
/// Expressive, el `DividerLabel` de gpui-m3 con ondas y su píldora.
fn model_mark(id: String, label: String, pending: bool) -> AnyElement {
    if expressive() {
        return gpui_m3::DividerLabel::new(SharedString::from(id), label).pill().icon("cpu").pending(pending).into_any_element();
    }
    rule_mark("icons/cpu.svg", label, pending)
}

/// «Contexto compactado»: en Expressive, el `DividerLabel` sencillo.
fn compact_mark(id: String) -> AnyElement {
    if expressive() {
        return gpui_m3::DividerLabel::new(SharedString::from(id), crate::i18n::t("pill.code.view.compacted")).into_any_element();
    }
    rule_mark("icons/layers.svg", crate::i18n::t("pill.code.view.compacted").into(), false)
}

/// Un separador con su etiqueta al centro, para Formal y Liquid Glass.
fn rule_mark(icon: &'static str, label: String, pending: bool) -> AnyElement {
    let rule = || div().flex_1().h(px(1.)).bg(line());
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .text_size(px(12.))
        .text_color(faint())
        .when(pending, |el| el.opacity(0.7))
        .child(rule())
        .child(svg().path(icon).size(px(12.)).text_color(faint()))
        .child(label)
        .child(rule())
        .into_any_element()
}
/// La raya fina entre las acciones de un panel y los controles de la ventana: sin ella, la «×»
/// de cerrar el panel quedaba pegada a la de cerrar la ventana.
fn controls_divider() -> Div {
    div().flex_none().w(px(1.)).h(px(18.)).mx(px(4.)).bg(line())
}

fn line() -> Hsla {
    t().border
}
/// El hover: en Expressive, la capa de estado de M3 (`on_surface` al 8 %), que se nota sobre
/// cualquier superficie; `t().hover` es un escalón fijo y sobre un control del mismo tono no se veía.
fn hover_bg() -> Hsla {
    let t = t();
    if t.style == Style::Expressive { t.text.opacity(0.08) } else { t.hover }
}
fn selected_bg() -> Hsla {
    t().sel
}
fn card_bg() -> Hsla {
    t().raised
}
pub(super) fn code_bg() -> Hsla {
    let t = t();
    match t.style {
        Style::Formal => t.pane,
        Style::Expressive => t.raised,
        Style::Glass => t.control,
    }
}
fn code_text() -> Hsla {
    t().text
}
fn accent() -> Hsla {
    t().accent
}
fn accent_soft() -> Hsla {
    t().accent_soft
}
fn on_accent_soft() -> Hsla {
    t().on_accent_soft
}
fn accent_line() -> Hsla {
    let t = t();
    if t.style == Style::Expressive { t.accent_soft } else { t.accent.opacity(0.35) }
}
fn green() -> Hsla {
    t().ok
}
fn red() -> Hsla {
    t().bad
}
fn amber() -> Hsla {
    t().warn
}
fn added_bg() -> Hsla {
    t().add
}
fn removed_bg() -> Hsla {
    t().del
}

// Radios según el estilo.
fn r_ctl() -> f32 {
    t().r_ctl
}
fn r_btn() -> f32 {
    t().r_btn
}
fn r_chip() -> f32 {
    t().r_chip
}
/// Tarjetas del chat: herramientas, bloques de código, grupos de cambios.
pub(super) fn r_card() -> f32 {
    match t().style {
        Style::Formal => 8.,
        Style::Expressive => 16.,
        Style::Glass => 14.,
    }
}
fn mono() -> &'static str {
    t().mono
}

impl Render for CodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_style(window, cx);
        // Un cambio de idioma desde afuera (`config_watch`) no avisa a nadie: sin esto, las
        // secciones cacheadas (`section.rs`) seguirían en el idioma de antes.
        let english = crate::i18n::english();
        if english != self.english {
            self.english = english;
            window.on_next_frame(|window, _| window.refresh());
        }
        self.run_palette(window, cx);
        // La caja es de la conversación a la vista (`drafts.rs`).
        self.sync_draft(cx);
        self.note_draft_change(cx);
        self.note_frame();
        self.ensure_probe(cx);
        self.load_missing_history(cx);
        self.sync_find(cx);
        if std::mem::take(&mut self.focus_menu_filter) {
            self.menu_filter.update(cx, |field, cx| field.focus(window, cx));
        }
        // Ajustes recién abiertos: su buscador toma el foco una sola vez.
        if self.settings_open && std::mem::take(&mut self.settings_focus_search) {
            self.settings_search.update(cx, |field, cx| field.focus(window, cx));
        }
        if let Some(key) = self.leave_settled.take() {
            self.leave_settled_chat(key, window, cx);
        }
        if self.settings_open && self.claude_info.is_none() {
            self.check_claude(cx);
        }
        let t = t();
        self.composer_focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        // Si la caja pierde el foco, la lista de @-menciones se cierra.
        if self.mention.is_some() && !self.composer_focused {
            self.close_mention(cx);
        }
        self.pick_focused_other(window, cx);
        self.perm_typing = self.ask_other.values().any(|field| field.read(cx).is_focused(window))
            || self.perm_feedback.read(cx).is_focused(window)
            || self.plan_feedback.read(cx).is_focused(window);
        self.commit_renames_on_blur(window, cx);
        // El título de la ventana, como en la referencia: «espacio — Atic Code».
        let window_title = match (self.in_loose_chat(), self.workspaces.active()) {
            (true, _) => "Chats — Atic Code".to_string(),
            (false, Some(workspace)) => format!("{} — Atic Code", workspace.name),
            (false, None) => "Atic Code".to_string(),
        };
        if window_title != self.window_title {
            window.set_window_title(&window_title);
            self.window_title = window_title;
        }
        // Sin conversación empezada (el inicio), la caja invita a escribir; la «@»
        // solo se anuncia donde funciona: con un proyecto abierto.
        let hero = self.active_chat().is_none_or(|c| c.workspace == LOOSE && c.items.is_empty() && c.session_id.is_none());
        let agent = self.current_agent().and_then(super::acp::agent).map_or("Claude", |agent| agent.name);
        // Lo que el agente sugiere escribir ahora, en gris; Tab lo toma.
        let suggestion = self.active_chat().and_then(|c| c.suggestion.as_deref()).filter(|_| !hero);
        // Sin proveedor listo la caja sigue visible pero explica por qué no manda.
        let blocked = self.no_provider_ready(cx);
        let placeholder = if blocked {
            crate::i18n::t("pill.code.view.connectToWrite").to_string()
        } else {
            match (hero, self.mentions_enabled(), suggestion) {
                (_, _, Some(text)) => tf("pill.code.view.suggestion", &[("text", &text)]),
                (true, true, _) => crate::i18n::t(HERO_PLACEHOLDER).to_string(),
                (true, false, _) => crate::i18n::t(HERO_PLACEHOLDER_LOOSE).to_string(),
                _ => tf("pill.code.view.replyTo", &[("agent", &agent)]),
            }
        };
        if self.composer.read(cx).placeholder() != placeholder {
            self.composer.update(cx, |area, cx| area.set_placeholder(placeholder, cx));
        }
        let maximized = window.is_maximized();
        self.focus_pending_editor(window, cx);
        self.sync_terminal_dirs(cx);
        self.sync_panel(cx);
        let widths = self.layout_widths(window);
        self.widths.set(widths);
        // Formal y Glass: el botón de permiso destacado toma el foco (sin quitárselo a la
        // caja si se está escribiendo).
        if let Some(id) = self.perm_autofocus.borrow_mut().take() {
            let handle = self.perm_focus.borrow().get(&id).cloned();
            if let (Some(handle), false) = (handle, self.composer_focused || self.perm_typing) {
                handle.focus(window, cx);
                self.perm_autofocused.borrow_mut().insert(id);
            }
        }
        // La pestaña «Agentes» a la vista (por clic, búsqueda o al abrir): sus versiones.
        if self.settings_open && self.settings_tab == super::settings_search::AGENTS_TAB && self.agent_versions.is_empty() && !self.versions_loading {
            self.load_agent_versions(cx);
        }
        let right_open = self.right_open();
        // A la derecha, la terminal va dentro del panel derecho cuando una de sus pestañas
        // está a la vista; si no, igual se dibuja aquí (vacía) para que esconda la vista
        // previa web.
        let term_in_root = !self.terms_in_panel(cx) || self.side != Some(Side::Term);
        let sections = match &self.sections {
            Some(sections) => sections.clone(),
            None => {
                let sections = super::section::Sections::new(Self::sidebar_part, Self::chat_part, Self::right_part, cx);
                self.sections = Some(sections.clone());
                sections
            }
        };
        // La configuración de Expressive es un diálogo: sale animado.
        let settings_exit = gpui_m3::motion::presence("settings-presence", self.settings_open, window, cx);
        let pieces = backdrop::pieces();
        // Algo de GPUI encima de la cabecera: los controles nativos se esconden
        // (AppKit los dibuja sobre todo lo de GPUI).
        let mut covered = self.palette_open || self.settings_open || self.close_confirm;
        // La guía de primera vez tapa la ventana: también los controles nativos.
        let coach = crate::coach::overlay(&GUIDE, window, cx);
        covered |= coach.is_some();
        if pieces {
            // El panel derecho sale del botón que lo abrió (Cambios o Archivos).
            let key = match self.side {
                Some(Side::Changes) => SIDE_CHANGES,
                Some(Side::Files) => SIDE_FILES,
                _ => u64::MAX,
            };
            self.side_morph.borrow_mut().set_open(right_open, key);
        }
        let root = div()
            .id("atic-code")
            .relative()
            .key_context("AticCode")
            .on_action(cx.listener(Self::close_menu))
            .on_action(cx.listener(Self::open_palette_action))
            .on_action(cx.listener(Self::new_conversation_action))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_settings))
            .on_action(cx.listener(Self::attach_action))
            .on_action(cx.listener(Self::show_files_action))
            .on_action(cx.listener(Self::show_changes_action))
            .on_action(cx.listener(Self::go_to_line))
            .on_action(cx.listener(Self::open_folder_action))
            .on_action(cx.listener(Self::clear_conversation_action))
            .on_action(cx.listener(Self::toggle_terminal_action))
            .on_action(cx.listener(Self::new_terminal_action))
            .on_action(cx.listener(Self::next_chat_action))
            .on_action(cx.listener(Self::prev_chat_action))
            .on_action(cx.listener(Self::show_shortcuts_action))
            .on_action(cx.listener(Self::close_tab_key))
            .on_action(cx.listener(Self::submit_answers_action))
            .on_action(cx.listener(Self::find_action))
            .on_action(cx.listener(Self::prev_message_action))
            .on_action(cx.listener(Self::next_message_action))
            .on_action(cx.listener(Self::paste))
            // Texto arrastrado desde otra app, suelto en cualquier parte de la ventana.
            .on_drop(cx.listener(Self::drop_external_text))
            .size_full()
            .flex()
            // Con Liquid Glass por piezas, el fondo de la ventana lo pone AppKit.
            .when(!pieces, |el| el.bg(t.bg))
            // Sin las esquinas de Windows, las propias (maximizada no lleva).
            .when_some(super::own_corner(t.style).filter(|_| !maximized), |el, radius| el.rounded(px(radius)).border_1().border_color(line()))
            .when(pieces, |el| el.child(backdrop::slot(backdrop::Piece::Fill { radius: 0., color: t.bg })))
            .font_family(t.font)
            .text_color(fg())
            .text_size(px(t.fs))
            .track_focus(&self.focus)
            // Con paneles flotantes, aire alrededor del chat y del panel derecho.
            .when(t.gap > 0., |el| el.py(px(t.gap)).pr(px(t.gap)))
            // Borde superior flotante también arrastra la ventana (dejando TOP_EDGE px en Windows).
            .when(t.gap > 0., |el| {
                let top = if cfg!(windows) { chrome::TOP_EDGE } else { 0.0 };
                let side = if cfg!(windows) { chrome::TOP_EDGE } else { 0.0 };
                let h = (t.gap - top).max(0.0);
                el.when(h > 0., |el| {
                    el.child(
                        chrome::movable(div().absolute().top(px(top)).left(px(side)).right(px(side)).h(px(h))).occlude(),
                    )
                })
            })
            // La barra, el chat y el panel derecho van en vistas cacheadas (`section.rs`), cada
            // una en la caja que ocupaba aquí; los indicadores de carga, en su capa encima.
            .children(super::section::element(&sections.sidebar, self.sidebar_box(), cx))
            .children(super::section::element(&sections.chat, StyleRefinement::default().flex_1().min_w(px(0.)), cx))
            .when(self.terms_in_panel(cx) && term_in_root, |el| el.child(self.terminals.clone()))
            .when(right_open, |el| el.children(super::section::element(&sections.right, self.right_box(), cx)))
            .child(sections.spinners.clone())
            .when_some(self.menu_layer(window, cx), |el, menu| {
                covered = true;
                el.child(menu)
            })
            .when_some(self.session_menu_layer(window, cx), |el, menu| {
                covered = true;
                el.child(menu)
            })
            .when_some(self.file_menu_layer(window, cx), |el, menu| {
                covered = true;
                el.child(menu)
            })
            .when_some(self.chat_target_layer(window, cx), |el, menu| {
                covered = true;
                el.child(menu)
            })
            .when_some(self.space_menu_layer(window, cx), |el, menu| {
                covered = true;
                el.child(menu)
            })
            .when_some(self.group_menu_layer(window, cx), |el, menu| {
                covered = true;
                el.child(menu)
            })
            .when_some(self.drag_ghost_layer(), |el, ghost| el.child(ghost))
            .when_some(self.new_space_dialog(window, cx), |el, dialog| {
                covered = true;
                el.child(dialog)
            })
            .when_some(self.close_dialog(window, cx), |el, dialog| {
                covered = true;
                el.child(dialog)
            })
            .when_some(self.file_op_dialog(cx), |el, dialog| {
                covered = true;
                el.child(dialog)
            })
            .when_some(self.goto_dialog(cx), |el, dialog| {
                covered = true;
                el.child(dialog)
            })
            .when(self.close_confirm, |el| el.child(self.confirm_close_dialog(cx)))
            .when_some(self.git_confirm_dialog(cx), |el, dialog| el.child(dialog))
            .when_some(self.migrate_dialog(window, cx), |el, dialog| {
                covered = true;
                el.child(dialog)
            })
            .when_some(self.pop_layer(window, cx), |el, pop| {
                covered = true;
                el.child(pop)
            })
            .when_some(self.mention_layer(window, cx), |el, list| el.child(list))
            .when_some(self.profile_layer(window, cx), |el, card| {
                covered = true;
                el.child(card)
            })
            .when_some(self.style_menu_layer(window, cx), |el, card| {
                covered = true;
                el.child(card)
            })
            .when_some(self.crop_dialog(window, cx), |el, dialog| {
                covered = true;
                el.child(dialog)
            })
            .when_some(self.diagram_layer(window, cx), |el, viewer| {
                covered = true;
                el.child(viewer)
            })
            .when(self.palette_open, |el| el.child(self.palette.clone()))
            .when(!expressive() && self.settings_open, |el| el.child(self.settings_flat(cx)))
            .when_some(settings_exit.filter(|_| expressive()), |el, progress| el.child(self.settings_m3(progress, window, cx)))
            // Encima de los Ajustes, como hermanos y no dentro: ver `add_account_dialog`.
            .children(self.add_account_dialog(cx))
            .children(self.remove_account_dialog(cx))
            .when_some(self.toast_last.show("toast-presence", self.toast.clone(), window, cx), |el, shown| {
                let text = shown.value.clone();
                let mut toast = gpui_m3::Toast::new(("toast", self.toast_gen as usize), text);
                // «Deshacer» solo mientras el aviso es el de un cambio de marcas.
                if self.undo.as_ref().is_some_and(|(generation, _)| *generation == self.toast_gen) {
                    toast = toast.action(crate::i18n::t("pill.code.sidebar.undo"), cx.listener(|view, _: &ClickEvent, _, cx| view.undo_marks(cx)));
                }
                // Y mientras es el de un trabajo descartado.
                if self.pending.undo_toast.is_some_and(|generation| generation == self.toast_gen) && !self.pending.undo.is_empty() {
                    toast = toast.action(crate::i18n::t("pill.code.pending.undo"), cx.listener(|view, _: &ClickEvent, _, cx| view.undo_pending_discard(cx)));
                }
                // «Nueva consola» solo mientras el aviso es el de un agente recién instalado.
                if self.toast_console.is_some_and(|generation| generation == self.toast_gen) {
                    toast = toast.action(
                        crate::i18n::t("pill.code.setup.newConsole"),
                        cx.listener(|view, _: &ClickEvent, window, cx| view.open_fresh_console(window, cx)),
                    );
                }
                el.child(div().absolute().bottom(px(24.)).left_0().right_0().flex().justify_center().child(shown.wrap(gpui_m3::Exit::Sink, toast)))
            })
            // El círculo del cambio de tema (`theme_reveal`); no dibuja nada si no hay uno en curso.
            .child(gpui_m3::ThemeReveal::new())
            .children(coach)
            .when(pieces, |el| {
                el.child(crate::glass_pieces::morph_ghost(self.side_morph.clone(), t.r_pane))
            })
            .child(backdrop::commit(t.light))
            .child(crate::native_controls::commit(covered));
        root
    }
}

impl CodeView {
    fn right_open(&self) -> bool {
        self.side.is_some()
    }

    /// La barra: la de Expressive (o su riel), la de Formal y Glass o su riel.
    fn sidebar_part(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match (expressive(), self.sidebar_open) {
            (true, _) => crate::coach::anchor("code.chats", self.sidebar_m3(window, cx)),
            (false, true) if !self.widths.get().rail => self.sidebar(window, cx).into_any_element(),
            // Plegada por el usuario o porque la ventana no da para la barra completa.
            (false, _) => self.rail_flat(cx).into_any_element(),
        }
    }

    fn chat_part(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = window.is_maximized();
        let right_open = self.right_open();
        self.chat_area(window, maximized && !right_open, !right_open, cx).into_any_element()
    }

    fn right_part(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = window.is_maximized();
        self.right_panel(window, maximized, cx).into_any_element()
    }

    /// La caja de la barra en la raíz: su ancho del reparto (`Widths::side`, que en el riel
    /// es el del riel) y, en Liquid Glass por piezas, el aire a sus lados (`mx` en `sidebar`).
    fn sidebar_box(&self) -> StyleRefinement {
        let widths = self.widths.get();
        let air = if !expressive() && self.sidebar_open && !widths.rail && backdrop::pieces() { 2. * t().gap } else { 0. };
        StyleRefinement::default().flex_none().w(px(widths.side + air))
    }

    /// La caja del panel derecho en la raíz: su ancho y, con paneles flotantes, el aire a
    /// su izquierda (`ml` en `right_panel`).
    fn right_box(&self) -> StyleRefinement {
        let gap = t().gap;
        StyleRefinement::default().flex_none().w(px(self.widths.get().right + if gap > 0. { gap } else { 0. }))
    }
}

// --- Piezas comunes ----------------------------------------------------------------

/// Un hijo de la pantalla de inicio: sube 18 px con resorte, tras `delay` segundos.
fn rise(id: &'static str, delay: f32, el: Div, window: &mut Window, cx: &mut gpui::App) -> Div {
    Enter::new(id).from(0., 18.).delay(delay).spring(gpui_m3::Spring::SPATIAL).apply(el, window, cx)
}

/// Un chip del composer entra con el resorte rápido (`m3-chip-in`, `motion.css:706`): GPUI no
/// escala, así que sube 8 px y se funde.
fn chip_in(id: String, chip: AnyElement, window: &mut Window, cx: &mut gpui::App) -> Div {
    let enter = Enter::new(SharedString::from(id)).from(0., 8.).spring(gpui_m3::Spring::SPATIAL_FAST);
    if expressive() { enter.apply(div(), window, cx).child(chip) } else { div().child(chip) }
}

pub(super) fn icon_button(id: impl Into<gpui::ElementId>, icon: &'static str, tip: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(28.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(r_ctl().min(14.)))
        .cursor_pointer()
        .hover(|el| el.bg(hover_bg()))
        .tooltip(crate::hover::tip(tip))
        .child(svg().path(icon).size(px(15.)).text_color(muted()))
}

pub(super) fn chip(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(12.))
        .h(px(30.))
        .flex()
        .items_center()
        .flex_none()
        .rounded(px(r_chip()))
        .border_1()
        .text_size(px(13.))
        .cursor_pointer()
        .when(on, |el| el.bg(accent_soft()).border_color(accent_line()).text_color(on_accent_soft()))
        .when(!on, |el| el.border_color(line()).text_color(fg()).hover(|el| el.bg(hover_bg())))
        .child(label.into())
}

/// Una píldora de la barra de estado o de la caja de texto: en Formal es
/// texto suelto; en los otros estilos, una cápsula con borde.
fn pill(id: impl Into<gpui::ElementId>) -> Stateful<Div> {
    let t = t();
    div()
        .id(id)
        .h(px(30.))
        .flex_none()
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(7.))
        .rounded(px(t.r_btn.min(15.)))
        .text_size(px(13.))
        .text_color(muted())
        // Con Liquid Glass por piezas, cada píldora es un vidrio del sistema.
        .when(backdrop::pieces(), |el| el.child(backdrop::slot(backdrop::Piece::Glass { radius: t.r_btn.min(15.) })))
        .when(t.style != Style::Formal && !backdrop::pieces(), |el| el.border_1().border_color(line()).bg(t.control))
}

/// La sombra de lo que flota (menús, la caja de texto en vidrio).
pub(super) fn float_shadow() -> Vec<gpui::BoxShadow> {
    let t = t();
    vec![gpui::BoxShadow {
        color: t.shadow,
        offset: gpui::point(px(0.), px(12.)),
        blur_radius: px(32.),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// Expressive usa los componentes de gpui-m3; Formal y Liquid Glass, los de aquí.
pub(super) fn expressive() -> bool {
    t().style == Style::Expressive
}

/// gpui-m3 pide los íconos por nombre (`plus`), no por ruta (`icons/plus.svg`).
pub(super) fn m3_icon(path: &str) -> &str {
    match path {
        "icons/rotate-cw.svg" => "refresh",
        _ => path.strip_prefix("icons/").and_then(|name| name.strip_suffix(".svg")).unwrap_or(path),
    }
}

/// `icon_button` con su acción; en Expressive, el `IconButton` de gpui-m3.
fn icon_action(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    tip: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    if expressive() {
        gpui_m3::IconButton::new(id, m3_icon(icon)).size(px(28.)).tooltip(tip).on_click(on_click).into_any_element()
    } else {
        icon_button(id, icon, tip).on_click(on_click).into_any_element()
    }
}

impl CodeView {
    /// «Copiar» bajo un mensaje en Formal y Glass: copia y dice «Copiado» con un ✓ durante
    /// 1,4 s, como el botón de Expressive (y se queda a la vista mientras tanto).
    fn flat_copy(&self, index: usize, text: String, group: SharedString, cx: &mut Context<Self>) -> Stateful<Div> {
        let copied = self.copied.is_some_and(|(at, _)| at == index);
        div()
            .id(("copy", index))
            .when(!copied, |el| el.invisible().group_hover(group, |el| el.visible()))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(6.))
            .h(px(24.))
            .rounded(px(8.))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(if copied { green() } else { muted() })
            .hover(|el| el.bg(hover_bg()))
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                let turn = view.copied.map_or(1, |(_, turn)| turn + 1);
                view.copied = Some((index, turn));
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(1400)).await;
                    let _ = this.update(cx, |view, cx| {
                        if view.copied.is_some_and(|(_, t)| t == turn) {
                            view.copied = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }))
            .child(svg().path(if copied { "icons/check.svg" } else { "icons/copy.svg" }).size(px(12.)).text_color(if copied { green() } else { muted() }))
            .child(if copied { crate::i18n::t("pill.code.view.copied") } else { crate::i18n::t("pill.code.view.copy") })
    }
}

/// Un número chico sobre un botón compacto del encabezado (cambios, terminales).
fn count_badge(n: usize) -> gpui::Div {
    div()
        .absolute()
        .top(px(1.))
        .right(px(1.))
        .min_w(px(16.))
        .h(px(16.))
        .px(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(accent())
        .text_color(on_accent())
        // El «label small» de M3 (11 px): bajo eso no se lee.
        .text_size(gpui_m3::theme::type_scale::LABEL_SMALL.size)
        .line_height(gpui_m3::theme::type_scale::LABEL_SMALL.line_height)
        .font_weight(FontWeight::SEMIBOLD)
        .child(n.to_string())
}

/// Una conversación de la barra en Formal y Glass (`sidebar::session_row` la pide): su
/// título, el marcador si está marcada y, al final, si trabaja (punto), si espera un
/// permiso (punto ámbar), si tiene algo sin leer (punto de acento) o hace cuánto se usó;
/// las abiertas sin guardar llevan «×» para cerrarlas.
#[allow(clippy::too_many_arguments)]
/// La clave de una fila de la barra para su píldora.
pub(super) fn side_key(id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn flat_session_row(
    glide: crate::glide::GlideState,
    id: SharedString,
    title: String,
    on: bool,
    bookmarked: bool,
    running: bool,
    waiting: bool,
    unread: bool,
    draft: bool,
    meta: Option<String>,
    close: Option<impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static>,
    open: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let group = SharedString::from(format!("{id}-row"));
    let dot = if waiting {
        Some(amber())
    } else if running || unread {
        Some(accent())
    } else {
        None
    };
    div()
        .id(id.clone())
        .group(group.clone())
        .h(px(30.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(8.))
        .cursor_pointer()
        .text_size(px(13.))
        // El fondo de la elegida es la píldora de la barra (`side_glide`).
        .child(crate::glide::mark_on(glide, side_key(&id), on, Some(7.)))
        .when(on, |el| el.text_color(fg()))
        .when(!on, |el| el.text_color(if unread || running { fg() } else { muted() }).hover(|el| el.bg(hover_bg())))
        .when(unread, |el| el.font_weight(FontWeight::SEMIBOLD))
        .on_click(open)
        .when(bookmarked, |el| el.child(svg().path("icons/pin.svg").size(px(11.)).flex_none().text_color(accent())))
        .child(div().flex_1().min_w(px(0.)).truncate().child(title))
        .when(draft, |el| el.child(svg().path("icons/pencil.svg").size(px(11.)).flex_none().text_color(faint())))
        .when_some(meta, |el, meta| el.child(div().flex_none().text_size(px(11.)).text_color(muted()).child(meta)))
        .when_some(dot, |el, dot| el.child(div().size(px(7.)).flex_none().rounded_full().bg(dot)))
        .when_some(close, |el, close| {
            el.child(
                div().invisible().group_hover(group, |el| el.visible()).child(
                    div()
                        .id(SharedString::from(format!("{id}-close")))
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .hover(|el| el.bg(hover_bg()))
                        .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.close")))
                        .on_click(close)
                        .child(svg().path("icons/x.svg").size(px(11.)).text_color(muted())),
                ),
            )
        })
        .into_any_element()
}

/// «Ver todas (n)» o «Ver menos» bajo una lista de la barra, en Formal y Glass.
pub(super) fn flat_more(id: impl Into<gpui::ElementId>, label: String, on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> AnyElement {
    div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(muted())
        .hover(|el| el.bg(hover_bg()).text_color(fg()))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}

/// La fila de una lista lateral: ícono, texto y lo que venga al final.
/// `on` la marca con fondo; `accented` solo pinta el ícono y el texto.
fn nav_row(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    on: bool,
    accented: bool,
) -> Stateful<Div> {
    let tint = on || accented;
    div()
        .id(id)
        .h(px(36.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(r_btn().min(18.)))
        .cursor_pointer()
        // La elegida no pinta su fondo: va la píldora de la barra (`side_glide`).
        .when(!on, |el| el.hover(|el| el.bg(hover_bg())))
        .child(svg().path(icon).size(px(16.)).flex_none().text_color(if tint { accent() } else { muted() }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_color(if accented { accent() } else { fg() })
                .when(accented, |el| el.font_weight(FontWeight::MEDIUM))
                .child(label.into()),
        )
}

/// Lo que dice el chip de una cita en la caja: su primera línea, cortada.
fn quote_chip_label(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let mut label: String = line.chars().take(40).collect();
    if line.chars().count() > 40 {
        label.push('…');
    }
    format!("“{label}”")
}

/// Un chip con un archivo y su «×»: el de Expressive es el `Chip::input` de gpui-m3.
/// Las primeras líneas de un pegado largo, para el globito de su chip.
pub(crate) fn pasted_preview(text: &str) -> String {
    const LINES: usize = 12;
    let mut out: Vec<String> = text
        .lines()
        .take(LINES)
        .map(|line| if line.chars().count() > 100 { format!("{}…", line.chars().take(100).collect::<String>()) } else { line.to_string() })
        .collect();
    if text.lines().count() > LINES {
        out.push("…".into());
    }
    out.join("\n")
}

fn file_chip(
    id: (&'static str, usize),
    name: String,
    remove: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let t = t();
    if expressive() {
        return gpui_m3::Chip::input(id, name)
            .leading(svg().path("icons/file.svg").size(px(16.)).text_color(muted()))
            .on_remove(remove)
            .into_any_element();
    }
    div()
        .h(px(30.))
        .pl(px(10.))
        .pr(px(4.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(px(t.r_chip.min(15.)))
        .bg(t.control)
        .border_1()
        .border_color(line())
        .text_size(px(12.5))
        .child(svg().path("icons/file.svg").size(px(13.)).text_color(muted()))
        .child(div().max_w(px(220.)).truncate().child(name))
        .child(
            div()
                .id((SharedString::from(format!("{}-x", id.0)), id.1))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(|el| el.bg(hover_bg()))
                .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.remove")))
                .on_click(remove)
                .child(svg().path("icons/x.svg").size(px(11.)).text_color(muted())),
        )
        .into_any_element()
}

pub(super) fn file_name(path: &std::path::Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// Un chip de mensaje en cola: el relojito, el texto corto, «Dirigir» (lo mete en el turno
/// en curso sin detenerlo; solo con el turno corriendo), «Enviar ahora» (o «Enviar» si el
/// turno ya se detuvo) y la «×» que lo quita.
fn queued_chip(
    id: u64,
    name: String,
    tip: SharedString,
    busy: bool,
    steer: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static>>,
    send: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    remove: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let t = t();
    let (send_label, send_tip) =
        if busy { (crate::i18n::t("pill.code.view.sendNow"), crate::i18n::t("pill.code.view.stopAndSend")) } else { (crate::i18n::t("pill.code.view.send"), crate::i18n::t("pill.code.view.sendThis")) };
    if expressive() {
        return div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                gpui_m3::Chip::input(("queued", id as usize), name)
                    .leading(svg().path("icons/history.svg").size(px(16.)).text_color(muted()))
                    .on_remove(remove),
            )
            .when_some(steer, |el, steer| {
                el.child(
                    gpui_m3::Button::new(("queued-steer", id as usize), crate::i18n::t("pill.code.view.steer"))
                        .variant(gpui_m3::ButtonVariant::Ghost)
                        .size(gpui_m3::ButtonSize::Tiny)
                        .tooltip(crate::i18n::t("pill.code.view.steerTip"))
                        .on_click(steer),
                )
            })
            .child(
                gpui_m3::Button::new(("queued-send", id as usize), send_label)
                    .variant(gpui_m3::ButtonVariant::Ghost)
                    .size(gpui_m3::ButtonSize::Tiny)
                    .icon("up")
                    .tooltip(send_tip)
                    .on_click(send),
            )
            .into_any_element();
    }
    div()
        .id(("queued-chip", id as usize))
        .h(px(30.))
        .pl(px(10.))
        .pr(px(4.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(px(t.r_chip.min(15.)))
        .bg(t.control)
        .border_1()
        .border_color(line())
        .text_size(px(12.5))
        .tooltip(crate::hover::tip_text(tip))
        .child(svg().path("icons/history.svg").size(px(13.)).text_color(muted()))
        .child(div().max_w(px(260.)).truncate().child(name))
        .when_some(steer, |el, steer| {
            el.child(
                div()
                    .id(("queued-steer", id as usize))
                    .h(px(22.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .cursor_pointer()
                    .text_color(accent())
                    .hover(|el| el.bg(hover_bg()))
                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.steerTip")))
                    .on_click(steer)
                    .child(crate::i18n::t("pill.code.view.steer")),
            )
        })
        .child(
            div()
                .id(("queued-send", id as usize))
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .cursor_pointer()
                .text_color(accent())
                .hover(|el| el.bg(hover_bg()))
                .tooltip(crate::hover::tip(send_tip))
                .on_click(send)
                .child(svg().path("icons/arrow-up.svg").size(px(11.)).text_color(accent()))
                .child(send_label),
        )
        .child(
            div()
                .id(("queued-x", id as usize))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(|el| el.bg(hover_bg()))
                .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.removeFromQueue")))
                .on_click(remove)
                .child(svg().path("icons/x.svg").size(px(11.)).text_color(muted())),
        )
        .into_any_element()
}

/// El markdown de una respuesta, del razonamiento, del plan o del resultado de un
/// subagente: el `Markdown` de gpui-m3 en los tres estilos (`style::apply_m3` le pasa los
/// colores de cada uno). Los enlaces abren el navegador; un `código` en línea que parece
/// una ruta y existe en disco la abre en el visor (relativa al espacio de la
/// conversación). Durante el streaming, gpui-m3 guarda lo ya interpretado por texto y
/// sigue el bloque de código desde su última línea completa.
pub(super) fn markdown(id: &str, text: &str, lookup: Option<super::path_menu::PathLookup>, cx: &mut Context<CodeView>) -> AnyElement {
    markdown_live(id, text, false, lookup, cx)
}

/// `markdown` para un texto que puede estar llegando: con `streaming`, gpui-m3 interpreta
/// solo los bloques ya terminados y muestra estable el que va en curso (sin `**` sueltos
/// ni saltos de layout). Al terminar se vuelve a pasar con `false` y queda igual.
pub(super) fn markdown_live(id: &str, text: &str, streaming: bool, lookup: Option<super::path_menu::PathLookup>, cx: &mut Context<CodeView>) -> AnyElement {
    markdown_faded(id, text, streaming, Vec::new(), lookup, cx)
}

/// `markdown_live` con los últimos trozos llegados entrando con fundido (`Chat::fades`).
pub(super) fn markdown_faded(
    id: &str,
    text: &str,
    streaming: bool,
    fades: Vec<(usize, f32)>,
    lookup: Option<super::path_menu::PathLookup>,
    cx: &mut Context<CodeView>,
) -> AnyElement {
    let view = cx.entity().downgrade();
    let links = view.clone();
    let diagrams = view.clone();
    let images = view.clone();
    let mut md = gpui_m3::Markdown::new(SharedString::from(id.to_string()), text.to_string())
        .streaming(streaming)
        .fade_tail(fades)
        // También valen las carpetas (`~/dev/x`, `./y`), no solo `x.rs:42`.
        .path_matcher(super::files::looks_like_path);
    // Solo lo que existe se vuelve clicable (un `metadata` por texto nuevo, desde la
    // caché; en streaming nada, que el texto aún cambia).
    if let Some(lookup) = lookup {
        let cache = lookup.cache.clone();
        let roots = lookup.roots.clone();
        let space = lookup.space;
        md = md.path_available(move |text| {
            let key = (space, text.to_string());
            if let Some(hit) = cache.borrow().get(&key) {
                return hit.is_some();
            }
            if cache.borrow().len() > 2000 {
                cache.borrow_mut().clear();
            }
            let resolved = super::files::resolve_path(text, &roots);
            let ok = resolved.is_some();
            cache.borrow_mut().insert(key, resolved);
            ok
        });
    }
    md
        // Un diagrama Mermaid se abre en grande, con zoom (`diagram_view`).
        .on_diagram(move |diagram, _, cx| {
            let _ = diagrams.update(cx, |view, cx| view.open_diagram(diagram, cx));
        })
        .on_link(move |url, _, cx| {
            // Un enlace web se abre en el navegador predeterminado del sistema.
            if super::files::is_safe_link(url) {
                cx.open_url(url);
            } else {
                // Una ruta local (`[x](/Users/…/x.rs)`, `file://…`): al panel, como el código en línea.
                let path = super::files::local_link_path(url).to_string();
                let _ = links.update(cx, |view, cx| view.open_ref(&path, cx));
            }
        })
        // `![Maika](ruta.webp)`: la imagen misma (un GIF o un WebP animado se mueven), y
        // al tocarla se abre en el panel. Sin esto salía un chip con el nombre.
        .on_image(move |image, _, cx| {
            let target = images.upgrade().and_then(|view| {
                let roots = view.read(cx).ref_roots();
                super::files::resolve_ref(&super::files::local_link_path(&image.url), &roots)
            });
            let Some(path) = target else {
                return chat_image_missing(&image.alt, &image.url);
            };
            let open = images.clone();
            let shown = path.clone();
            div()
                .id(SharedString::from(format!("md-img-{}", path.display())))
                .max_w(px(360.))
                .h(px(220.))
                .rounded(px(12.))
                .overflow_hidden()
                .cursor_pointer()
                // Con id: sin él GPUI no avanza los cuadros de un GIF o un WebP animado.
                .child(gpui::img(path.clone()).id(SharedString::from(format!("md-img-anim-{}", path.display()))).size_full().object_fit(gpui::ObjectFit::Contain).with_fallback(|| div().into_any_element()))
                .on_click(move |_, _, cx| {
                    let _ = open.update(cx, |view, cx| view.open_file(shown.clone(), cx));
                })
                .into_any_element()
        })
        .on_path(move |path, _, cx| {
            let path = path.to_string();
            let _ = view.update(cx, |view, cx| view.open_ref(&path, cx));
        })
        .into_any_element()
}

/// Una imagen del Markdown que no está en el disco (o es web): su nombre, en gris.
fn chat_image_missing(alt: &str, url: &str) -> AnyElement {
    let label = if alt.trim().is_empty() { url.to_string() } else { alt.to_string() };
    div().text_color(t().muted).child(format!("🖼 {label}")).into_any_element()
}

/// La última línea no vacía de lo que lleva escrito un razonamiento (mira solo el
/// final: es barato aunque el texto sea largo).
pub(super) fn last_line(text: &str) -> String {
    let mut from = text.len().saturating_sub(240);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let tail = text[from..].trim_end();
    tail.rsplit('\n').next().unwrap_or_default().trim().to_string()
}

/// Las tareas de `TodoWrite`: texto y estado.
pub(super) fn todos(tool: &ToolCall) -> Vec<(String, String)> {
    tool.input
        .as_ref()
        .and_then(|input| input.get("todos"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|todo| {
            let text = |name: &str| todo.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
            let status = text("status");
            let shown = if status == "in_progress" { todo.get("activeForm").and_then(Value::as_str).map(str::to_string) } else { None };
            (shown.unwrap_or_else(|| text("content")), status)
        })
        .collect()
}

// --- Barra lateral -----------------------------------------------------------------

impl CodeView {
    /// La barra plegada de Formal y Glass: una columna de íconos (el riel de Expressive
    /// con las piezas de estos estilos).
    fn rail_flat(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = t();
        let item = |id: &'static str, icon: &'static str, tip: &'static str, on: bool| {
            icon_button(id, icon, tip).size(px(36.)).rounded(px(r_ctl().min(12.))).when(on, |el| el.bg(accent_soft()))
        };
        // Chat e Historial: la elegida es una píldora que se desliza entre las dos.
        let glide = crate::glide::named(format!("code-rail-{}", cx.entity_id()));
        let page = |id: &'static str, icon: &'static str, tip: &'static str, on: bool| {
            icon_button(id, icon, tip).size(px(36.)).rounded(px(r_ctl().min(12.))).child(crate::glide::mark(glide.clone(), side_key(id)))
        };
        let current = side_key(if self.page == super::Page::History { "rail-history" } else { "rail-chat" });
        div()
            .relative()
            .child(crate::glide::indicator(glide.clone(), Some(current), crate::glide::Look { fill: accent_soft(), radius: r_ctl().min(12.), edge: None }))
            .w(px(RAIL_FLAT_W))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .pb(px(10.))
            .bg(side_bg())
            .when(t.gap == 0., |el| el.border_r_1().border_color(line()))
            .child(div().relative().h(px(chrome::RAIL_TOP)).w_full().child(chrome::drag_backdrop_inset(chrome::top_inset(t.gap), true, false)))
            .child(item("rail-menu", "icons/panel-left.svg", crate::keymap::hint(crate::i18n::t("pill.code.view.sidebarTip")), false).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.sidebar_open = true;
                    cx.notify();
                },
            )))
            .child(item("rail-new", "icons/plus.svg", crate::i18n::t("pill.code.view.newConversation"), false).on_click(cx.listener(
                |view, _: &ClickEvent, window, cx| {
                    view.page = super::Page::Chat;
                    view.new_conversation(window, cx);
                },
            )))
            .child(page("rail-chat", "icons/bubble.svg", "Chat", self.page == super::Page::Chat).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.page = super::Page::Chat;
                cx.notify();
            })))
            .child(page("rail-history", "icons/history.svg", crate::i18n::t("pill.code.view.history"), self.page == super::Page::History).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.page = if view.page == super::Page::History { super::Page::Chat } else { super::Page::History };
                    if view.page == super::Page::History {
                        view.load_history(cx);
                    }
                    cx.notify();
                },
            )))
            .child(item("rail-search", "icons/search.svg", crate::keymap::hint(crate::i18n::t("pill.code.view.commandsTip")), self.palette_open).on_click(cx.listener(
                |view, _: &ClickEvent, window, cx| view.open_palette(window, cx),
            )))
            .child(div().relative().flex_1().w_full().child(chrome::drag_backdrop_inset(0.0, true, false)))
            .child(item("rail-style", "icons/highlighter.svg", crate::i18n::t("pill.code.view.appearance"), false).on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                view.toggle_style_menu(event.position(), cx);
            })))
            .child(
                div()
                    .id("rail-profile")
                    .cursor_pointer()
                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.yourProfile")))
                    .on_click(cx.listener(|view, event: &ClickEvent, window, cx| view.toggle_profile(event.position(), window, cx)))
                    .child(self.profile_avatar("rail-avatar", px(30.), cx)),
            )
            .child(item("rail-settings", "icons/settings-2.svg", crate::keymap::hint(crate::i18n::t("pill.code.view.settingsTip")), self.settings_open).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.settings_open = !view.settings_open;
                    if view.settings_open {
                        view.settings_focus_search = true;
                        view.settings_scroll.set_offset(gpui::point(px(0.), px(0.)));
                    }
                    cx.notify();
                },
            )))
    }

    fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list_mode = self.configs.sidebar_list;
        // Como en Expressive: cada proyecto se pliega con sus conversaciones, se reordena
        // arrastrándolo (los favoritos con los favoritos) y lleva su estrella y su «+». Con la
        // barra en lista (`sidebar_list`) no hay carpetas: una sola lista con el proyecto arriba.
        let (conversations, shelves) = if list_mode { self.conversation_list(window, cx) } else { (div(), None) };
        let projects = (!list_mode).then(|| {
            let mut projects = gpui_m3::ReorderList::new("projects").gap(px(2.)).grab_height(px(36.));
            for workspace in self.sidebar_ids().into_iter().filter_map(|id| self.workspaces.get(id)) {
                let group = usize::from(!self.configs.favorites.contains(&workspace.id));
                projects = projects.row(format!("project-{}", workspace.id), group, self.project_flat(workspace.id, workspace.name.clone(), workspace.collapsed, window, cx));
            }
            if self.workspaces.list().is_empty() {
                projects = projects.item(
                    div()
                        .px(px(10.))
                        .py(px(6.))
                        .text_size(px(13.))
                        .text_color(muted())
                        .child(crate::i18n::t("pill.code.view.addFolderHint")),
                );
            }
            let view = cx.entity().downgrade();
            projects.on_reorder(move |event, _, cx| {
                view.update(cx, |view, cx| view.reorder_all_spaces(event, cx)).ok();
            })
        });
        let new_on = self.active.is_none() && self.workspaces.active().is_some();
        let t = t();
        let on_new = cx.listener(|view, _: &ClickEvent, window, cx| {
            view.page = super::Page::Chat;
            if let Some(id) = view.active_workspace() {
                view.new_chat(id, window, cx);
            }
        });
        // En Expressive, «Nueva conversación» es el botón tonal a lo ancho de la barra.
        let new_chat = if t.style == Style::Expressive {
            self.new_chat_button("chat-new", crate::i18n::t("pill.code.view.newConversation"), on_new)
        } else {
            nav_row("chat-new", "icons/plus.svg", crate::i18n::t("pill.code.view.newConversation"), new_on, false)
                .child(crate::glide::mark_on(self.side_glide(cx), side_key("chat-new"), new_on, None))
                .on_click(on_new)
                .into_any_element()
        };
        let on_settings = cx.listener(|view, _: &ClickEvent, _, cx| {
            view.settings_open = true;
            cx.notify();
        });
        // Con la barra angosta, el nombre corto (entero, sin recortar).
        let settings_label = if self.widths.get().side < SIDE_NARROW_W { crate::i18n::t("pill.code.view.settings") } else { crate::i18n::t("pill.code.view.claudeSettings") };
        let settings_row = if t.style == Style::Expressive {
            gpui_m3::NavItem::new("code-settings", settings_label).icon("gear").on_click(on_settings).into_any_element()
        } else {
            nav_row("code-settings", "icons/settings-2.svg", settings_label, false, false)
                .on_click(on_settings)
                .into_any_element()
        };
        let (width, resize) = self.side_width(cx);
        // Entra desde la izquierda, como la barra de Expressive (`side-enter`).
        Enter::new("side-enter")
            .from(-24., 0.)
            .apply(div(), window, cx)
            .relative()
            .w(px(width))
            .flex_none()
            .flex()
            .flex_col()
            .bg(side_bg())
            .when(t.gap == 0., |el| el.border_r_1().border_color(line()))
            // Liquid Glass por piezas: la barra es un vidrio que flota, como en macOS.
            .when(backdrop::pieces(), |el| el.mx(px(t.gap)).child(backdrop::slot(backdrop::Piece::Glass { radius: t.r_pane })))
            // La elegida (conversación, proyecto, Historial…) es una píldora que se
            // desliza de una fila a otra.
            .child(crate::glide::indicator_marked(
                self.side_glide(cx),
                crate::glide::Look { fill: selected_bg(), radius: r_btn().min(18.), edge: None },
            ))
            .child(
                div()
                    .relative()
                    .h(px(HEAD_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(16.))
                    .pr(px(8.))
                    .child(chrome::drag_backdrop_inset(chrome::top_inset(t.gap), true, false))
                    .child(div().flex_none().w(px(chrome::LIGHTS_W)).h_full())
                    // El logo y el nombre también mueven la ventana: son la barra de título.
                    // Con la barra angosta, el nombre se recorta: la lupa y plegar no se salen.
                    .child(div().min_w(px(0.)).flex_shrink(1.).flex().items_center().gap(px(10.)).h_full()
                        .child(div().flex_none().child(chrome::logo(20.0)))
                        .child(div().min_w(px(0.)).truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child("Atic Code")))
                    .child(div().flex_1())
                    // Buscar (la paleta) y plegar la barra, como en Expressive.
                    .child(chrome::no_drag(icon_action("side-search", "icons/search.svg", crate::keymap::hint(crate::i18n::t("pill.code.view.commandsTip")), cx.listener(
                        |view, _: &ClickEvent, window, cx| view.open_palette(window, cx),
                    ))))
                    .child(chrome::no_drag(icon_action("side-hide", "icons/panel-left.svg", crate::keymap::hint(crate::i18n::t("pill.code.view.sidebarTip")), cx.listener(
                        |view, _: &ClickEvent, _, cx| {
                            view.sidebar_open = false;
                            cx.notify();
                        },
                    )))),
            )
            .child(div().px(px(10.)).pt(px(4.)).child(new_chat))
            .child(
                div().px(px(10.)).pt(px(2.)).child(
                    nav_row("nav-history", "icons/history.svg", crate::i18n::t("pill.code.view.history"), self.page == super::Page::History, false)
                        .child(crate::glide::mark_on(self.side_glide(cx), side_key("nav-history"), self.page == super::Page::History, None))
                        .on_click(cx.listener(
                        |view, _: &ClickEvent, _, cx| {
                            view.page = super::Page::History;
                            view.load_history(cx);
                            cx.notify();
                        },
                    )),
                ),
            )
            .child(
                div()
                    .px(px(20.))
                    .pt(px(18.))
                    .pb(px(6.))
                    .flex()
                    .items_center()
                    .child(div().flex_1().text_size(px(12.5)).text_color(muted()).child(if list_mode { crate::i18n::t("pill.code.sidebar.conversations") } else { crate::i18n::t("pill.code.view.projects") }))
                    .child(icon_action(
                        "side-layout",
                        if list_mode { "icons/folder.svg" } else { "icons/layers.svg" },
                        if list_mode { crate::i18n::t("pill.code.sidebar.layoutFolders") } else { crate::i18n::t("pill.code.sidebar.layoutList") },
                        cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_sidebar_list(cx)),
                    ))
                    .child(icon_action(
                        "ws-create",
                        "icons/folder-plus.svg",
                        crate::i18n::t("pill.code.view.newProject"),
                        cx.listener(|view, _: &ClickEvent, window, cx| view.open_new_space(window, cx)),
                    )),
            )
            .child(
                div()
                    .id("code-projects")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .px(px(10.))
                    .pb(px(12.))
                    .children(projects)
                    .when(list_mode, |el| el.child(conversations))
                    // Los chats sin proyecto, igual que la sección «Chats» de Expressive.
                    .when(!list_mode, |el| {
                        el.child(
                            div()
                                .px(px(10.))
                                .pt(px(18.))
                                .pb(px(6.))
                                .flex()
                                .items_center()
                                .child(div().flex_1().text_size(px(12.5)).text_color(muted()).child("Chats"))
                                .child(icon_action(
                                    "loose-new",
                                    "icons/plus.svg",
                                    crate::i18n::t("pill.code.view.newLooseChat"),
                                    cx.listener(|view, _: &ClickEvent, window, cx| view.new_loose_chat(window, cx)),
                                )),
                        )
                        .child(self.loose_chats(window, cx))
                    }),
            )
            .children(shelves.map(|shelves| super::sidebar::shelf_dock("code-shelves", shelves)))
            .child(
                div()
                    .p(px(10.))
                    .when(t.gap == 0., |el| el.border_t_1().border_color(line()))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    // El perfil (nombre y foto): su tarjeta y el recorte son los de Expressive.
                    .child(
                        div()
                            .id("profile-btn")
                            .h(px(40.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .rounded(px(r_btn().min(18.)))
                            .cursor_pointer()
                            .hover(|el| el.bg(hover_bg()))
                            .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.yourProfile")))
                            .on_click(cx.listener(|view, event: &ClickEvent, window, cx| view.toggle_profile(event.position(), window, cx)))
                            .child(self.profile_avatar("side-avatar", px(26.), cx))
                            .child(div().flex_1().min_w(px(0.)).truncate().child(self.profile_name()))
                            // Apariencia, como en el pie de Expressive.
                            .child(icon_action("side-style", "icons/highlighter.svg", crate::i18n::t("pill.code.view.appearance"), cx.listener(|view, event: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                view.toggle_style_menu(event.position(), cx);
                            }))),
                    )
                    .child(settings_row),
            )
            .child(resize)
    }

    /// Un proyecto de la barra en Formal y Glass, como `project_m3`: un clic lo pliega o
    /// despliega (también con Tab y Enter o Espacio), al pasar el cursor su estrella de
    /// favorito, «+» para una conversación nueva aquí, agregar carpeta y quitar; el clic
    /// derecho abre su menú.
    /// La píldora de la barra lateral (Formal y Glass), una por ventana.
    pub(super) fn side_glide(&self, cx: &Context<Self>) -> crate::glide::GlideState {
        crate::glide::named(format!("code-side-{}", cx.entity_id()))
    }

    fn project_flat(&self, id: u64, name: String, collapsed: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if self.renaming_space == Some(id) {
            return div().child(self.space_rename_field.clone());
        }
        let active = self.workspaces.active_id() == Some(id);
        let in_list = self.active_chat().is_some_and(|c| c.workspace == id);
        let selected = active && self.page == super::Page::Chat && !in_list && collapsed;
        let group = SharedString::from(format!("ws-row-{id}"));
        let favorite = self.configs.favorites.contains(&id);
        let toggle_favorite = cx.listener(move |view, _: &bool, _, cx| {
            view.configs.toggle_favorite(id);
            cx.notify();
        });
        let star = gpui_m3::FavStar::new(("project-fav", id as usize), favorite)
            .hover_group(group.clone())
            .on_toggle(move |on, window, cx| toggle_favorite(&on, window, cx));
        // Las acciones aparecen con el cursor y el nombre se recorta para dejarles lugar
        // (sin cursor no ocupan nada); un favorito deja su estrella siempre a la vista. Con
        // la barra angosta quedan la estrella y «+» (lo demás está en el clic derecho).
        let (star_inline, star_hover) = if favorite { (Some(star), None) } else { (None, Some(star)) };
        let narrow = self.widths.get().side < SIDE_NARROW_W;
        // El cursor sobre la fila se guarda como estado (y redibuja): mostrar u ocultar
        // con `group_hover` cambiaría el layout entre prepaint y paint, y GPUI no lo admite.
        let row_hover = window.use_keyed_state(gpui::ElementId::from(("project-flat-hover", id as usize)), cx, |_, _| false);
        let hovered = *row_hover.read(cx);
        let actions = div()
            .flex_none()
            .flex()
            .items_center()
            .children(star_hover)
            .child(icon_action(
                ("project-new", id),
                "icons/plus.svg",
                crate::i18n::t("pill.code.view.newConversation"),
                cx.listener(move |view, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    view.page = super::Page::Chat;
                    view.new_chat(id, window, cx);
                }),
            ))
            .when(!narrow, |el| {
                el.child(icon_action(
                    ("ws-edit", id),
                    "icons/folder-open.svg",
                    crate::i18n::t("pill.code.sidebar.editSpaceEllipsis"),
                    cx.listener(move |view, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        view.open_edit_space(id, window, cx);
                    }),
                ))
                .child(icon_action(
                    ("ws-add", id),
                    "icons/folder-plus.svg",
                    crate::i18n::t("pill.code.view.addFolder"),
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.pick_folders(Some(id), cx);
                    }),
                ))
                .child(icon_action(
                    ("ws-remove", id),
                    "icons/x.svg",
                    crate::i18n::t("pill.code.view.removeFromList"),
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.remove_workspace(id, cx);
                    }),
                ))
            });
        let chevron = svg()
            .path("icons/chevron-right.svg")
            .size(px(12.))
            .flex_none()
            .text_color(faint())
            .when(!collapsed, |el| el.with_transformation(gpui::Transformation::rotate(gpui::percentage(0.25))));
        let row = nav_row(("ws", id), if collapsed { "icons/folder.svg" } else { "icons/folder-open.svg" }, name, selected, false)
            .group(group)
            .pl(px(6.))
            .child(crate::glide::mark_on(self.side_glide(cx), side_key(&format!("ws-{id}")), selected, None))
            .children(star_inline)
            .when(hovered, |el| el.child(actions))
            .on_hover(move |on, _, cx| {
                row_hover.update(cx, |hovered, cx| {
                    if *hovered != *on {
                        *hovered = *on;
                        cx.notify();
                    }
                })
            })
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_project(id, cx)));
        // Con Tab llega el foco a la fila y Enter o Espacio la pliegan, como en Expressive.
        let focus_id = gpui::ElementId::from(("project-focus", id as usize));
        let (focus, handle, ring_visible) = gpui_m3::interaction::use_focus(&focus_id, window, cx);
        let ring = gpui_m3::interaction::focus_ring(&focus_id, ring_visible, gpui::Corners::all(px(r_btn().min(18.))), window, cx);
        let row = gpui_m3::interaction::focusable(div().id(focus_id).relative(), &focus, &handle)
            .on_key_down(cx.listener(move |view, event: &gpui::KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                if !event.keystroke.modifiers.modified() && matches!(key, "enter" | "space") {
                    cx.stop_propagation();
                    view.toggle_project(id, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_space_menu(id, event.position, window, cx)),
            )
            .children(ring)
            .child(div().flex().items_center().child(div().w(px(14.)).flex_none().flex().justify_center().child(chevron)).child(div().flex_1().min_w(px(0.)).child(row)));
        let mut block = div().flex().flex_col().child(row);
        if !collapsed {
            block = block.child(self.project_convs(id, window, cx));
        }
        block
    }

    // --- Centro: encabezado, chat y caja de texto ---------------------------------------

    fn center(&self, ctx: PaneCtx, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.active_chat();
        let (maximized, controls) = (ctx.maximized, ctx.controls);
        // Según el ancho del panel, los botones pasan a solo ícono (con su tooltip) y,
        // más angosto aún, se quitan los que tienen atajo.
        let compact = ctx.fit != Fit::Wide;
        let tight = ctx.fit == Fit::Tight;
        let pane = ctx.pane;
        let has_workspace = self.workspaces.active().is_some();
        let loose = chat.is_some_and(|c| c.workspace == LOOSE);
        let title = match self.page {
            super::Page::History => crate::i18n::t("pill.code.view.history").into(),
            super::Page::Inbox => crate::i18n::t("pill.code.inbox.title").into(),
            super::Page::Chat => chat.map(|c| c.title.clone()).unwrap_or_else(|| crate::i18n::t("pill.code.view.newConversation").into()),
        };
        let changed = self.changed_files();
        // Terminal, Vista previa, Cambios y Archivos van como íconos con su globito, en
        // todos los anchos: con texto la barra se veía cargada.
        let icons = true;
        let header_tab = |id: &'static str, icon: &'static str, label: &'static str, on: bool| {
            div()
                .id(id)
                .h(px(34.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .rounded(px(r_btn().min(17.)))
                .cursor_pointer()
                .when(icons, |el| el.w(px(34.)).justify_center().tooltip(crate::hover::tip(label)))
                .when(!icons, |el| el.px(px(12.)))
                // El fondo de la elegida lo pone la píldora que se desliza (`side_glide`).
                .when(on, |el| el.text_color(on_accent_soft()))
                .when(!on, |el| el.text_color(fg()).hover(|el| el.bg(hover_bg())))
                .child(svg().path(icon).size(px(15.)).text_color(if on { on_accent_soft() } else { muted() }))
                .when(!icons, |el| el.child(label))
        };
        let side_glide = crate::glide::named(format!("code-side-tabs-{pane}"));
        let glass = t().style == Style::Glass;
        // En Liquid Glass por piezas (macOS 26), Terminal y Cambios/Archivos son
        // controles de AppKit: el vidrio, el brillo y la selección del sistema.
        let native = cfg!(target_os = "macos") && glass && backdrop::pieces();
        let terminal = if native { self.terminal_native(icons, window, cx) } else { self.terminal_button(icons, cx) };
        let native_tabs = (native && has_workspace && !loose && !tight).then(|| self.side_tabs_native(icons, changed, window, cx));
        // Con la conversación empezada, el título se renombra con un clic (como en la referencia).
        let renamable = self.page == super::Page::Chat && chat.is_some_and(|c| c.listed_session().is_some() && !c.items.is_empty());
        let renaming_here = self.rename_in_header && self.renaming.is_some();
        let title_el: AnyElement = if renaming_here {
            chrome::no_drag(div().w(px((ctx.width - 220.).clamp(120., 320.))).child(self.rename_field.clone())).into_any_element()
        } else if renamable {
            div()
                .id("header-title")
                .group("header-title")
                .max_w(px(420.))
                .min_w(px(0.))
                .flex_shrink(1.)
                .flex()
                .items_center()
                .gap(px(4.))
                .child(div().min_w(px(0.)).flex_shrink(1.).truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(chrome::no_drag(
                    div()
                        .id("header-rename")
                        .size(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(r_ctl().min(12.)))
                        .cursor_pointer()
                        .opacity(0.)
                        .group_hover("header-title", |el| el.opacity(1.))
                        .hover(|el| el.opacity(1.).bg(hover_bg()))
                        .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.renameChat")))
                        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.start_header_rename(window, cx)))
                        .child(gpui_m3::Icon::new("pen").size(px(12.)).color(muted())),
                ))
                .into_any_element()
        } else {
            div().max_w(px(420.)).min_w(px(0.)).flex_shrink(1.).truncate().font_weight(FontWeight::SEMIBOLD).child(title).into_any_element()
        };
        let header = div()
            .relative()
            .h(px(HEAD_H))
            .flex_none()
            .flex()
            .items_center()
            .overflow_hidden()
            .gap(px(if tight { 8. } else { 14. }))
            .pl(px(if compact { 14. } else { 22. }))
            .child(chrome::drag_backdrop(chrome::top_inset(t().gap)))
            .child(title_el)
            .child(div().flex_1())
            .child(chrome::no_drag(terminal))
            .when_some(native_tabs, |el, tabs| el.child(chrome::no_drag(tabs)))
            .when(has_workspace && !loose && !tight && !native, |el| {
                el.child(chrome::no_drag(crate::coach::anchor(
                    "code.panel",
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .mr(px(4.))
                        // En vidrio, las pestañas van juntas en una cápsula.
                        .when(glass && backdrop::pieces(), |el| el.p(px(3.)).rounded(px(20.)).child(backdrop::slot(backdrop::Piece::Glass { radius: 20. })))
                        .when(glass && !backdrop::pieces(), |el| el.p(px(3.)).rounded(px(20.)).border_1().border_color(line()).bg(t().control))
                        .when(!expressive(), |el| {
                            let selected = match self.side {
                                Some(Side::Changes) => Some(SIDE_CHANGES),
                                Some(Side::Files) => Some(SIDE_FILES),
                                _ => None,
                            };
                            let look = crate::glide::Look { fill: accent_soft(), radius: r_btn().min(17.), edge: None };
                            el.relative().child(crate::glide::indicator(side_glide.clone(), selected, look))
                        })
                        .when(expressive(), |el| {
                            let mut changes = gpui_m3::Button::new("tab-changes", crate::i18n::t("pill.code.view.changes"))
                                .icon("branch")
                                .text()
                                .size(gpui_m3::ButtonSize::Small)
                                .icon_only(icons)
                                .tooltip(crate::keymap::hint(crate::i18n::t("pill.code.view.changesTip")))
                                .selected(self.side == Some(Side::Changes))
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_side(Side::Changes, cx)));
                            if changed > 0 {
                                changes = changes.trailing(gpui_m3::Badge::new(changed.to_string()));
                            }
                            el.child(changes).child(
                                gpui_m3::Button::new("tab-files", crate::i18n::t("pill.code.view.files"))
                                    .icon("folder")
                                    .text()
                                    .size(gpui_m3::ButtonSize::Small)
                                    .icon_only(icons)
                                    .tooltip(crate::keymap::hint(crate::i18n::t("pill.code.view.filesTip")))
                                    .selected(self.side == Some(Side::Files))
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_side(Side::Files, cx))),
                            )
                        })
                        .when(!expressive(), |el| el.child(
                            header_tab("tab-changes", "icons/git-branch.svg", crate::i18n::t("pill.code.view.changes"), self.side == Some(Side::Changes))
                                .relative()
                                .child(crate::glass_pieces::morph_anchor(self.side_morph.clone(), SIDE_CHANGES, 17.))
                                .child(crate::glide::mark(side_glide.clone(), SIDE_CHANGES))
                                // En compacto el número queda en una burbuja, como en Expressive.
                                .when(changed > 0 && icons, |el| el.relative().child(count_badge(changed)))
                                .when(changed > 0 && !icons, |el| {
                                    el.child(
                                        div()
                                            .min_w(px(20.))
                                            .h(px(20.))
                                            .px(px(6.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded_full()
                                            .bg(accent())
                                            .text_size(px(11.))
                                            .text_color(on_accent())
                                            .child(changed.to_string()),
                                    )
                                })
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_side(Side::Changes, cx))),
                        )
                        .child(
                            header_tab("tab-files", "icons/folder.svg", crate::i18n::t("pill.code.view.files"), self.side == Some(Side::Files))
                                .relative()
                                .child(crate::glass_pieces::morph_anchor(self.side_morph.clone(), SIDE_FILES, 17.))
                                .child(crate::glide::mark(side_glide.clone(), SIDE_FILES))
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_side(Side::Files, cx))),
                        )),
                )))
            })
            .when(ctx.closable, |el| {
                el.child(chrome::no_drag(icon_action(
                    ("pane-close", pane),
                    "icons/x.svg",
                    crate::i18n::t("pill.code.view.closePane"),
                    cx.listener(move |view, _: &ClickEvent, window, cx| view.close_pane(pane, window, cx)),
                )))
            })
            .child(div().flex_none().w(px(if controls { 4. } else { 10. })))
            .when(controls, |el| el.when(!cfg!(target_os = "macos"), |el| el.child(controls_divider())).child(chrome::controls_colored(maximized, HEAD_H, fg(), hover_bg())));

        // Sin conversación: la invitación a empezar (el hilo de verdad es una lista virtual,
        // `thread_list.rs`).
        let empty = chat.is_none().then(|| {
            let text = if has_workspace {
                crate::i18n::t("pill.code.view.heroWork")
            } else {
                crate::i18n::t("pill.code.view.heroCreate")
            };
            if expressive() {
                // El estado vacío de M3, como el del chat suelto (`loose_notice`).
                return div()
                    .pt(px(110.))
                    .flex()
                    .justify_center()
                    .child(
                        gpui_m3::EmptyState::new(("pane-empty", ctx.pane))
                            .shape(gpui_m3::ShapeName::Cookie9)
                            .icon(if has_workspace { "chat" } else { "folder" })
                            .text(text),
                    );
            }
            div()
                .pt(px(140.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.))
                .child(svg().path("icons/agents/claude.svg").size(px(40.)).text_color(faint()))
                .child(div().text_size(px(15.)).text_color(muted()).child(text))
        });
        let error = self.error.clone();
        let t = t();
        // Sin conversación, el inicio de la referencia con la caja al centro, en los tres
        // estilos (`Hero`, `Chat.tsx:199`); las formas animadas son solo de Expressive.
        // Una página (Historial, «Por revisar») en vez de la conversación.
        let paged = self.page != super::Page::Chat;
        // Un chat suelto vacío también muestra el inicio, como en la referencia.
        // Y una vaciada con `/clear`: es una conversación nueva.
        let hero = !paged
            && chat.is_none_or(|c| c.items.is_empty() && ((c.workspace == LOOSE && c.session_id.is_none()) || c.cleared));
        let swap_frame = self.swap_frame(pane, chat, hero, paged, window, cx);
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .map(|el| center_fill(el, t.r_pane))
            .when(t.gap > 0., |el| {
                el.rounded(px(t.r_pane)).overflow_hidden().when(t.style == Style::Glass, |el| el.border_1().border_color(t.highlight.opacity(0.35)))
            })
            .child(header)
            .when_some(self.find_bar(cx), |el, bar| el.child(bar))
            // Un subagente: de quién es y cómo volver a la conversación principal.
            .when_some(chat.filter(|_| self.page == super::Page::Chat).and_then(|c| self.subagent_bar(c, cx)), |el, bar| el.child(bar))
            .child({
                // Entre el chat y una página, la nueva entra deslizándose desde su lado: la
                // página desde la derecha y el chat, de vuelta, desde la izquierda.
                let page = Enter::new(("page-swap", pane)).from(if paged { 24. } else { -24. }, 0.).on_change(self.page as u64);
                page.apply(div().flex_1().min_h(px(0.)).flex().flex_col(), window, cx)
            .when(hero, |el| el.child(self.hero(has_workspace, ctx.fit, pane, window, cx)))
            .when(self.page == super::Page::History, |el| el.child(self.history_view(window, cx)))
            .when(self.page == super::Page::Inbox, |el| el.child(self.inbox_view(cx)))
            .when(!hero && !paged, |el| {
                // Al cambiar de conversación, «fade through» (`swap.rs`): la anterior se desvanece
                // en una capa debajo y la nueva entra con fundido, subiendo unos píxeles.
                let side = self.thread_side(&ctx);
                let body = match (chat, empty) {
                    (Some(chat), _) => self.thread_list(chat, loose && chat.items.is_empty(), side, false, cx),
                    (None, Some(empty)) => empty.into_any_element(),
                    (None, None) => div().into_any_element(),
                };
                let ghost = swap_frame.ghost.and_then(|opacity| {
                    let from = self.swap.borrow().as_ref().and_then(|s| s.from.clone())?;
                    // Si la anterior se ve en otro panel, su lista ya se dibuja allí.
                    let elsewhere = self.panes.slots().iter().any(|(p, card)| *p != pane && card.as_deref() == Some(from.as_str()));
                    let chat = self.chats.iter().find(|c| c.key == from).filter(|_| !elsewhere)?;
                    let list = self.thread_list(chat, false, side, true, cx);
                    Some(div().id(("pane-thread-out", pane)).absolute().inset_0().opacity(opacity).child(list))
                });
                let thread = div().id(("pane-thread", pane)).flex_1().min_h(px(0.)).when(swap_frame != super::swap::Frame::REST, |el| {
                    el.relative().top(px(swap_frame.rise)).opacity(swap_frame.opacity)
                });
                el.child(div().relative().flex_1().min_h(px(0.)).flex().flex_col().children(ghost).child(thread.child(body)))
            })
            })
            .when_some(error, |el, error| {
                el.child(
                    div().w_full().when(super::style::chat_width() > 0., |el| el.max_w(px(super::style::chat_width())).mx_auto()).px(px(32.)).child(
                        div()
                            .id("code-error")
                            .mb(px(8.))
                            .p(px(12.))
                            .rounded(px(r_card()))
                            .bg(removed_bg())
                            .text_color(red())
                            .text_size(px(13.))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.error = None;
                                cx.notify();
                            }))
                            .child(tf("pill.code.view.errorDismiss", &[("error", &error)])),
                    ),
                )
            })
            .when((has_workspace || loose) && !hero && !paged, |el| {
                // Un subagente recibe sus mensajes de la conversación principal: en vez de la caja,
                // el aviso y el botón para ir a ella (sus permisos se contestan en el hilo).
                match chat.filter(|c| c.delegation.is_some()) {
                    Some(child) => el.child(self.subagent_composer(child, ctx.fit, cx)),
                    None => {
                        // Va después de la caja, así que `composer_bounds` ya es la de este cuadro.
                        let (foot, card) = (self.composer_foot_h.clone(), self.composer_bounds.clone());
                        let measure = canvas(move |b, _, _| foot.set(card.get().map_or(0., |card| f32::from(b.bottom() - card.bottom()).max(0.))), |_, _, _, _| {}).absolute().top_0().left_0().size_full();
                        el.child(crate::coach::anchor("code.composer", self.composer_box(chat.is_some_and(|c| c.busy), false, ctx.fit, ctx.pane, window, cx).relative().child(measure)))
                    }
                }
            })
            // La terminal va bajo el chat, como en la referencia (`Chat.tsx`); a la
            // derecha la pone `render`, junto al chat.
            .when(self.terminals.read(cx).dock() == super::terminal::Dock::Bottom, |el| el.child(self.terminals.clone()))
    }

    /// Anota qué muestra el panel y devuelve cómo va el cambio de conversación (`swap.rs`).
    /// Mientras no se asienta pide el cuadro siguiente: el aviso va a la sección del chat, la
    /// que se está dibujando, y no a la barra ni al panel derecho.
    fn swap_frame(&self, pane: usize, chat: Option<&super::Chat>, hero: bool, history: bool, window: &mut Window, cx: &mut Context<Self>) -> super::swap::Frame {
        let reduced = gpui_m3::MotionSettings::get(cx).reduced;
        let mut swap = self.swap.borrow_mut();
        let key = if history { None } else { chat.map(|c| c.key.as_str()) };
        super::swap::note(&mut swap, pane, key, !hero && !history && chat.is_some(), history, chat.map_or(0, |c| c.items.len()), reduced);
        let Some(at) = swap.as_ref().and_then(|s| s.at) else {
            return super::swap::Frame::REST;
        };
        let t = gpui_m3::motion::elapsed(at, cx);
        if reduced || t >= super::swap::total() {
            if let Some(s) = swap.as_mut() {
                s.at = None;
                s.from = None;
            }
            return super::swap::Frame::REST;
        }
        gpui_m3::motion::request_animation_frame(window);
        super::swap::frame(t)
    }

    /// Cómo va la entrada escalonada de la fila `ix` (de `rows`) del hilo `key` al abrirlo:
    /// opacidad y subida, o `None` si no le toca.
    pub(super) fn swap_row(&self, key: &str, ix: usize, rows: usize, cx: &gpui::App) -> Option<(f32, f32)> {
        let swap = self.swap.borrow();
        let s = swap.as_ref().filter(|s| s.key.as_deref() == Some(key))?;
        let t = gpui_m3::motion::elapsed(s.at?, cx);
        let order = super::swap::stagger_order(ix, rows)?;
        Some(super::swap::row(t, order)).filter(|frame| *frame != (1., 0.))
    }

    /// Desde qué parte del hilo `key` lo que llega entra con su animación: lo que ya estaba al
    /// abrirlo entra con el cambio de conversación (o ya estaba a la vista).
    pub(super) fn fresh_from(&self, key: &str) -> usize {
        self.swap.borrow().as_ref().filter(|s| s.key.as_deref() == Some(key)).map_or(0, |s| s.base_len)
    }

    /// El margen lateral del hilo: el del estilo más lo que haga falta para dejar la
    /// columna en el ancho de lectura elegido (`style::chat_width`), centrada.
    fn thread_side(&self, ctx: &PaneCtx) -> f32 {
        let side = ctx.side_pad();
        let width = super::style::chat_width();
        if width > 0. { side + (ctx.width - width).max(0.) / 2. } else { side }
    }

    /// Los paneles del chat (`split.rs`): cada uno con su conversación, en filas y
    /// columnas, con las rayas para cambiarles el tamaño y, mientras se arrastra una
    /// conversación de la barra, las zonas donde soltarla.
    fn chat_area(&mut self, window: &mut Window, maximized: bool, controls: bool, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dragging_chat && !cx.has_active_drag() {
            self.dragging_chat = false;
            self.pane_state.hint = None;
        }
        self.sync_panes();
        let gap = super::split::gap();
        let area = self.pane_area(window);
        let rects = self.panes.layout(area, gap);
        let multi = rects.len() > 1;
        let corner = controls_pane(&rects);
        let focused = self.panes.focused;
        // El activo se dibuja al final: anota las marcas de su hilo (`flag_bounds`) después de
        // que los demás no puedan pisarlas.
        let mut order: Vec<&(usize, Area)> = rects.iter().collect();
        order.sort_by_key(|(pane, _)| *pane == focused);

        let bounds = self.pane_state.bounds.clone();
        let view = cx.weak_entity();
        let mut root = div()
            .id("chat-area")
            .relative()
            .flex_1()
            .min_w(px(0.))
            // Una raya agarrada sigue al cursor aunque se salga de ella.
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, window, cx| {
                if view.drag_resize(event.position, event.pressed_button == Some(MouseButton::Left), window) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, _, cx| {
                    if view.pane_state.resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, _, cx| {
                    if view.pane_state.resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            // Mide el área de los paneles; si cambia de tamaño, se vuelve a repartir.
            .child(
                canvas(
                    move |b, _, cx| {
                        let changed = bounds.get().is_none_or(|old| old.size != b.size);
                        bounds.set(Some(b));
                        if changed {
                            let view = view.clone();
                            cx.defer(move |cx| {
                                let _ = view.update(cx, |_, cx| cx.notify());
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        for (pane, rect) in order {
            let (pane, rect) = (*pane, *rect);
            let ctx = PaneCtx {
                pane,
                fit: fit(rect.w),
                width: rect.w,
                controls: controls && corner == Some(pane),
                maximized,
                closable: multi,
            };
            let content = if pane == focused { self.center(ctx, window, cx).into_any_element() } else { self.split_pane(ctx, window, cx) };
            // Un panel que aparece con la vista ya dividida (el nuevo al soltar, o todos al
            // volver a un grupo) entra desde su lado con el resorte espacial; los que ya
            // estaban solo cambian de tamaño (animar el ancho rehace el hilo en cada cuadro).
            let content = if self.pane_state.enters(pane, multi) {
                let full_width = rect.w >= area.w * 0.75;
                let (dx, dy) = if full_width { (0., 16.) } else if rect.x + rect.w / 2. < area.w / 2. { (-24., 0.) } else { (24., 0.) };
                let gen = self.pane_state.layout_gen;
                Enter::new(SharedString::from(format!("pane-in-{gen}-{pane}")))
                    .from(dx, dy)
                    .apply(div().size_full().flex(), window, cx)
                    .child(content)
                    .into_any_element()
            } else {
                content
            };
            let mut wrapper = div().id(("pane", pane)).absolute().left(px(rect.x)).top(px(rect.y)).w(px(rect.w)).h(px(rect.h)).flex().child(content);
            if pane != focused {
                // Un clic en cualquier parte del panel lo vuelve el activo, antes de que lo
                // reciba lo que haya debajo (un botón del hilo, por ejemplo).
                wrapper = wrapper.capture_any_mouse_down(cx.listener(move |view, _: &MouseDownEvent, window, cx| view.focus_pane(pane, window, cx)));
            }
            if self.dragging_chat {
                wrapper = wrapper.child(self.drop_overlay(pane, rect, window, cx));
            }
            root = root.child(wrapper);
        }
        for (index, divider) in self.panes.dividers(area, gap).into_iter().enumerate() {
            let cursor = match divider.axis {
                crate::kit::panes::Axis::Row => CursorStyle::ResizeLeftRight,
                crate::kit::panes::Axis::Column => CursorStyle::ResizeUpDown,
            };
            // La raya de una columna empieza bajo el encabezado de los paneles, que es la
            // franja que mueve la ventana; y tapa (`occlude`) lo que tenga debajo: tomarla
            // nunca mueve la ventana.
            let mut grip = divider.grip;
            if divider.axis == crate::kit::panes::Axis::Row {
                let skip = HEAD_H.min(grip.h);
                grip.y += skip;
                grip.h -= skip;
            }
            root = root.child(
                div()
                    .id(("pane-divider", index))
                    .absolute()
                    .occlude()
                    .left(px(grip.x))
                    .top(px(grip.y))
                    .w(px(grip.w))
                    .h(px(grip.h))
                    .cursor(cursor)
                    .hover(|el| el.bg(accent().opacity(0.3)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            view.start_resize(&divider);
                            cx.notify();
                        }),
                    ),
            );
        }
        root
    }

    /// Las zonas de un panel para soltar una conversación: el contorno, y sobre la que
    /// está bajo el cursor, lo que ocuparía. La zona se mide contra el rectángulo de este
    /// mismo panel en la ventana (`event.bounds`), así la guía calza con la mitad del mouse.
    fn drop_overlay(&self, pane: usize, rect: Area, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let radius = t().r_pane.max(12.);
        let hint = self.pane_state.hint.filter(|(p, _)| *p == pane).map(|(_, zone)| zone);
        let replace = self.drop_replaces();
        let mut overlay = div()
            .id(("pane-drop", pane))
            .absolute()
            .occlude()
            .inset_0()
            .rounded(px(radius))
            .border_2()
            .border_color(accent().opacity(0.35))
            .on_drag_move::<ChatDrag>(cx.listener(move |view, event: &DragMoveEvent<ChatDrag>, _, cx| {
                let want = event.bounds.contains(&event.event.position).then(|| (pane, zone_in(event.bounds, event.event.position, replace)));
                match want {
                    Some(want) if view.pane_state.hint != Some(want) => {
                        view.pane_state.hint = Some(want);
                        cx.notify();
                    }
                    None if view.pane_state.hint.is_some_and(|(p, _)| p == pane) => {
                        view.pane_state.hint = None;
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .on_drop(cx.listener(move |view, drag: &ChatDrag, window, cx| {
                // Lo que mostraba la guía; sin guía (no hubo movimiento), lo que hay bajo el mouse.
                let zone = view.pane_state.hint.filter(|(p, _)| *p == pane).map(|(_, zone)| zone);
                let zone = zone.unwrap_or_else(|| view.zone_under(rect, window.mouse_position()));
                view.drop_chat(drag, pane, zone, window, cx);
            }));
        if let Some(zone) = hint {
            let preview = zone_preview(rect.w, rect.h, zone);
            // Al pasar de una mitad a la otra, la guía se desliza con el resorte espacial
            // (solo mientras se mueve; aparece ya en su lugar).
            let [x, y, w, h] = gpui_m3::motion::animate(
                SharedString::from(format!("pane-drop-preview-{pane}")),
                gpui_m3::Spring::SPATIAL,
                [preview.x, preview.y, preview.w, preview.h],
                window,
                cx,
            );
            overlay = overlay.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w.max(0.)))
                    .h(px(h.max(0.)))
                    .p(px(10.))
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            // Concéntrica con el panel: su radio menos el margen de 10.
                            .rounded(px((radius - 10.).max(4.)))
                            .border_2()
                            .border_color(accent().opacity(0.6))
                            .bg(accent().opacity(0.14))
                            .text_color(accent())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(zone.label()),
                    ),
            );
        }
        overlay
    }

    /// Un panel que no es el activo: su título, el hilo entero y una caja que, con un
    /// clic en cualquier parte del panel, lo vuelve el activo.
    fn split_pane(&self, ctx: PaneCtx, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let pane = ctx.pane;
        let key = self.panes.card_in(pane);
        let chat = key.as_ref().and_then(|k| self.chats.iter().find(|c| &c.key == k));
        let title: SharedString = chat.map_or_else(|| crate::i18n::t("pill.code.view.newConversation").into(), |c| c.title.clone().into());
        let header = div()
            .relative()
            .h(px(HEAD_H))
            .flex_none()
            .flex()
            .items_center()
            .overflow_hidden()
            .gap(px(10.))
            .pl(px(if ctx.fit == Fit::Wide { 22. } else { 14. }))
            .child(chrome::drag_backdrop(chrome::top_inset(t.gap)))
            .child(div().min_w(px(0.)).flex_shrink(1.).truncate().font_weight(FontWeight::SEMIBOLD).text_color(muted()).child(title))
            .child(div().flex_1())
            // Se cierra al presionar: el panel se enfoca con ese mismo mouse down (en la captura)
            // y, al enfocarse, su encabezado pasa a ser el principal, así que el clic ya no
            // llegaba a esta «×».
            .child(
                div()
                    .flex_none()
                    .occlude()
                    .mr(px(if ctx.controls { 4. } else { 14. }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            view.close_pane(pane, window, cx);
                        }),
                    )
                    .child(icon_action(("pane-close", pane), "icons/x.svg", crate::i18n::t("pill.code.view.closePane"), |_, _, _| {})),
            )
            .when(ctx.controls, |el| el.when(!cfg!(target_os = "macos"), |el| el.child(controls_divider())).child(chrome::controls_colored(ctx.maximized, HEAD_H, fg(), hover_bg())));
        let body = match chat {
            Some(chat) => self.thread_list(chat, false, self.thread_side(&ctx), false, cx),
            None => div().pt(px(80.)).px(px(16.)).text_center().text_color(muted()).child(crate::i18n::t("pill.code.view.noChatDrag")).into_any_element(),
        };
        let _ = window;
        // La caja de este panel: al enfocarlo, la caja de verdad pasa aquí. Ocupa lo mismo que
        // la de verdad (la caja y el lugar de sus chips abajo), así quedan alineadas. Los avisos
        // y la cola del panel activo no cuentan: aquí dejaban un hueco bajo la caja.
        let foot_h = self.composer_foot_h.get();
        // El alto de la caja vacía: lo que se escribe en el panel activo la hace crecer, y la
        // de este panel no tiene por qué crecer con ella.
        let card_now = self.composer_bounds.get().map_or(0., |b| f32::from(b.size.height));
        let at_rest = self.composer.read(cx).text().is_empty() && self.attachments.is_empty();
        let card_h = REST_CARD_H.with(|rest| {
            if at_rest && card_now > 0. {
                rest.set(card_now);
            }
            if rest.get() > 0. { rest.get() } else { card_now }
        });
        let side = match ctx.fit {
            Fit::Wide => 32.,
            Fit::Narrow => 20.,
            Fit::Tight => 14.,
        };
        let reply = div()
            .id(("pane-reply", pane))
            .px(px(18.))
            .flex()
            .flex_none()
            .map(|el| if foot_h > 0. && card_h > 0. { el.w_full().h(px(card_h)).items_start().pt(px(16.)) } else { el.mx(px(16.)).mb(px(14.)).h(px(52.)).items_center() })
            .overflow_hidden()
            .rounded(px(if expressive() { 28. } else { r_card() }))
            .bg(t.control)
            .text_color(muted())
            .cursor_text()
            .hover(|el| el.bg(t.control2))
            .child(div().min_w(px(0.)).truncate().child({
                let agent = chat.map_or("Claude", |c| c.agent_name());
                if chat.is_some_and(|c| c.busy) {
                    tf("pill.code.view.agentWorkingClick", &[("agent", &agent)])
                } else {
                    tf("pill.code.view.replyToClick", &[("agent", &agent)])
                }
            }));
        // Lo que se suelta en un panel sin foco (archivos, imágenes) va a su conversación: el
        // panel pasa a ser el activo y la caja de verdad, que llega con él, lo adjunta.
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .map(|el| center_fill(el, t.r_pane))
            .when(t.gap > 0., |el| el.rounded(px(t.r_pane)).overflow_hidden().when(t.style == Style::Glass, |el| el.border_1().border_color(t.highlight.opacity(0.35))))
            .drag_over::<gpui::ExternalPaths>(move |el, _, _, _| el.bg(t.control2))
            .on_drop(cx.listener(move |view, paths: &gpui::ExternalPaths, window, cx| {
                view.focus_pane(pane, window, cx);
                view.take_files(paths.paths().to_vec(), cx);
            }))
            .drag_over::<gpui::ExternalText>(move |el, _, _, _| el.bg(t.control2))
            .on_drop(cx.listener(move |view, text: &gpui::ExternalText, window, cx| {
                view.focus_pane(pane, window, cx);
                view.drop_external_text(text, window, cx);
            }))
            .child(header)
            .child(div().id(("pane-thread", pane)).flex_1().min_h(px(0.)).child(body))
            .child(if foot_h > 0. && card_h > 0. { div().flex_none().pb(px(foot_h)).px(px(side)).child(reply).into_any_element() } else { reply.into_any_element() })
            .into_any_element()
    }

    /// Lo que va al final del hilo: el modelo del próximo mensaje, las solicitudes de
    /// permiso (todas, como en la referencia) y «Trabajando…».
    pub(super) fn thread_footer(&self, chat: &super::Chat, cx: &mut Context<Self>) -> AnyElement {
        let mut footer = div().flex().flex_col().gap(px(if expressive() { 12. } else { 16. }));
        // Se eligió otro modelo con la conversación empezada: se grabará con el próximo mensaje.
        if let Some(pending) = chat.pending_model(&self.models, &self.configs.get(chat.workspace)) {
            footer = footer.child(model_mark(format!("model-next-{}", chat.key), tf("pill.code.view.pendingModel", &[("pending", &pending)]), true));
        }
        if !chat.permissions.is_empty() {
            footer = footer.child(self.permission_cards(chat, cx));
        }
        if expressive() {
            // La presencia del agente: una sola forma con dueño al final del chat. Mientras
            // hay turno queda montada (si escribe texto se atenúa, no se va: así su morph no
            // se reinicia a cada rato) y al terminar se vuelve un ✓ que se apaga solo.
            let pending = chat.pending(&self.chats);
            let mode = if chat.busy && chat.permissions.is_empty() {
                Some(Presence::Working { dim: !chat.working() })
            } else if chat.permissions.is_empty() && pending.any() {
                // Terminó su turno pero sigue algo corriendo: no es «Listo» todavía.
                Some(Presence::Waiting { label: pending.label() })
            } else if chat.permissions.is_empty() {
                chat.finished_at.filter(|at| at.elapsed().as_secs_f32() < DONE_SECS).map(|since| Presence::Done { since })
            } else {
                None
            };
            if let Some(mode) = mode {
                footer = footer.child(AgentPresence { mode });
            }
        } else if chat.working() {
            footer = footer.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(13.))
                    .text_color(muted())
                    .child(div().size(px(7.)).rounded_full().bg(accent()))
                    .child(tf("pill.code.view.agentWorking", &[("agent", &chat.agent_name())])),
            );
        }
        footer.into_any_element()
    }

    /// «Terminal» como control de AppKit (Liquid Glass por piezas).
    fn terminal_native(&self, compact: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let terminals = self.terminals.read(cx);
        let (on, count, devices) = (terminals.consoles_shown(), terminals.count(), terminals.devices_shown());
        let mut segments = vec![
            crate::native_controls::Segment {
                label: if count > 1 { format!("Terminal {count}") } else { "Terminal".into() },
                symbol: "terminal",
                tip: crate::keymap::hint("Terminal (Ctrl+J)").into(),
                selected: on,
            },
        ];
        // Dispositivos (emuladores) está escondido: ver `devices_view::enabled`.
        if super::devices_view::enabled() {
            segments.push(crate::native_controls::Segment {
                label: crate::i18n::t("pill.code.devices.title").into(),
                symbol: "iphone",
                tip: crate::i18n::t("pill.code.devices.title").into(),
                selected: devices,
            });
        }
        crate::native_controls::segmented("terminal", segments, compact, t().light, window, cx, |view, index, window, cx| {
            match index {
                0 => view.toggle_terminal(window, cx),
                _ => view.toggle_devices(window, cx),
            }
        })
        .into_any_element()
    }

    /// Cambios y Archivos como un control segmentado de AppKit. El panel derecho
    /// sigue saliendo de su segmento (`side_morph`).
    fn side_tabs_native(&self, compact: bool, changed: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::native_controls::Segment;
        let segments = vec![
            Segment {
                label: if changed > 0 { tf("pill.code.view.changesCount", &[("n", &changed)]) } else { crate::i18n::t("pill.code.view.changes").into() },
                symbol: "arrow.triangle.branch",
                tip: if changed > 0 && compact {
                    crate::keymap::hint_owned(tf("pill.code.view.changesCountTip", &[("n", &changed)]))
                } else {
                    crate::keymap::hint(crate::i18n::t("pill.code.view.changesTip")).into()
                },
                selected: self.side == Some(Side::Changes),
            },
            Segment {
                label: crate::i18n::t("pill.code.view.files").into(),
                symbol: "folder",
                tip: crate::keymap::hint(crate::i18n::t("pill.code.view.filesTip")).into(),
                selected: self.side == Some(Side::Files),
            },
        ];
        let anchor = |key| div().flex_1().h_full().relative().child(crate::glass_pieces::morph_anchor(self.side_morph.clone(), key, 17.));
        crate::native_controls::segmented("side-tabs", segments, compact, t().light, window, cx, |view, index, _, cx| {
            view.toggle_side(if index == 0 { Side::Changes } else { Side::Files }, cx)
        })
        .mr(px(4.))
        .child(div().absolute().top_0().left_0().size_full().flex().child(anchor(SIDE_CHANGES)).child(anchor(SIDE_FILES)))
        .into_any_element()
    }

    /// «Terminal» en la barra superior, con cuántas hay si son varias (`Chat.tsx:82`).
    fn terminal_button(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(self.console_button(compact, cx))
            .when(super::devices_view::enabled(), |el| el.child(self.devices_button(compact, cx)))
            .into_any_element()
    }

    /// «Dispositivos» en la barra superior: los emuladores de Android y el simulador de iOS.
    fn devices_button(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let on = self.terminals.read(cx).devices_shown();
        let label = crate::i18n::t("pill.code.devices.title");
        if expressive() {
            return gpui_m3::Button::new("tab-devices", label)
                .icon("cpu")
                .text()
                .size(gpui_m3::ButtonSize::Small)
                .icon_only(compact)
                .tooltip(label)
                .selected(on)
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.toggle_devices(window, cx)))
                .into_any_element();
        }
        div()
            .id("tab-devices")
            .h(px(34.))
            .flex()
            .flex_none()
            .items_center()
            .when(compact, |el| el.w(px(34.)).justify_center())
            .when(!compact, |el| el.px(px(12.)))
            .gap(px(7.))
            .rounded(px(r_btn().min(17.)))
            .cursor_pointer()
            .tooltip(crate::hover::tip(label))
            .when(on, |el| el.bg(accent_soft()).text_color(on_accent_soft()))
            .when(!on, |el| el.text_color(fg()).hover(|el| el.bg(hover_bg())))
            .child(svg().path("icons/smartphone.svg").size(px(15.)).text_color(if on { on_accent_soft() } else { muted() }))
            .when(!compact, |el| el.child(label))
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.toggle_devices(window, cx)))
            .into_any_element()
    }

    /// «Terminal» en la barra superior, con cuántas hay si son varias.
    fn console_button(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let terminals = self.terminals.read(cx);
        let (on, count) = (terminals.consoles_shown(), terminals.count());
        if expressive() {
            let mut button = gpui_m3::Button::new("tab-terminal", "Terminal")
                .icon("terminal")
                .text()
                .size(gpui_m3::ButtonSize::Small)
                .icon_only(compact)
                .tooltip(crate::keymap::hint("Terminal (Ctrl+J)"))
                .selected(on)
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.toggle_terminal(window, cx)));
            if count > 1 {
                button = button.trailing(gpui_m3::Badge::new(count.to_string()));
            }
            return button.into_any_element();
        }
        div()
            .id("tab-terminal")
            .h(px(34.))
            .flex()
            .flex_none()
            .items_center()
            .when(compact, |el| el.w(px(34.)).justify_center())
            .when(!compact, |el| el.px(px(12.)))
            .gap(px(7.))
            .rounded(px(r_btn().min(17.)))
            .cursor_pointer()
            .tooltip(crate::hover::tip(crate::keymap::hint("Terminal (Ctrl+J)")))
            .when(on, |el| el.bg(accent_soft()).text_color(on_accent_soft()))
            .when(!on, |el| el.text_color(fg()).hover(|el| el.bg(hover_bg())))
            .child(svg().path("icons/square-terminal.svg").size(px(15.)).text_color(if on { on_accent_soft() } else { muted() }))
            .when(!compact, |el| el.child("Terminal"))
            .when(count > 1 && !compact, |el| el.child(div().text_size(px(11.)).text_color(muted()).child(count.to_string())))
            .when(count > 1 && compact, |el| el.relative().child(count_badge(count)))
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.toggle_terminal(window, cx)))
            .into_any_element()
    }

    /// El carrusel del inicio en Expressive: primero las últimas conversaciones del proyecto
    /// (retomarlas es lo más común) y después las sugerencias. Cada tarjeta lleva una forma M3
    /// con su ícono, sobre un contenedor tonal que rota entre primario, secundario y terciario;
    /// el texto va en el color «on» de ese contenedor, así se lee en claro y en oscuro.
    fn hero_carousel(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_m3::{Carousel, CarouselItem, Icon, Shape, ShapeName};
        let scheme = gpui_m3::Theme::of(cx).clone();
        let workspace = self.workspaces.active_id();
        let superseded = self.superseded_sessions();
        let mut recents: Vec<SessionInfo> = workspace
            .and_then(|id| self.history.get(&id))
            .into_iter()
            .flatten()
            .filter(|info| !superseded.contains(&info.session_id) && !self.is_settled(&info.session_id) && self.marks.subagent_parent(&info.session_id).is_none())
            .cloned()
            .collect();
        recents.sort_by(|a, b| b.modified.unwrap_or(0.).total_cmp(&a.modified.unwrap_or(0.)));
        recents.truncate(4);
        // `PILL_CODE_CHAT=1` (desarrollo): abre la conversación más reciente al arrancar, para
        // revisar la vista del chat con capturas, sin tocar el mouse. Una sola vez por proceso.
        if std::env::var_os("PILL_CODE_CHAT").is_some() {
            static OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if let (Some(space), Some(info)) = (workspace, recents.first().cloned()) {
                if !OPENED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    let view = cx.entity().downgrade();
                    window.defer(cx, move |window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            view.open_session(space, info, window, cx);
                            // `PILL_CODE_SIDE=changes|files|term`: además, ese panel abierto.
                            let side = match std::env::var("PILL_CODE_SIDE").as_deref() {
                                Ok("changes") => Some(super::Side::Changes),
                                Ok("files") => Some(super::Side::Files),
                                Ok("term") => Some(super::Side::Term),
                                _ => None,
                            };
                            if side.is_some() {
                                view.set_side(side, cx);
                            }
                        });
                    });
                }
            }
        }
        let tones = [
            (scheme.primary_container, scheme.on_primary_container, ShapeName::Cookie9),
            (scheme.secondary_container, scheme.on_secondary_container, ShapeName::Clover4),
            (scheme.tertiary_container, scheme.on_tertiary_container, ShapeName::SoftBurst),
        ];
        let card = |n: usize, icon: &'static str, title: String, sub: String| {
            let (bg, ink, shape) = tones[n % tones.len()];
            CarouselItem::element(
                div()
                    .size_full()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(Shape::new(shape).size(px(30.)).color(ink.opacity(0.14)).child(Icon::new(icon).size(px(15.)).color(ink)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(ink).line_clamp(2).child(title))
                            .child(div().text_size(px(11.5)).text_color(ink.opacity(0.75)).truncate().child(sub)),
                    ),
            )
            .background(bg)
        };
        let mut items = Vec::new();
        for (n, info) in recents.iter().enumerate() {
            let title = if info.title.trim().is_empty() { crate::i18n::t("pill.code.view.untitled").to_string() } else { info.title.clone() };
            // Como en la lista: la rama principal o «HEAD» (sin rama) no dicen nada.
            let sub = info.branch.clone().filter(|b| !matches!(b.as_str(), "main" | "master" | "HEAD")).map(|b| format!("{} · {b}", crate::i18n::t("pill.code.view.resume"))).unwrap_or_else(|| crate::i18n::t("pill.code.view.resume").to_string());
            items.push(card(n, "history", title, sub));
        }
        for (n, (icon, label, prompt)) in SUGGESTIONS.iter().enumerate() {
            items.push(card(recents.len() + n, icon, crate::i18n::t(*label).to_string(), crate::i18n::t(*prompt).to_string()));
        }
        let view = cx.entity().downgrade();
        let opened: Vec<(u64, SessionInfo)> = recents.into_iter().filter_map(|info| workspace.map(|w| (w, info))).collect();
        // Más bajas: el ícono y el título bastan, el resto era aire.
        Carousel::multi_browse("hero-carousel").height(px(110.)).items(items).on_select(move |index, window, cx| {
            let opened = opened.clone();
            let _ = view.update(cx, |view, cx| match opened.get(index) {
                Some((workspace, info)) => view.open_session(*workspace, info.clone(), window, cx),
                None => {
                    if let Some((_, _, prompt)) = SUGGESTIONS.get(index - opened.len()) {
                        view.prefill(crate::i18n::t(*prompt), window, cx);
                    }
                }
            });
        })
    }

    /// El inicio: las formas (solo Expressive), «¿Qué construimos hoy?», el proyecto,
    /// la caja de texto y las sugerencias. Formal y Glass usan sus tokens: el proyecto
    /// es un chip sin borde y las sugerencias, chips con borde (de vidrio en Glass).
    fn hero(&self, has_workspace: bool, fit: Fit, pane: usize, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_m3::{Icon, Shape, ShapeName};
        let scheme = gpui_m3::Theme::of(cx).clone();
        // Al pasar el cursor por el grupo, cada blob se vuelve una forma M3 y regresa.
        let hovered = self.hero_hover;
        // Las formas respiran y giran un rato al aparecer el inicio y mientras el cursor está
        // sobre ellas; después se quedan quietas en su pose. Van dentro de la sección del chat:
        // a 30 cuadros por segundo la rehacían entera mientras el inicio estaba a la vista.
        let awake = window.use_keyed_state("hero-awake", cx, |_, _| std::time::Instant::now());
        // Se mueven mientras alguien interactúa (cursor, escritura) y la ventana está activa; después
        // quedan quietas y la pantalla deja de pedir cuadros (`hero_should_animate`, `enter.rs`).
        let reduced = gpui_m3::MotionSettings::get(cx).reduced;
        // El cursor quieto sobre las formas no las mantiene vivas: entrar o salir de ellas ya reinicia `awake`.
        let live = super::enter::hero_should_animate(std::time::Instant::now(), *awake.read(cx), window.is_window_active(), reduced).is_some();
        let awake_move = awake.clone();
        let shapes = div()
            .id("hero-shapes-hover")
            .on_hover(cx.listener(move |view, on: &bool, _, cx| {
                view.hero_hover = *on;
                awake.update(cx, |at, _| *at = std::time::Instant::now());
                cx.notify();
            }))
            .h(px(84.))
            .mb(px(4.))
            .flex()
            .justify_center()
            .child(
                div().h_full().flex().items_end().pb(px(6.)).mr(px(-8.)).child(
                    Shape::new(ShapeName::Pebble).size(px(30.)).color(scheme.secondary_container).breathe(ShapeName::Blob2, 5.).spin(18.).breathe_on_hover("hero-shape-a", ShapeName::Sunny).hovered(hovered).ambient(live),
                ),
            )
            .child(
                div().h_full().flex().items_center().child(
                    // Formas blandas, sin lóbulos ni puntas: respiran de un blob a otro.
                    Shape::new(ShapeName::Blob)
                        .size(px(68.))
                        .color(scheme.primary_container)
                        .breathe(ShapeName::Blob2, 7.)
                        .breathe_on_hover("hero-shape-b", ShapeName::Cookie9)
                        .hovered(hovered)
                        .spin(40.)
                        .ambient(live)
                        .child(Icon::new("spark").size(px(28.)).color(scheme.on_primary_container)),
                ),
            )
            .child(
                div().h_full().flex().items_start().pt(px(4.)).ml(px(-10.)).child(
                    Shape::new(ShapeName::Blob2).size(px(40.)).color(scheme.tertiary_container).breathe(ShapeName::Pebble, 9.).spin(-26.).breathe_on_hover("hero-shape-c", ShapeName::Clover4).hovered(hovered).ambient(live),
                ),
            );
        let m3 = expressive();
        let t = t();
        let title = div()
            .mb(px(if m3 { 22. } else { 20. }))
            .text_center()
            .text_size(px(if m3 { 28. } else { 26. }))
            .line_height(px(if m3 { 36. } else { 32. }))
            .font_weight(FontWeight(if m3 { 620. } else { 600. }))
            .child(crate::i18n::t("pill.code.view.buildToday"));
        let loose = self.in_loose_chat();
        // El chip muestra el estado real: el proyecto o «Sin proyecto» (también sin
        // proyecto activo: el inicio parte así por defecto).
        let project = match self.workspaces.active().filter(|_| !loose) {
            Some(workspace) => workspace.name.clone(),
            None => crate::i18n::t("pill.code.view.noProject").to_string(),
        };
        let has_projects = !self.workspaces.list().is_empty();
        // En Expressive, tonal; en Formal y Glass, el `chip ghost` de la referencia.
        // Mínimo 44 px de alto: es el objetivo principal del inicio junto a la caja.
        let (picker_fg, picker_icon) = if m3 { (scheme.on_primary_container, scheme.on_primary_container) } else { (fg(), muted()) };
        let picker = div()
            .id("hero-project")
            .h(px(44.))
            .pl(px(8.))
            .pr(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_color(picker_fg)
            .text_size(px(13.))
            .cursor_pointer()
            .map(|el| {
                if m3 {
                    el.rounded(px(8.)).bg(scheme.primary_container).font_weight(FontWeight::SEMIBOLD)
                } else {
                    el.rounded(px(r_chip())).font_weight(FontWeight::MEDIUM).hover(|el| el.bg(hover_bg()))
                }
            })
            .on_click(cx.listener(|view, event: &ClickEvent, window, cx| {
                // En macOS, el menú del sistema (`NSMenu`); en los demás, el dibujado.
                if cfg!(target_os = "macos") {
                    view.native_project_menu(event.position(), window, cx);
                } else {
                    view.toggle_menu(Menu::Project, event.position(), cx);
                }
            }))
            .child(Icon::new(if loose { "chat" } else { "folder" }).size(px(14.)).color(picker_icon))
            .child(project)
            .child(Icon::new("chevron-down").size(px(12.)).color(picker_icon));
        let mut suggestions = div().mt(px(20.)).flex().flex_wrap().justify_center().gap(px(8.));
        // Expressive las lleva en el carrusel (`hero_carousel`); aquí, Formal y Glass.
        for (index, (icon, label, prompt)) in SUGGESTIONS.iter().enumerate().filter(|_| !m3) {
            let (label, prompt) = (crate::i18n::t(*label), crate::i18n::t(*prompt));
            let prefill = cx.listener(move |view, _: &ClickEvent, window, cx| view.prefill(prompt, window, cx));
            // `.suggestion` de la referencia: con borde en Formal; en Glass, de vidrio.
            let glass = t.style == Style::Glass;
            suggestions = suggestions.child(
                div()
                    .id(("suggest", index))
                    .h(px(32.))
                    .pl(px(10.))
                    .pr(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .map(|el| {
                        if glass && backdrop::pieces() {
                            el.rounded_full().child(backdrop::slot(backdrop::Piece::Glass { radius: 16. })).text_color(fg())
                        } else if glass {
                            el.rounded_full().bg(t.raised).border_1().border_color(t.highlight.opacity(0.35)).text_color(fg())
                        } else {
                            el.rounded(px(r_chip())).border_1().border_color(line()).text_color(muted())
                        }
                    })
                    .hover(|el| el.bg(hover_bg()).text_color(fg()))
                    .on_click(prefill)
                    .child(Icon::new(*icon).size(px(15.)).color(accent()))
                    .child(label),
            );
        }
        let suggestions = if m3 { div().mt(px(20.)).w_full().child(self.hero_carousel(window, cx)) } else { suggestions };
        let setup = self.setup_card(window, cx);
        let needs_setup = setup.is_some();
        // Expressive: formas de M3 repartidas por los bordes del fondo, tenues y lentas, para que
        // el inicio no quede vacío sin competir con el título ni la caja de texto.
        let backdrop = m3.then(|| {
            let soft = |color: Hsla| color.opacity(0.5);
            // (forma, hacia cuál respira, tamaño, x e y como fracción del área, color, giro en s)
            let scattered = [
                (ShapeName::Cookie9, ShapeName::Sunny, 92., 0.07, 0.12, soft(scheme.primary_container), 60.),
                (ShapeName::Clover4, ShapeName::Flower, 64., 0.88, 0.10, soft(scheme.tertiary_container), -48.),
                (ShapeName::Pill, ShapeName::Pebble, 70., 0.95, 0.52, soft(scheme.secondary_container), 0.),
                (ShapeName::SoftBurst, ShapeName::Cookie9, 110., 0.86, 0.90, soft(scheme.primary_container), 80.),
                (ShapeName::Gem, ShapeName::Diamond, 40., 0.30, 0.94, soft(scheme.tertiary_container), -36.),
                (ShapeName::Arch, ShapeName::SemiCircle, 76., 0.03, 0.66, soft(scheme.secondary_container), 0.),
                (ShapeName::Flower, ShapeName::Puffy, 34., 0.22, 0.30, soft(scheme.secondary_container), 30.),
                (ShapeName::Puffy, ShapeName::PuffyDiamond, 30., 0.76, 0.34, soft(scheme.primary_container), -24.),
            ];
            // La entrada va en un hijo `relative`, no en la capa: `Enter` la volvería `relative`
            // mientras dura y, metida en el flujo, empujaría el contenido hacia abajo.
            let mut fade = div().relative().size_full();
            for (index, (shape, other, size, x, y, color, spin)) in scattered.into_iter().enumerate() {
                // Respiran y giran a su ritmo, y además van a la deriva: solo se mueve el dibujo.
                let mut piece = Shape::new(shape)
                    .size(px(size))
                    .color(color)
                    .breathe(other, 5. + index as f32 * 1.1)
                    .rotate(index as f32 * 0.8)
                    .drift(10. + size * 0.14, 11. + index as f32 * 2.3)
                    .ambient(live);
                piece = piece.spin(if spin != 0. { spin * 0.5 } else if index % 2 == 0 { 70. } else { -55. });
                fade = fade.child(div().absolute().left(gpui::relative(x)).top(gpui::relative(y)).ml(px(-size / 2.)).mt(px(-size / 2.)).child(piece));
            }
            let layer = div().absolute().top_0().left_0().size_full().overflow_hidden();
            layer.child(rise("hero-backdrop", 0.2, fade, window, cx))
        });
        div()
            .id("code-hero")
            // Mover el cursor por el inicio lo «despierta» (como antes solo hacía pasar por las formas).
            .on_mouse_move(cx.listener(move |_, _: &MouseMoveEvent, _, cx| {
                if awake_move.read(cx).elapsed() > std::time::Duration::from_millis(500) {
                    awake_move.update(cx, |at, _| *at = std::time::Instant::now());
                    cx.notify();
                }
            }))
            .relative()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .px(px(24.))
            .flex()
            .flex_col()
            .justify_center()
            .children(backdrop)
            .child(
                div()
                    .w_full()
                    .max_w(px(HERO_W))
                    .mx_auto()
                    .pb(px(96.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    // Los hijos suben uno tras otro con resorte (`m3-rise`, `motion.css:391`); el
                    // título no (en la referencia anima su peso y su ancho aparte).
                    .when(m3, |el| el.child(rise("hero-shapes", 0., div().child(shapes), window, cx)))
                    .child(title)
                    // Sin ningún proyecto se explica qué es uno; si no, el inicio va directo.
                    .when(!has_projects, |el| {
                        el.child(rise(
                            "hero-help",
                            0.04,
                            div().w_full().text_center().text_size(px(13.)).text_color(t.muted).child(crate::i18n::t("pill.code.view.noProjectHelp")),
                            window,
                            cx,
                        ))
                    })
                    .child(rise(
                        "hero-picker",
                        0.06,
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(8.))
                            .flex_wrap()
                            .child(crate::coach::anchor("code.project", picker))
                            .child(
                                gpui_m3::Button::new("hero-add-project", crate::i18n::t("pill.code.view.addProject"))
                                    .tonal()
                                    .icon("folder-plus")
                                    .size(gpui_m3::ButtonSize::Medium)
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.pick_folders(None, cx))),
                            ),
                        window,
                        cx,
                    ))
                    // Si falta Node, Claude Code o su sesión, primero eso (`setup.rs`).
                    .when_some(setup, |el, setup| el.child(rise("hero-setup", 0.09, div().child(setup), window, cx)))
                    // El compositor siempre: visible y enfocado desde el primer instante.
                    .child({
                        let composer = self.composer_box(false, true, fit, pane, window, cx);
                        crate::coach::anchor("code.composer", rise("hero-composer", 0.12, composer, window, cx))
                    })
                    .when(has_workspace && !loose && !needs_setup, |el| el.child(rise("hero-suggestions", 0.18, suggestions, window, cx))),
            )
    }


    /// Una fila marcada lleva otro fondo (y destella al saltar a ella); se
    /// anota dónde quedó para «Siguiente mensaje marcado».
    fn flag_frame(&self, index: usize, flagged: bool, el: AnyElement) -> AnyElement {
        let flash = self.flash == Some(index);
        if !flagged && !flash {
            return el;
        }
        let bounds = self.flag_bounds.clone();
        div()
            .relative()
            .mx(px(-8.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(r_card()))
            .bg(if flash { accent().opacity(0.22) } else { accent_soft().opacity(0.5) })
            .child(
                canvas(move |b, _, _| {
                    bounds.borrow_mut().insert(index, b);
                }, |_, _, _, _| {})
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(el)
            .into_any_element()
    }

    /// El botón «Marcar» bajo un mensaje: se ve al pasar el cursor, o siempre si está marcado.
    fn flag_button(&self, index: usize, flagged: bool, cx: &mut Context<Self>) -> AnyElement {
        let toggle = cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_flag(index, cx));
        let label = if flagged { crate::i18n::t("pill.code.view.flagged") } else { crate::i18n::t("pill.code.view.flag") };
        if expressive() {
            return gpui_m3::Button::new(("flag", index), label)
                .variant(gpui_m3::ButtonVariant::Ghost)
                .size(gpui_m3::ButtonSize::Tiny)
                .icon("bookmark")
                .selected(flagged)
                .label_on_hover(true)
                .on_click(toggle)
                .into_any_element();
        }
        div()
            .id(("flag", index))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(6.))
            .h(px(24.))
            .rounded(px(8.))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(if flagged { accent() } else { muted() })
            .hover(|el| el.bg(hover_bg()))
            .on_click(toggle)
            .child(gpui_m3::Icon::new("bookmark").size(px(12.)).color(if flagged { accent() } else { muted() }))
            .child(label)
            .into_any_element()
    }

    pub(super) fn item(&self, chat: &super::Chat, index: usize, item: &Item, flagged: bool, fresh: bool, cx: &mut Context<Self>) -> AnyElement {
        let key = chat.key.as_str();
        let streaming = chat.is_streaming(index);
        // Lo que llega en trozos entra con un fundido corto, por trozo (`Chat::fades`).
        let fades = if streaming && !gpui_m3::MotionSettings::get(cx).reduced { chat.fades(index) } else { Vec::new() };
        let row = match item {
            Item::User { .. } | Item::Text(_) => self.message(key, index, item, flagged, fresh, streaming, fades, cx),
            Item::Compact => compact_mark(format!("compact-{key}-{index}")),
            _ => self.other_item(chat, index, item, fresh, cx),
        };
        self.flag_frame(index, flagged, row)
    }

    /// Un mensaje del usuario o una respuesta, con sus acciones (copiar y marcar).
    #[allow(clippy::too_many_arguments)]
    /// Los pegados largos que llevó un mensaje, como chips de archivo: al pasar el cursor se
    /// ven sus primeras líneas y, con un clic, se abre el archivo en el editor.
    fn pasted_chips(&self, key: &str, index: usize, refs: Vec<super::PastedRef>, cx: &mut Context<Self>) -> Option<Div> {
        if refs.is_empty() {
            return None;
        }
        let mut row = div().flex().flex_wrap().gap(px(6.));
        for (n, pasted) in refs.into_iter().enumerate() {
            let label = tf("pill.code.view.pastedSent", &[("lines", &pasted.lines)]);
            let path = pasted.path.clone();
            let open = cx.listener(move |view, _: &ClickEvent, _, cx| view.open_file(path.clone(), cx));
            let preview_path = pasted.path;
            // El archivo se lee solo al mostrar el globito, no en cada cuadro.
            let preview = move |window: &mut Window, cx: &mut gpui::App| {
                let text = match std::fs::read_to_string(&preview_path) {
                    Ok(text) => pasted_preview(&text),
                    Err(_) => crate::i18n::t("pill.code.view.pastedMissing").to_string(),
                };
                crate::hover::tip_text(text.into())(window, cx)
            };
            row = row.child(
                div()
                    .id(SharedString::from(format!("pasted-{key}-{index}-{n}")))
                    .tooltip(preview)
                    .child(
                        gpui_m3::Chip::new(SharedString::from(format!("pasted-chip-{key}-{index}-{n}")), label)
                            .leading(svg().path("icons/file.svg").size(px(16.)).text_color(muted()))
                            .on_click(open),
                    ),
            );
        }
        Some(row)
    }

    /// La cita con que empezó un mensaje, con una barra a la izquierda y el texto atenuado.
    fn quote_block(&self, text: String) -> Div {
        div()
            .border_l_2()
            .border_color(accent_line())
            .pl(px(10.))
            .py(px(2.))
            .text_size(px(13.))
            .line_height(px(19.))
            .text_color(muted())
            .child(text)
    }

    /// Los archivos adjuntos que llevó un mensaje, como chips con su nombre: un clic los abre.
    fn attached_chips(&self, key: &str, index: usize, files: Vec<String>, cx: &mut Context<Self>) -> Option<Div> {
        if files.is_empty() {
            return None;
        }
        let mut row = div().flex().flex_wrap().gap(px(6.));
        for (n, file) in files.into_iter().enumerate() {
            let label = file_name(std::path::Path::new(&file));
            let open = cx.listener(move |view, _: &ClickEvent, _, cx| view.open_attached(&file, cx));
            row = row.child(
                // Un nombre largo (los de WhatsApp) se salía de la burbuja: se corta
                // con puntos suspensivos.
                gpui_m3::Chip::new(SharedString::from(format!("attached-chip-{key}-{index}-{n}")), label)
                    .leading(svg().path("icons/file.svg").size(px(16.)).text_color(muted()))
                    .max_w(px(320.))
                    .on_click(open),
            );
        }
        Some(row)
    }

    fn message(&self, key: &str, index: usize, item: &Item, flagged: bool, fresh: bool, streaming: bool, fades: Vec<(usize, f32)>, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from(format!("msg-{index}"));
        let flag = self.flag_button(index, flagged, cx);
        let actions = |el: Div| {
            el.when(!flagged, |el| el.invisible().group_hover(group.clone(), |el| el.visible()))
        };
        // Las imágenes que llevó el mensaje, como miniaturas sobre su texto.
        let thumbs = |images: &[std::sync::Arc<gpui::Image>]| {
            (!images.is_empty()).then(|| {
                div().flex().flex_wrap().gap(px(6.)).children(images.iter().enumerate().map(|(n, image)| {
                    let mut thumb = gpui_m3::ImageThumb::new(SharedString::from(format!("thumb-{key}-{index}-{n}")), image.clone())
                        .size(px(96.));
                    if let Some((width, height)) = super::chat::image_size(image) {
                        thumb = thumb.aspect(width, height);
                    }
                    thumb
                }))
            })
        };
        match item {
            Item::User { text, images, .. } if expressive() => {
                let copy = text.clone();
                let (shown, refs) = super::split_pasted_refs(text);
                let (quote, shown) = super::split_quote(shown);
                let (shown, files) = super::split_attached_files(shown);
                let shown = shown.to_string();
                let quote = quote.map(|quote| self.quote_block(quote));
                let separate = !shown.is_empty() || !files.is_empty();
                let pasted = self.pasted_chips(key, index, refs, cx);
                let attached = self.attached_chips(key, index, files, cx);
                div()
                    .group(group.clone())
                    .flex()
                    .flex_col()
                    .items_end()
                    .child(
                        gpui_m3::Bubble::custom(gpui_m3::BubbleKind::User)
                            .when(fresh, |b| b.entrance(SharedString::from(format!("bubble-{key}-{index}")), 0.))
                            .when_some(quote, |el, block| el.child(block.mb(px(8.))))
                            .when_some(thumbs(images), |el, row| el.child(row.mb(px(if shown.is_empty() && pasted.is_none() && attached.is_none() { 0. } else { 8. }))))
                            .when(!shown.is_empty(), |el| el.child(gpui_m3::SelectableText::new(SharedString::from(format!("user-{key}-{index}")), shown.clone())))
                            .when_some(attached, |el, row| el.child(row.when(!shown.is_empty(), |row| row.mt(px(8.)))))
                            .when_some(pasted, |el, row| el.child(row.mt(px(if separate { 8. } else { 0. })))),
                    )
                    .child(
                        // Copiar y Marcar bajo el mensaje, a la derecha como la burbuja.
                        div()
                            .mt(px(2.))
                            .mb(px(-4.))
                            .flex()
                            .gap(px(2.))
                            .child(
                                div().invisible().group_hover(group.clone(), |el| el.visible()).child(
                                    gpui_m3::Button::new(("copy", index), crate::i18n::t("pill.code.view.copy"))
                                        .variant(gpui_m3::ButtonVariant::Ghost)
                                        .size(gpui_m3::ButtonSize::Tiny)
                                        .icon("copy")
                                        .label_on_hover(true)
                                        .confirm(crate::i18n::t("pill.code.view.copied"), std::time::Duration::from_millis(1400))
                                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                                ),
                            )
                            .child(actions(div().child(flag))),
                    )
                    .into_any_element()
            }
            Item::User { text, images, .. } => {
                let copy_button = self.flat_copy(index, text.clone(), group.clone(), cx);
                let (shown, refs) = super::split_pasted_refs(text);
                let (quote, shown) = super::split_quote(shown);
                let (shown, files) = super::split_attached_files(shown);
                let shown = shown.to_string();
                let quote = quote.map(|quote| self.quote_block(quote));
                let separate = !shown.is_empty() || !files.is_empty();
                let pasted = self.pasted_chips(key, index, refs, cx);
                let attached = self.attached_chips(key, index, files, cx);
                // El mensaje guarda el alto de sus botones (que van debajo): así no
                // pisan lo que sigue y el cursor no sale del mensaje al ir a ellos.
                div()
                .group(group.clone())
                .relative()
                .pb(px(ACTIONS_H))
                .flex()
                .justify_end()
                .child(
                    div()
                        // Con «Completo» la burbuja guarda el tope de siempre: una línea de lado a lado no se lee.
                        .max_w(px(if super::style::chat_width() > 0. { super::style::chat_width() } else { THREAD_W } * 0.78))
                        .px(px(16.))
                        .py(px(12.))
                        .rounded(px(16.))
                        .bg(accent_soft())
                        .border_1()
                        .border_color(accent_line())
                        .line_height(px(22.))
                        .when_some(quote, |el, block| el.child(block.mb(px(8.))))
                        .when_some(thumbs(images), |el, row| el.child(row.mb(px(8.))))
                        .when(!shown.is_empty(), |el| el.child(gpui_m3::SelectableText::new(SharedString::from(format!("user-{key}-{index}")), shown.clone())))
                        .when_some(attached, |el, row| el.child(row.when(!shown.is_empty(), |row| row.mt(px(8.)))))
                        .when_some(pasted, |el, row| el.child(row.mt(px(if separate { 8. } else { 0. })))),
                )
                .child(div().absolute().right(px(-6.)).bottom_0().flex().gap(px(2.)).child(copy_button).child(actions(div().child(flag))))
                .into_any_element()
            }
            Item::Text(text) if expressive() => {
                let copy = text.clone();
                div()
                    .group(group.clone())
                    .relative()
                    .flex()
                    .flex_col()
                    .child(markdown_faded(&format!("{key}-{index}"), text, streaming, fades.clone(), self.path_lookup(streaming), cx))
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            // Sin marcar, flota al pasar el cursor (abajo a la derecha) y no
                            // reserva una fila vacía bajo cada respuesta; marcada, queda a la vista.
                            .map(|el| {
                                if flagged {
                                    el.ml(px(-6.)).mt(px(2.)).mb(px(-4.))
                                } else {
                                    el.invisible().group_hover(group.clone(), |el| el.visible()).absolute().right(px(0.)).bottom(px(-16.)).p(px(2.)).rounded_full().bg(t().raised).shadow(vec![gpui::BoxShadow { color: t().shadow, offset: gpui::point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false }])
                                }
                            })
                            .child(
                                div().invisible().group_hover(group.clone(), |el| el.visible()).child(
                                    gpui_m3::Button::new(("copy", index), crate::i18n::t("pill.code.view.copy"))
                                        .variant(gpui_m3::ButtonVariant::Ghost)
                                        .size(gpui_m3::ButtonSize::Tiny)
                                        .icon("copy")
                                        .label_on_hover(true)
                                        .confirm(crate::i18n::t("pill.code.view.copied"), std::time::Duration::from_millis(1400))
                                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                                ),
                            )
                            .child(actions(div().child(flag))),
                    )
                    .into_any_element()
            }
            Item::Text(text) => {
                let copy = text.clone();
                div()
                    .group(group.clone())
                    .relative()
                    // Como en el mensaje del usuario: guarda el alto de los botones.
                    .pb(px(ACTIONS_H))
                    .child(markdown_faded(&format!("{key}-{index}"), text, streaming, fades.clone(), self.path_lookup(streaming), cx))
                    .child(
                        div()
                            .absolute()
                            .left(px(-6.))
                            .bottom_0()
                            .flex()
                            .gap(px(2.))
                            .child(self.flat_copy(index, copy.clone(), group.clone(), cx))
                            .child(actions(div().child(flag))),
                    )
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    /// La tarjeta de un fallo del proveedor: qué pasó en lenguaje simple, el
    /// botón que lleva al paso siguiente y el texto técnico plegado. Un solo
    /// botón principal; todos los objetivos miden 48 px.
    fn provider_failure_card(
        &self,
        chat: &super::Chat,
        index: usize,
        card: &super::provider_error::ProviderFailureCard,
        fresh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use super::provider_error::{FailureAction, action_label};
        let key = chat.key.clone();
        let cli = card.agent.unwrap_or("claude");
        let name = card.agent_label();
        // El botón de una acción: el principal va lleno; el secundario, con contorno.
        let action_button = |action: FailureAction, tag: &'static str, primary: bool| {
            let label = action_label(action).to_string();
            let retry_key = key.clone();
            let login_cli = cli;
            let login_name = name;
            let button = gpui_m3::Button::new((tag, index), label).size(gpui_m3::ButtonSize::Large).full_width(true);
            let button = if primary { button.filled() } else { button.outlined() };
            match action {
                FailureAction::Retry => button.icon("refresh").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.retry_provider_failure(&retry_key, cx);
                })),
                FailureAction::Login => button.icon("terminal").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    // El login que ya existe para conectar el proveedor.
                    if let Some((login, _)) = super::agent_details::auth_commands(login_cli) {
                        let line = super::agents_tab::with_resolved_cli(login_cli, login);
                        let title = crate::i18n::tf("pill.code.agentDetails.loginTitle", &[("name", &login_name)]);
                        view.run_agent_command(&line, &title, window, cx);
                    }
                })),
                FailureAction::Install => button.icon("import").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.start_agent_setup(login_cli, None, window, cx);
                })),
                FailureAction::ChooseProvider => {
                    let failover_key = key.clone();
                    button.icon("cpu").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.toggle_failover(&failover_key, index, cx);
                    }))
                }
            }
        };
        let primary = card.primary();
        let mut buttons = div().flex().flex_col().gap(px(8.)).mt(px(4.)).child(action_button(primary, "pf-primary", true));
        for (n, action) in card.secondaries().into_iter().enumerate() {
            let tag: &'static str = if n == 0 { "pf-second" } else { "pf-third" };
            buttons = buttons.child(action_button(action, tag, false));
        }
        // El selector de «Elegir otro proveedor», anclado a la tarjeta.
        if let Some(menu) = self.failover_menu(&key, index, card, cx) {
            buttons = buttons.child(menu);
        }
        // «Ver detalles»: el texto técnico plegado, con su etiqueta.
        let details_id = format!("pf-details-{key}-{index}");
        let open = self.expanded.contains(&details_id);
        let toggle = details_id.clone();
        let details_toggle = div()
            .id(SharedString::from(format!("pf-details-toggle-{key}-{index}")))
            .h(px(44.))
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(accent())
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                if !view.expanded.remove(&toggle) {
                    view.expanded.insert(toggle.clone());
                }
                cx.notify();
            }))
            .child(svg().path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" }).size(px(13.)).text_color(accent()))
            .child(if open { crate::i18n::t("pill.code.providerError.hideDetails") } else { crate::i18n::t("pill.code.providerError.details") });
        let mut details = div().flex().flex_col().gap(px(4.)).child(details_toggle);
        if open {
            details = details
                .child(div().text_size(px(11.5)).text_color(muted()).child(crate::i18n::t("pill.code.providerError.technical")))
                .child(gpui_m3::SelectableText::new(SharedString::from(details_id), card.detail.clone()));
        }
        let body = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(svg().path("icons/circle-x.svg").size(px(15.)).text_color(red()))
                    .child(div().flex_1().min_w(px(0.)).text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(fg()).child(card.title())),
            )
            .child(div().text_size(px(12.5)).text_color(muted()).child(card.body()))
            .children(card.help().map(|help| div().text_size(px(12.5)).text_color(accent()).child(help)))
            .child(buttons)
            .child(details);
        if expressive() {
            // Como los avisos: entra con un retardo de 0,12 s.
            gpui_m3::Bubble::custom(gpui_m3::BubbleKind::Error)
                .child(body)
                .when(fresh, |b| b.entrance(SharedString::from(format!("pf-{key}-{index}")), 0.12))
                .into_any_element()
        } else {
            div().px(px(12.)).py(px(10.)).rounded(px(14.)).border_1().border_color(line()).bg(code_bg()).child(body).into_any_element()
        }
    }

    /// El selector de «Elegir otro proveedor»: los proveedores listos (sin el
    /// que falló), anclado a la tarjeta, y «Añadir otro proveedor…» al final,
    /// que lleva a Ajustes → Agentes. Sin otro listo, solo ese enlace con su
    /// ayuda. Cada fila mide 48 px, como el botón principal.
    fn failover_menu(
        &self,
        key: &str,
        index: usize,
        card: &super::provider_error::ProviderFailureCard,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.failover_open.as_ref().is_some_and(|(open_key, open_index)| open_key == key && *open_index == index) {
            return None;
        }
        let failed = super::config::Provider::from_cli(card.agent);
        let last_used = self.configs.last_agent.as_deref().and_then(super::config::Provider::parse);
        let options = super::provider_error::failover_options(&self.provider_states(cx), failed, last_used);
        let mut list = div().flex().flex_col().gap(px(2.));
        if options.is_empty() {
            list = list.child(
                div().px(px(10.)).pt(px(4.)).text_size(px(12.5)).text_color(muted()).child(crate::i18n::t("pill.code.providerError.failoverEmpty")),
            );
        }
        for (n, provider) in options.iter().enumerate() {
            let dest = *provider;
            let label = super::provider_error::provider_label(dest).to_string();
            let logo = dest
                .cli()
                .and_then(super::delegate::agent_logo)
                .map(|path| svg().path(path).size(px(18.)).flex_none().text_color(fg()).into_any_element());
            let target_key = key.to_string();
            list = list.child(
                div()
                    .id(SharedString::from(format!("pf-failover-{key}-{index}-{n}")))
                    .h(px(48.))
                    .px(px(10.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .hover(|style| style.bg(hover_bg()))
                    .children(logo)
                    .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(fg()).child(label))
                    .child(svg().path("icons/chevron-right.svg").size(px(14.)).text_color(muted()))
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                        view.failover_to(dest, &target_key, window, cx);
                    })),
            );
        }
        let add_id = SharedString::from(format!("pf-failover-add-{key}-{index}"));
        list = list.child(
            div()
                .id(add_id)
                .h(px(48.))
                .px(px(10.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .hover(|style| style.bg(hover_bg()))
                .child(svg().path("icons/plus.svg").size(px(16.)).text_color(accent()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent())
                        .child(crate::i18n::t("pill.code.providerError.failoverAdd")),
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.failover_open = None;
                    view.open_settings_at("agents", None, cx);
                })),
        );
        Some(
            div()
                .mt(px(4.))
                .rounded(px(14.))
                .border_1()
                .border_color(line())
                .p(px(4.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .px(px(10.))
                        .pt(px(6.))
                        .pb(px(2.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted())
                        .child(crate::i18n::t("pill.code.providerError.failoverTitle")),
                )
                .child(list)
                .into_any_element(),
        )
    }

    fn other_item(&self, chat: &super::Chat, index: usize, item: &Item, fresh: bool, cx: &mut Context<Self>) -> AnyElement {
        let key = chat.key.as_str();
        // El aviso de un mensaje que quedó sin respuesta lleva el botón para reenviarlo.
        let resend = (chat.resend_row() == Some(index)).then(|| {
            let target = chat.key.clone();
            gpui_m3::Button::new(("resend", index), crate::i18n::t("pill.code.view.resend"))
                .variant(gpui_m3::ButtonVariant::Ghost)
                .size(gpui_m3::ButtonSize::Tiny)
                .icon("up")
                .tooltip(crate::i18n::t("pill.code.view.resendTip"))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.resend_unanswered(&target, cx)))
        });
        match item {
            Item::ProviderFailure(card) => self.provider_failure_card(chat, index, card, fresh, cx),
            // Los avisos entran después de lo que los causó, con un retardo de 0,12 s (como en la referencia).
            Item::Notice { text, error } if expressive() => {
                let kind = if *error { gpui_m3::BubbleKind::Error } else { gpui_m3::BubbleKind::Notice };
                gpui_m3::Bubble::custom(kind)
                    .child(gpui_m3::SelectableText::new(SharedString::from(format!("notice-text-{key}-{index}")), text.clone()))
                    .when_some(resend, |b, button| b.child(div().mt(px(6.)).child(button)))
                    .when(fresh, |b| b.entrance(SharedString::from(format!("notice-{key}-{index}")), 0.12))
                    .into_any_element()
            }
            Item::Thinking(text) if expressive() => {
                let live = chat.is_streaming(index);
                let id = format!("think-{key}-{index}");
                let open = self.expanded.contains(&id);
                let toggle = id.clone();
                let flip = cx.listener(move |view, _: &bool, _, cx| {
                    if !view.expanded.remove(&toggle) {
                        view.expanded.insert(toggle.clone());
                    }
                    cx.notify();
                });
                let title = if live { crate::i18n::t("pill.code.view.reasoning") } else { crate::i18n::t("pill.code.view.reasoningDone") };
                let fold = open.then(|| super::fold_bar::Fold::new(id.clone(), title));
                // Largo, también se pliega desde el pie.
                let foot = (open && text.lines().count() >= super::tools::LONG_BODY).then(|| {
                    let fold_id = id.clone();
                    super::tools::fold_foot(SharedString::from(format!("{id}-fold")), cx.listener(move |view, _: &ClickEvent, _, cx| view.fold_card(&fold_id, cx)))
                });
                let card = gpui_m3::ExpandableCard::new(SharedString::from(id))
                    .plain(true)
                    .open(open)
                    .header(div().text_size(px(12.5)).text_color(muted()).child(title))
                    // En vivo y cerrado, la última línea de lo que va pensando.
                    .when(live, |card| card.preview(div().text_size(px(12.5)).text_color(muted()).child(last_line(text))))
                    .on_toggle(move |open, window, cx| flip(&open, window, cx))
                    .child(div().opacity(0.75).child(markdown_live(&format!("{key}-{index}-think"), text, live, self.path_lookup(live), cx)))
                    .children(foot)
                    .into_any_element();
                super::fold_bar::track(card, fold, super::fold_bar::HEAD_PLAIN)
            }
            // Delegar en otro agente (`atic_delegate`): la tarjeta del subagente (`subagents.rs`).
            Item::Tool(tool) if super::delegate::DelegateTool::of(&tool.name).is_some() => self.delegate_card(chat, tool, cx),
            // Un mensaje a otra sesión de Claude: como mensaje, no como JSON (`peers.rs`).
            Item::Tool(tool) if tool.name == "SendMessage" => self.send_message_card(chat, tool, cx),
            // Las herramientas: la misma tarjeta en los tres estilos (`tools.rs`).
            // Con su captura debajo si es de `atic_app` (`app_view`).
            Item::Tool(tool) => self.tool_with_capture(tool, cx),
            Item::Thinking(text) => {
                let live = chat.is_streaming(index);
                let id = format!("think-{key}-{index}");
                let open = self.expanded.contains(&id);
                let toggle = id.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .id(SharedString::from(id))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(muted())
                            .hover(|el| el.text_color(fg()))
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                if !view.expanded.remove(&toggle) {
                                    view.expanded.insert(toggle.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                svg()
                                    .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                                    .size(px(13.))
                                    .text_color(muted()),
                            )
                            .child(if live { crate::i18n::t("pill.code.view.reasoning") } else { crate::i18n::t("pill.code.view.reasoningDone") })
                            // En vivo y cerrado, la última línea de lo que va pensando (como en la referencia).
                            .when(live && !open, |el| {
                                el.child(div().flex_1().min_w(px(0.)).truncate().text_size(px(12.5)).text_color(muted()).child(last_line(text)))
                            }),
                    )
                    .when(open, |el| {
                        el.child(
                            div()
                                .ml(px(6.))
                                .pl(px(14.))
                                .border_l_2()
                                .border_color(line())
                                .opacity(0.75)
                                .child(markdown_live(&format!("{key}-{index}-think"), text, live, self.path_lookup(live), cx)),
                        )
                    })
                    .into_any_element()
            }
            Item::Task(note) if note.agent.is_some() => self.subagent_note(chat, index, note, cx),
            Item::Task(note) => self.task_note(key, index, note, cx),
            // Lo que escribió otra sesión (`peers.rs`).
            Item::Peer(note) => self.peer_note(chat, index, note, fresh, cx),
            // Solo cuánto tardó («6 min 55 s»); la velocidad y la primera respuesta, en el globito.
            Item::Turn(summary) => {
                let head = summary.split(" · ").next().unwrap_or(summary);
                let shown = head
                    .strip_suffix(" s")
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(|s| super::usage::duration(Some((s * 1000.) as u64)))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| head.to_string());
                div()
                    .id(SharedString::from(format!("turn-{key}-{index}")))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(muted())
                    .when(shown != *summary, |el| el.tooltip(crate::hover::tip_text(summary.clone().into())))
                    .child(svg().path("icons/check.svg").size(px(12.)).text_color(faint()))
                    .child(shown)
                    .into_any_element()
            }
            Item::Model(name) => model_mark(format!("model-{key}-{index}"), tf("pill.code.view.switchedTo", &[("name", &name)]), false),
            // El separador de un traspaso en el mismo chat (`transfer.rs`).
            Item::Transfer(mark) => self.transfer_mark(chat, index, mark, cx),
            Item::Notice { text, error } => div()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(12.))
                .bg(if *error { removed_bg() } else { code_bg() })
                .text_size(px(13.))
                .text_color(if *error { red() } else { amber() })
                .child(gpui_m3::SelectableText::new(SharedString::from(format!("notice-text-{key}-{index}")), text.clone()))
                .when_some(resend, |el, button| el.child(div().mt(px(6.)).child(button)))
                .into_any_element(),
            Item::User { .. } | Item::Text(_) | Item::Compact => div().into_any_element(),
        }
    }

    /// El separador de un traspaso en el mismo chat (`transfer.rs`): centrado y
    /// discreto, con los logos y los chips de origen y destino y la línea de
    /// qué sigue. Clic o chevron despliega el contexto traspasado (plegado por
    /// defecto). La entrada es un fundido corto desde la hora del traspaso
    /// (regla 3 de transiciones-fluidas) y no se repite al volver a dibujar.
    fn transfer_mark(&self, chat: &super::Chat, index: usize, mark: &TransferMark, cx: &mut Context<Self>) -> AnyElement {
        if mark.handoff {
            return self.relay_mark(chat, index, mark, cx);
        }
        let key = chat.key.clone();
        let id = format!("transfer-{key}-{index}");
        let open = self.expanded.contains(&id);
        let logo = |backend: &str| match super::delegate::agent_logo(backend) {
            Some(path) => svg().path(path).size(px(16.)).flex_none().text_color(muted()).into_any_element(),
            None => gpui_m3::Icon::new("cpu").size(px(16.)).color(muted()).into_any_element(),
        };
        let chip = |n: &str, label: &str| {
            gpui_m3::Chip::new(SharedString::from(format!("transfer-{n}-{key}-{index}")), label.to_string())
                .muted(true)
                .inert(true)
                .max_w(px(220.))
                .into_any_element()
        };
        let ago = {
            let elapsed = super::transfer::now_ms().saturating_sub(mark.at_ms);
            if elapsed < 60_000 { crate::i18n::t("pill.code.transfer.now").to_string() } else { crate::usage::span(elapsed as i64) }
        };
        let continues = format!("{} · {ago}", crate::i18n::tf("pill.code.transfer.continues", &[("dest", &mark.to_label)]));
        let context_label = if mark.turns == 1 {
            crate::i18n::t("pill.code.transfer.contextOne").to_string()
        } else {
            crate::i18n::tf("pill.code.transfer.context", &[("n", &mark.turns)])
        };
        let toggle = {
            let id = id.clone();
            div()
                .id(SharedString::from(format!("{id}-toggle")))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(faint())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    if !view.expanded.remove(&id) {
                        view.expanded.insert(id.clone());
                    }
                    cx.notify();
                }))
                .child(gpui_m3::Icon::new(if open { "chevron-up" } else { "chevron-down" }).size(px(13.)).color(faint()))
                .child(context_label)
        };
        let body: Option<AnyElement> = open.then(|| {
            let mut col = div().flex().flex_col().items_center().gap(px(6.)).w_full();
            if mark.unavailable {
                let prev = mark.prev_account.clone().unwrap_or_else(|| crate::i18n::t("pill.code.transfer.prevFallback").to_string());
                col = col.child(div().text_size(px(12.)).text_color(muted()).child(crate::i18n::tf("pill.code.transfer.prevIn", &[("cuenta", &prev)])));
                let target = key.clone();
                col = col.child(
                    gpui_m3::Button::new(SharedString::from(format!("{id}-open")), crate::i18n::t("pill.code.transfer.open"))
                        .text()
                        .icon("export")
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            view.open_prev_session(&target, index, window, cx);
                        })),
                );
            }
            if !mark.prompt.trim().is_empty() {
                col = col.child(
                    div()
                        .id(SharedString::from(format!("{id}-prompt")))
                        .w_full()
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .p(px(10.))
                        .rounded(px(12.))
                        .bg(code_bg())
                        .text_size(px(12.))
                        .text_color(muted())
                        .child(gpui_m3::SelectableText::new(SharedString::from(format!("{id}-prompt-text")), mark.prompt.clone())),
                );
            }
            col.into_any_element()
        });
        if !expressive() {
            return div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .py(px(6.))
                .text_size(px(12.))
                .text_color(faint())
                .child(div().flex().items_center().gap(px(6.)).child(mark.from_label.clone()).child("→").child(mark.to_label.clone()))
                .child(div().child(continues))
                .child(toggle)
                .children(body)
                .into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .py(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(logo(&mark.from_provider))
                    .child(chip("from", &mark.from_label))
                    .child(svg().path("icons/arrow-left-right.svg").size(px(14.)).flex_none().text_color(faint()))
                    .child(logo(&mark.to_provider))
                    .child(chip("to", &mark.to_label)),
            )
            .child(div().text_size(px(12.)).text_color(muted()).child(continues))
            .child(toggle)
            .children(body)
            .into_any_element()
    }

    /// Terminó un subagente o una tarea: el estado, su nombre y lo que costó en una
    /// línea; lo que respondió, plegado (abre como el razonamiento).
    fn task_note(&self, key: &str, index: usize, note: &super::chat::TaskNote, cx: &mut Context<Self>) -> AnyElement {
        let (icon, color) = match note.status.as_str() {
            "failed" | "error" => ("icons/circle-x.svg", red()),
            "stopped" | "killed" | "cancelled" | "canceled" => ("icons/circle-dot.svg", muted()),
            "event" => ("icons/activity.svg", muted()),
            _ => ("icons/circle-check.svg", green()),
        };
        let meta = note.meta();
        let row = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(gpui_m3::Icon::new(icon).size(px(13.)).color(color))
            .child(div().min_w(px(0.)).truncate().text_size(px(13.)).text_color(fg()).child(note.heading()))
            .when(!meta.is_empty(), |el| el.child(div().flex_none().text_size(px(12.)).text_color(muted()).child(meta)));
        let Some(result) = note.result.as_deref() else {
            return row.into_any_element();
        };
        let id = format!("task-note-{key}-{index}");
        let open = self.expanded.contains(&id);
        let toggle = id.clone();
        let id_fold = id.clone();
        if expressive() {
            let flip = cx.listener(move |view, _: &bool, _, cx| {
                if !view.expanded.remove(&toggle) {
                    view.expanded.insert(toggle.clone());
                }
                cx.notify();
            });
            let fold = open.then(|| super::fold_bar::Fold::new(id.clone(), note.heading()));
            let foot = (open && result.lines().count() >= super::tools::LONG_BODY).then(|| {
                let fold_id = id.clone();
                super::tools::fold_foot(SharedString::from(format!("{id}-fold")), cx.listener(move |view, _: &ClickEvent, _, cx| view.fold_card(&fold_id, cx)))
            });
            let card = gpui_m3::ExpandableCard::new(SharedString::from(id))
                .plain(true)
                .open(open)
                .header(row)
                .on_toggle(move |open, window, cx| flip(&open, window, cx))
                .child(markdown(&format!("{key}-{index}-task"), result, self.path_lookup(false), cx))
                .children(foot)
                .into_any_element();
            return super::fold_bar::track(card, fold, super::fold_bar::HEAD_PLAIN);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .id(SharedString::from(id))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if !view.expanded.remove(&toggle) {
                            view.expanded.insert(toggle.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        svg()
                            .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                            .size(px(13.))
                            .text_color(muted()),
                    )
                    .child(row),
            )
            .when(open, |el| {
                // La línea de la izquierda pliega la tarjeta: se alcanza a cualquier altura del
                // resultado, sin volver a subir hasta el encabezado.
                let fold = id_fold.clone();
                el.child(
                    div()
                        .flex()
                        .child(
                            div()
                                .id(SharedString::from(format!("{id_fold}-rail")))
                                .group("task-rail")
                                .flex_none()
                                .w(px(14.))
                                .ml(px(-1.))
                                .mr(px(7.))
                                .flex()
                                .justify_center()
                                .cursor_pointer()
                                .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.collapse")))
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    view.expanded.remove(&fold);
                                    cx.notify();
                                }))
                                .child(div().w(px(2.)).h_full().rounded_full().bg(line()).group_hover("task-rail", |el| el.w(px(3.)).bg(accent()))),
                        )
                        .child(div().flex_1().min_w(px(0.)).child(markdown(&format!("{key}-{index}-task"), result, self.path_lookup(false), cx))),
                )
            })
            .into_any_element()
    }

    fn composer_box(&self, busy: bool, hero: bool, fit: Fit, pane: usize, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let side = match fit {
            Fit::Wide => 32.,
            Fit::Narrow => 20.,
            Fit::Tight => 14.,
        };
        let t = t();
        let starting = self.active_chat().is_some_and(|c| c.starting);
        let config = self.config();
        // El modelo y el esfuerzo de la conversación visible (cada una tiene los suyos).
        let chat_model = self.chat_model();
        let model = if chat_model.is_empty() {
            self.active_chat().and_then(|c| c.model.clone()).map(|m| self.model_label(&m)).unwrap_or_else(|| crate::i18n::t("pill.code.view.default").into())
        } else {
            self.model_label(&chat_model)
        };
        // El esfuerzo (de Claude o del agente ACP); sin elegir, nada.
        let effort = (!self.effort_now().is_empty()).then(|| self.effort_text());
        // Con un agente ACP, el chip dice cuál es y su modelo, con nombre legible.
        let acp = self.current_agent().and_then(super::acp::agent);
        let acp_model = self
            .acp_cfg()
            .and_then(|cfg| cfg.options.iter().find(|o| o.category == "model"))
            .and_then(|option| option.choices.iter().find(|c| c.value == option.current))
            .map(|choice| super::acp::model_entry(&choice.value, &choice.name).0);
        let model = match (acp, acp_model) {
            (Some(agent), Some(model)) => format!("{} · {model}", agent.name),
            (Some(agent), None) => agent.name.to_string(),
            (None, _) => model,
        };
        // La cuenta que rige, si no es la de siempre (fase B2).
        let model = match self.current_account_name() {
            Some(account) => format!("{model} · {account}"),
            None => model,
        };
        let mode_color = match self.mode_id().as_str() {
            "acceptEdits" | "build" | "agent" => accent(),
            "plan" => green(),
            "bypassPermissions" => red(),
            _ => faint(),
        };
        // Un chat sin proyecto no tiene rama: los repos son los del proyecto activo de la barra.
        let branch = if self.in_loose_chat() { None } else { self.repos.iter().find_map(|r| r.branch.clone()) };
        let last_turn = self.active_chat().and_then(|c| {
            c.items.iter().rev().find_map(|i| match i {
                Item::Turn(summary) => Some(summary.clone()),
                _ => None,
            })
        });
        let menu_open = |menu: Menu| self.menu.is_some_and(|(open, _)| open == menu);
        let tool_button = |id: &'static str, icon: &'static str, tip: &'static str, on: bool| {
            div()
                .id(id)
                .size(px(32.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(t.r_btn.min(16.)))
                .cursor_pointer()
                .when(on, |el| el.bg(t.sel))
                .when(!on, |el| el.hover(|el| el.bg(hover_bg())))
                .tooltip(crate::hover::tip(tip))
                .child(svg().path(icon).size(px(16.)).text_color(muted()))
        };
        let mut attachments = div().flex().flex_wrap().items_center().gap(px(6.));
        for (index, attachment) in self.attachments.iter().enumerate() {
            let remove = cx.listener(move |view, _: &ClickEvent, _, cx| view.remove_attachment(index, cx));
            // Las imágenes, con su miniatura y la «×» al pasar el cursor (como en la referencia).
            let name = match attachment {
                Attachment::Image { name, image, size, .. } => {
                    attachments = attachments.child(
                        gpui_m3::ImageThumb::new(("attachment-thumb", index), image.clone())
                            .aspect(size.0, size.1)
                            .remove_label(tf("pill.code.view.removeName", &[("name", &name)]))
                            .on_remove(remove),
                    );
                    continue;
                }
                Attachment::File(path) => file_name(path),
                Attachment::Pasted { lines, .. } => tf("pill.code.view.pastedChip", &[("lines", lines)]),
                Attachment::Quote(text) => quote_chip_label(text),
            };
            let chip = file_chip(("attachment", index), name.clone(), remove);
            // Sin el índice: al quitar uno, los que siguen no vuelven a entrar.
            attachments = attachments.child(chip_in(format!("chip-in-{name}"), chip, window, cx));
        }
        // El archivo del editor a la vista y sus líneas: irán con el mensaje; la «×» lo quita.
        if let Some(ctx) = self.editor_context(cx) {
            let label = super::editor::chip_label(&file_name(&ctx.path), ctx.lines);
            let remove = cx.listener(|view, _: &ClickEvent, _, cx| view.skip_editor_context(cx));
            let chip = file_chip(("editor-context", 0), label.clone(), remove);
            // Por archivo, no por etiqueta: mover la selección cambia las líneas, no el chip.
            attachments = attachments.child(chip_in(format!("chip-in-context-{}", ctx.path.display()), chip, window, cx));
        }
        // Sin proveedor listo la caja sigue visible pero no manda: el envío avisa y la
        // tarjeta de proveedores de arriba es la acción principal.
        let blocked = self.no_provider_ready(cx);
        let ready = (!self.attachments.is_empty() || !self.composer.read(cx).text().trim().is_empty()) && !blocked;
        // La caja crece con el texto hasta 240 px, como la de Expressive.
        let input_h = self.composer.read(cx).content_height(3).min(px(240.));
        let has_chips = !self.attachments.is_empty() || self.editor_context(cx).is_some();
        // Los mensajes escritos mientras el turno corre: salen solos al terminar (los
        // manda `flush_queue`); cada chip deja enviarlo ya (interrumpiendo) o quitarlo.
        // Con varios en cola el pie crecía sin tope y tapaba el compositor: se ven los
        // primeros tras el «N en cola», y abierta rueda con su propio scroll acotado a
        // unos tres chips, así el compositor y su barra de opciones siguen a la vista.
        let queued_row: Option<AnyElement> = if let Some(chat) = self.active_chat() {
            let key = chat.key.clone();
            let chat_busy = chat.busy;
            let can_steer = chat.can_steer(self.acp.codex_turn(&chat.key).is_some());
            let list: Vec<(u64, String)> = chat.queued.iter().map(|m| (m.id, super::chat::queued_label(&m.text))).collect();
            if list.is_empty() {
                None
            } else {
                let open = self.queue_open.contains(&key);
                let long = list.len() > super::chat::QUEUED_INLINE_MAX + 1;
                let (visible, hidden) = super::chat::queued_display(list.len(), open);
                let shown = if hidden > 0 { &list[..visible] } else { &list[..] };
                let mut chips = Vec::with_capacity(shown.len());
                for (id, text) in shown {
                    let (id, text) = (*id, text);
                    let short: String = text.chars().take(42).collect();
                    let short = if text.chars().count() > 42 { format!("{short}…") } else { short };
                    let tip: SharedString = text.clone().into();
                    let send = cx.listener(move |view, _: &ClickEvent, _, cx| view.send_queued_now(id, cx));
                    let remove = cx.listener(move |view, _: &ClickEvent, _, cx| view.dequeue(id, cx));
                    let label = if chat_busy { tf("pill.code.view.queued", &[("short", &short)]) } else { tf("pill.code.view.pending", &[("short", &short)]) };
                    let steer: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut gpui::App)>> =
                        (chat_busy && can_steer).then(|| Box::new(cx.listener(move |view, _: &ClickEvent, _, cx| view.steer_queued(id, cx))) as _);
                    let chip = queued_chip(id, label, tip, chat_busy, steer, send, remove);
                    chips.push(chip_in(format!("queued-in-{id}"), chip, window, cx));
                }
                let toggle = long.then(|| {
                    let label = if open {
                        crate::i18n::t("pill.code.view.queuedHide").to_string()
                    } else {
                        tf("pill.code.view.queuedMore", &[("n", &hidden)])
                    };
                    let toggle_key = key.clone();
                    let on_toggle = cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_queue(toggle_key.clone(), cx));
                    if expressive() {
                        gpui_m3::Button::new(SharedString::from(format!("queued-toggle-{key}")), label)
                            .text()
                            .size(gpui_m3::ButtonSize::Small)
                            .on_click(on_toggle)
                            .into_any_element()
                    } else {
                        div()
                            .id(SharedString::from(format!("queued-toggle-{key}")))
                            .h(px(22.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .rounded_full()
                            .cursor_pointer()
                            .text_color(accent())
                            .hover(|el| el.bg(hover_bg()))
                            .tooltip(crate::hover::tip_text(SharedString::from(label.clone())))
                            .on_click(on_toggle)
                            .child(svg().path(if open { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" }).size(px(11.)).text_color(accent()))
                            .child(label)
                            .into_any_element()
                    }
                });
                // Abierta y larga: la lista rueda con su propio scroll; si no, la columna
                // mide lo que miden sus chips (a lo más tres filas con el resumen).
                let body: AnyElement = if open && long {
                    let mut scrolled = div()
                        .id(SharedString::from(format!("queued-list-{key}")))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.))
                        .max_h(px(super::chat::QUEUED_OPEN_MAX_H))
                        .overflow_y_scroll();
                    for chip in chips {
                        scrolled = scrolled.child(chip);
                    }
                    scrolled.into_any_element()
                } else {
                    let mut column = div().flex().flex_col().items_start().gap(px(6.));
                    for chip in chips {
                        column = column.child(chip);
                    }
                    column.into_any_element()
                };
                Some(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.))
                        .pb(px(8.))
                        .child(body)
                        .children(toggle)
                        .into_any_element(),
                )
            }
        } else {
            None
        };
        if t.style == Style::Expressive {
            let composer = self.composer_m3(busy, ready, attachments, model, effort, branch, fit, pane, window, cx);
            return if hero {
                composer
            } else {
                div()
                    .w_full()
                    .flex_none()
                    .when(super::style::chat_width() > 0., |el| el.max_w(px(super::style::chat_width())).mx_auto())
                    .px(px(side))
                    .pb(px(16.))
                    .when_some(queued_row, |el, row| el.child(row))
                    .child(composer)
            };
        }
        // La caja: en Formal, con borde sobre el chat; en Expressive, tonal sin
        // borde; en vidrio, flotando con su sombra y el borde de luz.
        let bounds = self.composer_bounds.clone();
        // El botón de enviar va en la esquina de abajo: en vidrio es redondo, y la caja
        // es concéntrica con él (su radio más el margen de abajo).
        const COMPOSER_PAD_B: f32 = 10.;
        let send_radius = t.r_btn.min(19.);
        let card = div()
            .relative()
            .child(canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .p(px(14.))
            .pb(px(COMPOSER_PAD_B))
            .flex()
            .flex_col()
            .gap(px(10.))
            .map(|el| match t.style {
                Style::Formal | Style::Expressive => el.rounded(px(r_card())).border_1().border_color(line()).bg(t.editor),
                // Por piezas, el vidrio del sistema es el fondo, el borde y la sombra.
                Style::Glass if backdrop::pieces() => {
                    let radius = send_radius + COMPOSER_PAD_B;
                    el.rounded(px(radius)).child(backdrop::slot(backdrop::Piece::Glass { radius }))
                }
                Style::Glass => el.rounded(px(send_radius + COMPOSER_PAD_B)).border_1().border_color(t.highlight.opacity(0.5)).bg(t.raised).shadow(float_shadow()),
            })
            .when(has_chips, |el| el.child(attachments))
            .when_some(queued_row, |el, row| el.child(row))
            .child(super::mention::with_keys(div().key_context(COMPOSER).on_action(cx.listener(Self::send)).on_action(cx.listener(Self::send_alt)).on_action(cx.listener(Self::accept_suggestion)).h(input_h), cx).child(self.composer.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        tool_button("composer-attach", "icons/plus.svg", crate::keymap::hint(crate::i18n::t("pill.code.view.attachTip")), false)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.pick_attachments(cx))),
                    )
                    .child(
                        tool_button("composer-actions", "icons/square-terminal.svg", crate::i18n::t("pill.code.view.commandsActionsTip"), menu_open(Menu::Actions))
                            .on_click(cx.listener(|view, event: &ClickEvent, _, cx| view.toggle_menu(Menu::Actions, event.position(), cx))),
                    )
                    .child(
                        div()
                            .id("composer-model")
                            .h(px(32.))
                            .px(px(10.))
                            .min_w(px(0.))
                            .flex_shrink(1.)
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(t.r_btn.min(16.)))
                            .cursor_pointer()
                            .when(menu_open(Menu::Model), |el| el.bg(t.sel))
                            .when(!menu_open(Menu::Model), |el| el.hover(|el| el.bg(hover_bg())))
                            .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.modelEffort")))
                            .on_click(cx.listener(|view, event: &ClickEvent, _, cx| view.toggle_menu(Menu::Model, event.position(), cx)))
                            .child(div().min_w(px(0.)).truncate().font_weight(FontWeight::SEMIBOLD).child(model))
                            .when_some(effort, |el, effort| el.child(div().flex_none().text_color(muted()).child(effort)))
                            .child(svg().path("icons/chevron-down.svg").size(px(12.)).text_color(faint())),
                    )
                    .child(div().flex_1())
                    .when(starting && fit != Fit::Tight, |el| el.child(div().mr(px(8.)).text_size(px(12.)).text_color(muted()).child(crate::i18n::t("pill.code.view.connecting"))))
                    // El contexto usado: abre «Cuenta y uso», como en Expressive.
                    .when(self.shows_context_ring(), |el| el.child(div().mr(px(6.)).child(self.context_ring(cx))))
                    .child(if busy && !ready {
                        div()
                            .id("composer-stop")
                            .size(px(38.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(send_radius))
                            .bg(accent())
                            .cursor_pointer()
                            .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.stop")))
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.interrupt(cx)))
                            .child(div().size(px(12.)).rounded(px(3.)).bg(on_accent()))
                    } else {
                        div()
                            .id("composer-send")
                            .size(px(38.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(send_radius))
                            .when(ready, |el| el.bg(accent()))
                            .when(!ready, |el| el.bg(t.control2))
                            .cursor_pointer()
                            .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.sendEnter")))
                            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.send(&super::Send, window, cx)))
                            .child(svg().path("icons/arrow-up.svg").size(px(18.)).text_color(if ready { on_accent() } else { faint() }))
                    })
            );
        div()
            .w_full()
            .flex_none()
            // En el inicio la columna ya la pone `hero` (`HERO_W`).
            .when(!hero, |el| el.when(super::style::chat_width() > 0., |el| el.max_w(px(super::style::chat_width())).mx_auto()).px(px(side)).pb(px(12.)))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(self.banners(cx))
            .child(self.drop_zone("composer-drop", px(if t.style == Style::Glass { 24. } else { r_card() }), card, cx))
            .child(
                // Una sola línea: si no cabe, se recorta el resumen del turno en vez de
                // mandar «agentes» y Remote Control a una fila que queda fuera de la ventana.
                div()
                    .flex()
                    .items_center()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .gap(px(6.))
                    .px(px(4.))
                    .map(|el| self.status_pills(el, branch, mode_color, &config, last_turn, fit, cx)),
            )
    }

    /// La caja de texto de Expressive, como el compositor de la referencia: tonal, crece
    /// con el texto hasta 240 px y debajo lleva la rama, el modo y la duración.
    #[allow(clippy::too_many_arguments)]
    fn composer_m3(
        &self,
        busy: bool,
        ready: bool,
        attachments: Div,
        model: String,
        effort: Option<String>,
        branch: Option<String>,
        fit: Fit,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::dictation_link::MicPhase;
        use gpui_m3::{Chip, IconButton, IconButtonVariant};
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let starting = self.active_chat().is_some_and(|c| c.starting);
        let config = self.config();
        let menu_open = |menu: Menu| self.menu.is_some_and(|(open, _)| open == menu);
        // La caja crece y se encoge con el resorte espacial al pasar de una línea a otra (y al
        // vaciarse cuando se envía): solo se mueve cuando cambia el número de líneas. El
        // id lleva el panel: el inicio y el chat (o dos paneles divididos) no se
        // pelean el mismo resorte con objetivos distintos.
        // Dictando, lo que se va diciendo ocupa el lugar donde quedará escrito: en vez del
        // texto de ayuda si la caja está vacía, o debajo de lo ya escrito. El alto lo lleva
        // el mismo resorte, así que al pegarse el texto la caja no salta. Solo con la caja
        // en uso: si no, lo dictado va a otra parte.
        let dictating = (self.composer_focused && window.is_window_active()) || super::mic::demo();
        let speech = dictating && self.mic.shows_text();
        let empty = self.composer.read(cx).text().is_empty();
        let max_h = super::mic::MAX_H;
        let speech_h = if speech { self.mic.height().min(max_h) } else { 0. };
        let typed_h = self.composer.read(cx).content_height(if speech && !empty { 1 } else { 2 });
        let typed_h = if speech && !empty { typed_h.min(px((max_h - speech_h).max(40.))) } else { typed_h.min(px(max_h)) };
        let input_h = if speech && empty { px(speech_h.max(40.)) } else { (typed_h + px(speech_h)).min(px(max_h)) };
        let input_h = gpui_m3::motion::animate_px(("composer-input-h", pane), gpui_m3::Spring::SPATIAL, input_h, window, cx);
        let model_open = menu_open(Menu::Model);
        // Sin `truncate`: GPUI 0.2 mide en cero un texto que se puede cortar y el botón
        // quedaba en «Medio». En un panel angosto se saca el esfuerzo en vez de cortar.
        let mut model_button = gpui_m3::Button::new("composer-model", model)
            .size(gpui_m3::ButtonSize::Compact)
            .open(model_open)
            .on_click(cx.listener(|view, event: &ClickEvent, _, cx| view.toggle_menu(Menu::Model, event.position(), cx)));
        // La cuenta vigente, si no es la de siempre: con el logo del proveedor.
        if self.current_account().is_some() {
            let cli = self.current_agent().unwrap_or("claude");
            match super::delegate::agent_logo(cli) {
                Some(path) => model_button = model_button.icon(path),
                None => model_button = model_button.icon("cpu"),
            }
        }
        if let Some(effort) = effort.filter(|_| fit == Fit::Wide) {
            model_button = model_button.sublabel(effort);
        }
        // Enviar y detener son un solo botón (un id): al pasar de uno a otro, el círculo se
        // vuelve cuadrado con el resorte y el ícono cambia girando, una vez por cambio.
        let stop = busy && !ready;
        let action = IconButton::new("composer-action", if stop { "stop" } else { "up" })
            .filled()
            .size(px(36.))
            .square(stop)
            .icon_swap(true)
            .hover_morph(!stop)
            .disabled(!stop && !ready)
            .launch(self.sends)
            .tooltip(if stop { crate::i18n::t("pill.code.view.stopEsc") } else { crate::i18n::t("pill.code.view.send") })
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                if stop {
                    view.interrupt(cx);
                } else {
                    view.send(&super::Send, window, cx);
                }
            }));
        let mic_phase = self.mic.phase;
        let mic = IconButton::new("composer-mic", "icons/mic.svg")
            .size(px(32.))
            .selected(mic_phase == MicPhase::Listening)
            .disabled(mic_phase == MicPhase::Transcribing)
            // Con contenedor mientras escucha: el micrófono abierto tiene que notarse.
            .variant(if mic_phase == MicPhase::Listening { IconButtonVariant::Tonal } else { IconButtonVariant::Standard })
            .tooltip(crate::i18n::t(match mic_phase {
                MicPhase::Idle => "pill.code.view.dictate",
                MicPhase::Listening => "pill.code.view.dictateStop",
                MicPhase::Transcribing => "pill.dictation.phaseTranscribing",
            }))
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.toggle_dictation(window, cx)));
        // La línea de estado va en la caja, en el espacio entre el modelo y el anillo: abajo,
        // junto a los chips, no cabía y se cortaba.
        // Dictando, ese espacio es de la onda.
        let wave = dictating && self.mic.active();
        let status = self.status_text().filter(|_| self.configs.status_line);
        let bar = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .pl(px(10.))
            .pr(px(8.))
            .pt(px(4.))
            .pb(px(8.))
            .child(
                IconButton::new("composer-attach", "plus")
                    .size(px(32.))
                    .tooltip(crate::keymap::hint(crate::i18n::t("pill.code.view.attachShort")))
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.pick_attachments(cx))),
            )
            .child(
                IconButton::new("composer-actions", "slash")
                    .size(px(32.))
                    .selected(menu_open(Menu::Actions))
                    .tooltip(crate::i18n::t("pill.code.view.actionsTip"))
                    .on_click(cx.listener(|view, event: &ClickEvent, _, cx| view.toggle_menu(Menu::Actions, event.position(), cx))),
            )
            .child(crate::coach::anchor("code.agent", model_button))
            .when(wave, |el| {
                el.child(div().flex_1().min_w(px(0.)).flex().px(px(12.)).child(super::spinners::wave_slot(scheme.primary))).child(
                    div()
                        .flex_none()
                        .mr(px(4.))
                        .font_family(gpui_m3::theme::MONO_FONT_FAMILY)
                        .text_size(px(11.))
                        .text_color(t.muted)
                        .child(self.mic.clock()),
                )
            })
            .when(!wave, |el| el.child(
                div().flex_1().min_w(px(0.)).flex().justify_end().px(px(8.)).when_some(status.filter(|_| fit != Fit::Tight), |el, line| {
                    el.child(
                        div()
                            .id("status-line")
                            .min_w(px(0.))
                            .truncate()
                            .font_family(gpui_m3::theme::MONO_FONT_FAMILY)
                            .text_size(px(11.))
                            .text_color(t.muted)
                            .tooltip(crate::hover::tip_text(line.clone().into()))
                            .child(line),
                    )
                }),
            ))
            .when(starting && !wave && fit != Fit::Tight, |el| el.child(div().flex_none().mr(px(6.)).text_size(px(12.)).text_color(t.muted).child(crate::i18n::t("pill.code.view.connecting"))))
            // Vacío parecía un indicador de carga más: aparece cuando el contexto ya pesa.
            .when(self.shows_context_ring() && self.active_chat().and_then(|c| c.context).is_some_and(|(used, max)| max > 0 && used as f32 / max as f32 >= 0.5), |el| el.child(self.context_ring(cx)))
            .child(mic)
            .child(div().ml(px(2.)).child(action));
        let bounds = self.composer_bounds.clone();
        let card = div()
            .relative()
            .flex()
            .flex_col()
            .rounded(px(28.))
            .bg(if self.composer_focused { t.control2 } else { t.control })
            .child(canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .when(!self.attachments.is_empty() || self.editor_context(cx).is_some(), |el| el.child(attachments.px(px(12.)).pt(px(10.))))
            .child(
                super::mention::with_keys(div().key_context(COMPOSER).on_action(cx.listener(Self::send)).on_action(cx.listener(Self::send_alt)).on_action(cx.listener(Self::accept_suggestion)), cx)
                    .px(px(20.))
                    .pt(px(15.))
                    .pb(px(2.))
                    .text_size(px(13.5))
                    .line_height(px(20.))
                    .child(if speech {
                        div()
                            .relative()
                            .h(input_h)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            // Si no cabe, se ve lo último.
                            .when(self.mic.height() > max_h, |el| el.justify_end())
                            .child(
                                div()
                                    .w_full()
                                    .h(typed_h)
                                    .flex_none()
                                    // Sigue en su lugar, sin verse: conserva el foco para recibir lo dictado.
                                    .when(empty, |el| el.absolute().top_0().left_0().opacity(0.))
                                    .child(self.composer.clone()),
                            )
                            .child(self.mic.text(t.text, t.muted))
                    } else {
                        div().h(input_h).child(self.composer.clone())
                    }),
            )
            .child(bar);

        // El modo: cicla al clic y su punto cambia de forma y color.
        let mode_id = self.mode_id();
        let plan = mode_id == "plan";
        let (shape, color) = match mode_id.as_str() {
            "acceptEdits" | "build" | "agent" => (gpui_m3::DotShape::Circle, scheme.primary),
            "plan" => (gpui_m3::DotShape::Diamond, scheme.tertiary),
            "bypassPermissions" => (gpui_m3::DotShape::Square, scheme.error),
            _ => (gpui_m3::DotShape::Square, scheme.outline),
        };
        let mode_tip = if self.current_agent().is_some() { crate::i18n::t("pill.code.view.agentModeClick") } else { crate::i18n::t("pill.code.view.permModeClick") };
        let mode = div().id("status-mode-wrap").tooltip(crate::hover::tip(mode_tip)).child(
            gpui_m3::Chip::new("status-mode", self.mode_label_now(&config))
                // «Omitir permisos» no pinta el chip de rojo: el aviso queda en el punto (cuadrado
                // rojo), para que no compita con lo que sí necesita atención.
                .tone(if plan { gpui_m3::Tone::Tertiary } else { gpui_m3::Tone::Secondary })
                .leading(gpui_m3::MorphDot::new("mode-dot", shape).size(px(7.)).color(color))
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.cycle_mode(cx))),
        );
        // Desde el primer minuto: «0m» se leía como un error.
        let duration = self.active_chat().filter(|chat| !chat.items.is_empty() && chat.seen_at.elapsed().as_secs() >= 60).map(|chat| {
            let minutes = chat.seen_at.elapsed().as_secs() / 60;
            if minutes >= 60 { format!("{}h {}m", minutes / 60, minutes % 60) } else { format!("{minutes}m") }
        });
        // A la izquierda lo que se toca (modo, agentes, Remote Control), junto a la caja; a la
        // derecha lo que solo informa (rama y duración), apagado. Así la fila
        // no son cinco chips del mismo peso.
        // Una sola fila: partida en dos, la segunda quedaba bajo el borde de la ventana.
        let info = div()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .justify_end()
            .items_center()
            .gap(px(4.))
            // Lo primero que cede con poco ancho: sin la duración, la fila no se parte en dos.
            .when_some(duration.filter(|_| fit == Fit::Wide && self.configs.status_shown("duration")), |el, duration| {
                el.child(
                    div()
                        .id("status-duration-wrap")
                        .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.sessionLength")))
                        .child(Chip::new("status-duration", duration).icon("history").muted(true).inert(true)),
                )
            })
            // La rama se recorta por su nombre, no por el borde de la fila (antes asomaba «ꞁ DEV»).
            .when_some(branch.filter(|_| self.configs.status_shown("branch")), |el, branch| {
                el.child(
                    div()
                        .id("status-branch-wrap")
                        // No se encoge: más angosto que el chip le cortaba el borde derecho; el
                        // chip ya tiene su ancho máximo.
                        .flex_none()
                        .tooltip(crate::hover::tip_text(branch.clone().into()))
                        .child(Chip::new("status-branch", branch).icon("branch").muted(true).inert(true).max_w(px(160.))),
                )
            });
        let under = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(4.))
            .pt(px(6.))
            .child(mode)
            .children(self.agent_chips(fit != Fit::Wide, cx))
            .child(info);
        div().flex().flex_col().child(self.banners(cx)).child(self.drop_zone("composer-drop", px(26.), card, cx)).child(under)
    }

    /// Los avisos sobre la caja (Expressive): el Artifact recién publicado y la
    /// conversación larga (`ArtifactOffer` y `LongChatNotice` de la referencia). Cada uno
    /// se queda en pantalla mientras sale.
    fn banners(&self, cx: &mut Context<Self>) -> Div {
        use gpui_m3::{Banner, Button, Exit, Icon, Presence};
        let Some(chat) = self.active_chat() else {
            return div();
        };
        let key = chat.key.clone();
        let mut column = div().flex().flex_col().gap(px(8.)).pb(px(8.));
        // Los comandos de `.atic/app.json` que esperan aprobación (`app_view`).
        column = column.children(self.app_view_banners(&key, cx));
        // Y los de `.atic/checks.json`, para comprobar lo que hizo un subagente (`gate_card`).
        column = column.children(self.checks_banners(&key, cx));
        if let Some((offer, shown)) = chat.artifact.clone() {
            let close = |key: String| {
                cx.listener(move |view, _: &ClickEvent, _, cx| {
                    if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                        if let Some((_, shown)) = chat.artifact.as_mut() {
                            *shown = false;
                        }
                    }
                    cx.notify();
                })
            };
            let url = offer.url.clone();
            let open = cx.listener({
                let key = key.clone();
                move |view, _: &ClickEvent, _, cx| {
                    cx.open_url(&url);
                    if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                        if let Some((_, shown)) = chat.artifact.as_mut() {
                            *shown = false;
                        }
                    }
                    cx.notify();
                }
            });
            let url = offer.url.clone();
            let copy = cx.listener(move |view, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                view.show_toast(crate::i18n::t("pill.code.view.linkCopied"), cx);
            });
            column = column.child(
                Presence::new(SharedString::from(format!("offer-{key}")), shown).exit(Exit::Sink).child(
                    Banner::new(SharedString::from(format!("offer-{key}-{}", offer.serial)))
                        .icon("spark")
                        .title(offer.title.clone())
                        .text(crate::i18n::t("pill.code.view.artifactPublished"))
                        .action(Button::new("offer-open", crate::i18n::t("pill.code.view.open")).filled().trailing(Icon::new("export").size(px(13.))).on_click(open))
                        .action(Button::new("offer-copy", crate::i18n::t("pill.code.view.copyLink")).text().on_click(copy))
                        .dismiss_label(crate::i18n::t("pill.code.view.close"))
                        .on_dismiss(close(key.clone())),
                ),
            );
        }
        // Trabajando en otro Atic (`elsewhere.rs`).
        let elsewhere = self.elsewhere.get(&key).filter(|_| chat.acp.is_none()).and_then(|state| {
            let shown = state.notice?;
            let act = |act: fn(&mut Self, &str, &mut Context<Self>)| {
                let key = key.clone();
                cx.listener(move |view, _: &ClickEvent, _, cx| act(view, &key, cx))
            };
            let banner = Banner::new(SharedString::from(format!("elsewhere-banner-{key}"))).icon("monitor");
            let banner = if state.confirming {
                banner
                    .text(crate::i18n::t("pill.code.elsewhere.confirm"))
                    .action(Button::new("elsewhere-confirm", crate::i18n::t("pill.code.elsewhere.bring")).filled().on_click(act(|view, key, cx| view.retry_elsewhere(key, true, cx))))
                    .action(Button::new("elsewhere-cancel", crate::i18n::t("pill.code.elsewhere.cancel")).text().on_click(act(|view, key, cx| {
                        if let Some(state) = view.elsewhere.get_mut(key) {
                            state.confirming = false;
                        }
                        cx.notify();
                    })))
            } else {
                banner
                    .text(crate::i18n::t(if state.holding() { "pill.code.elsewhere.held" } else { "pill.code.elsewhere.text" }))
                    .action(Button::new("elsewhere-retry", crate::i18n::t("pill.code.providerError.actionRetry")).tonal().on_click(act(|view, key, cx| view.retry_elsewhere(key, false, cx))))
                    .action(Button::new("elsewhere-bring", crate::i18n::t("pill.code.elsewhere.bring")).text().on_click(act(|view, key, cx| {
                        if let Some(state) = view.elsewhere.get_mut(key) {
                            state.confirming = true;
                        }
                        cx.notify();
                    })))
            };
            Some(Presence::new(SharedString::from(format!("elsewhere-{}", chat.key)), shown).exit(Exit::Sink).child(banner))
        });
        // Con un resumen pedido o a la vista, el aviso ya se atendió.
        let level = chat.long_level().filter(|_| chat.handoff.is_none());
        let key_ahead = key.clone();
        let new_chat = Button::new("long-new", crate::i18n::t("pill.code.view.newChat")).on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.new_conversation(window, cx)));
        let compact = Button::new("long-compact", crate::i18n::t("pill.code.view.compact")).text().on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
            view.composer.update(cx, |area, cx| area.set_text("/compact", cx));
            view.send(&super::Send, window, cx);
        }));
        let banner = Banner::new(SharedString::from(format!("long-{key}-{level:?}")))
            .icon("gauge")
            .text(level.map(|l| l.text()).unwrap_or_default());
        // Seguir en una nueva es la principal; con algo en curso, el chat en blanco.
        let banner = if level.is_some() && self.can_handoff(&chat.key) {
            let target = chat.key.clone();
            let relay = cx.listener(move |view, _: &ClickEvent, _, cx| view.start_handoff(&target, cx));
            banner.action(Button::new("long-relay", crate::i18n::t("pill.code.handoff.action")).tonal().on_click(relay)).action(compact).action(new_chat.text())
        } else {
            banner.action(new_chat.tonal()).action(compact)
        };
        let mut notice = banner
            .dismiss_label(crate::i18n::t("pill.code.view.hideNotice"))
            .on_dismiss(cx.listener(move |view, _: &ClickEvent, _, cx| {
                if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                    if let Some(level) = chat.long_level() {
                        chat.long_dismissed.push(level);
                    }
                }
                cx.notify();
            }));
        notice = if matches!(level, Some(super::chat::LongLevel::Soft)) { notice.subtle() } else { notice.warning() };
        let threshold = self.configs.get(chat.workspace).auto_compact_tokens;
        let ahead = super::compact_ahead(threshold, chat.context.map(|(used, _)| used), chat.acp.is_none(), super::ends_compacted(&chat.items));
        let ahead_text = match ahead {
            Some(super::CompactAhead::AfterTurn) => tf("pill.code.view.compactAfterTurn", &[("tokens", &format!("{}k", threshold / 1000))]),
            Some(super::CompactAhead::Soon { left }) => tf("pill.code.view.compactSoon", &[("left", &format!("{}k", left.div_ceil(1000))), ("tokens", &format!("{}k", threshold / 1000))]),
            None => String::new(),
        };
        let ahead_banner = Banner::new(SharedString::from(format!("compact-ahead-{key_ahead}-{ahead:?}"))).icon("gauge").text(ahead_text).subtle();
        column
            .child(Presence::new(SharedString::from(format!("compact-ahead-{}", chat.key)), ahead.is_some()).exit(Exit::Sink).child(ahead_banner))
            .child(Presence::new(SharedString::from(format!("long-{}", chat.key)), level.is_some()).exit(Exit::Sink).child(notice))
            .children(self.migrate_banner(cx))
            .children(self.handoff_card(chat, cx))
            .children(elsewhere)
    }

    /// La caja de texto acepta archivos arrastrados desde el Explorador, con
    /// «Suelta para adjuntar» encima mientras pasan (como en la referencia). Con texto lleva
    /// solo un anillo: se inserta en el cursor y hay que ver el borrador.
    fn drop_zone(&self, id: &'static str, radius: gpui::Pixels, card: Div, cx: &mut Context<Self>) -> AnyElement {
        let zone = gpui_m3::DropZone::new(id)
            .label(crate::i18n::t("pill.code.view.dropToAttach"))
            .radius(radius)
            .on_drop(cx.listener(|view, paths: &gpui::ExternalPaths, _, cx| view.take_files(paths.paths().to_vec(), cx)))
            .child(card);
        div().rounded(radius).drag_over::<gpui::ExternalText>(|el, _, _, _| el.shadow(super::sidebar::drop_ring())).child(zone).into_any_element()
    }

    /// La barra de estado de Formal y Liquid Glass.
    fn status_pills(
        &self,
        el: Div,
        branch: Option<String>,
        mode_color: Hsla,
        config: &config::ClaudeConfig,
        last_turn: Option<String>,
        fit: Fit,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = t();
        let menu_open = |menu: Menu| self.menu.is_some_and(|(open, _)| open == menu);
        // Angosto, las píldoras pasan a ícono (el texto queda en su globito) para que la
        // fila no se corte; muy angosto, además se va la duración.
        let narrow = fit != Fit::Wide;
        let tight = fit == Fit::Tight;
        let mode_label = self.mode_label_now(config);
        el.when_some(branch, |el, branch| {
            el.child(
                pill("status-branch")
                    .when(narrow, |el| el.tooltip(crate::hover::tip_text(branch.clone().into())))
                    .child(svg().path("icons/git-branch.svg").size(px(13.)).text_color(muted()))
                    .when(!narrow, |el| el.child(branch)),
            )
        })
        .child(
            pill("status-mode")
                .cursor_pointer()
                .text_color(fg())
                .when(menu_open(Menu::Mode), |el| el.bg(t.sel))
                .hover(|el| el.bg(hover_bg()))
                // El modo de permisos es el estado más delicado de la fila («Omitir permisos» va en
                // rojo): conserva su texto hasta el ancho mínimo.
                .map(|el| {
                    if tight {
                        el.tooltip(crate::hover::tip_text(mode_label.clone().into()))
                    } else {
                        el.tooltip(crate::hover::tip(if self.current_agent().is_some() { crate::i18n::t("pill.code.view.agentMode") } else { crate::i18n::t("pill.code.view.permMode") }))
                    }
                })
                .on_click(cx.listener(|view, event: &ClickEvent, window, cx| {
                    // En macOS, el menú del sistema (`NSMenu`, con su Liquid Glass); los modos de
                    // un agente ACP siguen con el dibujado.
                    if cfg!(target_os = "macos") && !expressive() && view.current_agent().is_none() {
                        view.native_mode_menu(event.position(), window, cx);
                    } else {
                        view.toggle_menu(Menu::Mode, event.position(), cx);
                    }
                }))
                .child(div().size(px(8.)).rounded_full().bg(mode_color))
                .when(!tight, |el| el.child(mode_label.clone())),
        )
        .when_some(last_turn, |el, turn| {
            el.child(
                pill("status-turn")
                    .flex_shrink(1.)
                    .min_w(px(0.))
                    .tooltip(crate::hover::tip_text(turn.clone().into()))
                    .child(svg().path("icons/history.svg").size(px(13.)).flex_none().text_color(muted()))
                    .child(div().min_w(px(0.)).truncate().child(turn)),
            )
        })
        .when_some(self.session_duration().filter(|_| !tight), |el, duration| {
            el.child(
                pill("status-duration")
                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.sessionLength")))
                    .child(svg().path("icons/coffee.svg").size(px(13.)).text_color(muted()))
                    .child(duration),
            )
        })
        .children(self.flat_agent_pills(narrow, cx))
        .when_some(self.status_text().filter(|_| self.configs.status_line), |el, line| {
            el.child(div().ml_auto().min_w(px(0.)).truncate().font_family(mono()).text_size(px(11.)).text_color(muted()).child(line))
        })
    }

    /// Cuánto lleva abierta la conversación a la vista («12m», «1h 5m»).
    fn session_duration(&self) -> Option<String> {
        self.active_chat().filter(|chat| !chat.items.is_empty()).map(|chat| {
            let minutes = chat.seen_at.elapsed().as_secs() / 60;
            if minutes >= 60 { format!("{}h {}m", minutes / 60, minutes % 60) } else { format!("{minutes}m") }
        })
    }

    /// Formal y Glass: el mapa de agentes, Remote Control y el aviso de límite, con las
    /// píldoras de estos estilos (en Expressive son los chips de `agent_chips`). Remote
    /// Control y el límite son de Claude: con un agente ACP no van.
    fn flat_agent_pills(&self, narrow: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use super::usage::Pop;
        let t = t();
        let chat = self.active_chat();
        // Los subagentes de Claude y los que esta conversación delegó con `atic_delegate`.
        let running = chat.map(|c| c.running_tasks() + self.busy_children(&c.key)).unwrap_or(0);
        let label = if running == 1 { crate::i18n::t("pill.code.view.oneAgent").to_string() } else { tf("pill.code.view.agentsCount", &[("running", &running)]) };
        let agents_on = self.pop == Some(Pop::Agents);
        let mut pills = vec![pill("agents-chip")
            .cursor_pointer()
            .when(agents_on, |el| el.bg(t.sel).text_color(fg()))
            .hover(|el| el.bg(hover_bg()))
            .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.agentsMap")))
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_pop(Pop::Agents, cx)))
            .child(svg().path("icons/layers.svg").size(px(13.)).text_color(if running > 0 { accent() } else { muted() }))
            .map(|el| if narrow { el.child(running.to_string()) } else { el.child(label) })
            .into_any_element()];
        if self.current_agent().is_some() {
            return pills;
        }
        let config = self.config();
        let connected = chat.is_some_and(|c| c.remote_url.is_some() || c.remote_state.as_deref() == Some("connected"));
        // Sin sesión todavía (nada enviado), no hay nada que conectar: se dice cuándo pasa.
        let live = chat.is_some_and(|c| c.live);
        let (dot, tip) = match (config.remote_control, connected) {
            (false, _) => (faint(), crate::i18n::t("pill.code.view.rcOff")),
            (true, true) => (green(), crate::i18n::t("pill.code.view.rcConnected")),
            (true, false) if !live => (amber(), crate::i18n::t("pill.code.view.rcPending")),
            (true, false) => (amber(), crate::i18n::t("pill.code.view.rcConnecting")),
        };
        pills.push(
            pill("rc-chip")
                .cursor_pointer()
                .when(config.remote_control, |el| el.text_color(fg()))
                .hover(|el| el.bg(hover_bg()))
                .tooltip(crate::hover::tip(tip))
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                    let on = !view.config().remote_control;
                    view.set_config(|c| c.remote_control = on, cx);
                    view.show_toast(
                        if on { crate::i18n::t("pill.code.view.rcOnToast") } else { crate::i18n::t("pill.code.view.rcOffToast") },
                        cx,
                    );
                }))
                .child(div().size(px(7.)).rounded_full().bg(dot))
                // Angosto: el teléfono en vez del nombre (el globito dice cuál es).
                .when(narrow, |el| el.child(svg().path("icons/smartphone.svg").size(px(13.)).text_color(muted())))
                .when(!narrow, |el| el.child("Remote Control"))
                .into_any_element(),
        );
        if let Some(alert) = &self.rate_alert {
            let tip = if alert.rejected { crate::i18n::t("pill.code.view.limitReached") } else { crate::i18n::t("pill.code.view.limitNear") };
            let color = if alert.rejected { red() } else { amber() };
            pills.push(
                pill("rate-chip")
                    .cursor_pointer()
                    .text_color(color)
                    .hover(|el| el.bg(hover_bg()))
                    .tooltip(crate::hover::tip(tip))
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_pop(Pop::Usage, cx)))
                    .child(svg().path("icons/gauge.svg").size(px(13.)).text_color(color))
                    .child(format!("{} · {}%", alert.label, alert.percent.round()))
                    .into_any_element(),
            );
        }
        pills
    }

    /// La línea de estado de la conversación visible (la referencia la muestra solo con una).
    fn status_text(&self) -> Option<String> {
        let chat = self.active_chat()?;
        let model = match chat.acp {
            Some(cli) => chat
                .acp_cfg
                .model_id()
                .map(|id| chat.acp_cfg.model_display(id))
                .or_else(|| super::acp::agent(cli).map(|a| a.name.to_string()))
                .unwrap_or_default(),
            None => self.model_label(&self.chat_model()),
        };
        Some(super::status_line(&model, chat.context, chat.total_cost, chat.last_duration_ms))
    }

    // --- Derecha: cambios, archivos y visor -----------------------------------------

    fn right_panel(&mut self, window: &mut Window, maximized: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let fade = if backdrop::pieces() { self.side_morph.borrow().fade() } else { 1. };
        let side = self.side;
        // El ancho que dejó el usuario, el mismo para todas las pestañas.
        let Widths { right: width, right_max: max_w, .. } = self.widths.get();
        // Una sola tira con todas las pestañas (`panel.rs`); a su lado, lo propio de la que
        // está a la vista y cerrar el panel. Los huecos libres de esta cabecera también
        // mueven la ventana (`drag_backdrop`).
        let strip = self.panel_strip(cx);
        let header = div()
            .relative()
            .h(px(HEAD_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(4.))
            .child(chrome::drag_backdrop(chrome::top_inset(t().gap)))
            .child(strip)
            .when(side == Some(Side::Diff) && self.doc.as_ref().is_some_and(|d| d.diff.is_some()), |el| {
                // «Abrir» (la referencia): del diff al archivo en el editor.
                let open = cx.listener(|view, _: &ClickEvent, _, cx| {
                    if let Some(doc) = view.doc.take() {
                        view.open_file(doc.path, cx);
                    }
                });
                let button = if expressive() {
                    gpui_m3::Button::new("doc-toggle", crate::i18n::t("pill.code.view.open")).icon("pen").outlined().size(gpui_m3::ButtonSize::Small).on_click(open).into_any_element()
                } else {
                    chip("doc-toggle", crate::i18n::t("pill.code.view.open"), false).on_click(open).into_any_element()
                };
                el.child(chrome::no_drag(button))
            })
            .when(side == Some(Side::Changes), |el| {
                // Mientras se actualiza, el indicador de carga en lugar del botón.
                if self.refreshing {
                    el.child(div().size(px(28.)).flex().items_center().justify_center().child(super::spinners::slot(20.)))
                } else {
                    el.child(chrome::no_drag(icon_action(
                        "changes-refresh",
                        "icons/rotate-cw.svg",
                        crate::i18n::t("pill.code.view.refresh"),
                        cx.listener(|view, _: &ClickEvent, _, cx| view.refresh_changes_now(cx)),
                    )))
                }
            })
            .when(side == Some(Side::Term), |el| el.child(chrome::no_drag(self.terminals.update(cx, |terminals, cx| terminals.tools(cx)))))
            // Cerrar el panel no cierra ninguna pestaña ni mata las consolas.
            .child(chrome::no_drag(icon_action(
                "side-close",
                "icons/x.svg",
                crate::i18n::t("pill.code.view.closePanel"),
                cx.listener(|view, _: &ClickEvent, _, cx| view.set_side(None, cx)),
            )))
            .when(!cfg!(target_os = "macos"), |el| el.child(controls_divider()))
            .child(chrome::controls_colored(maximized, HEAD_H, fg(), hover_bg()));
        let body = match side {
            Some(Side::Diff) if self.doc.is_some() => self.doc_body().into_any_element(),
            Some(Side::File) => self.editor_body(cx),
            Some(Side::Term) => self.terminals.clone().into_any_element(),
            Some(Side::Changes) => {
                // GPUI recorta lo que se desplaza con un rectángulo: la tarjeta del repo se cortaba
                // en recto contra el panel redondeado. Dos esquinas del color del panel, fijas abajo,
                // la cortan con su propia curva (16 de la tarjeta + 12 de margen = el radio del panel).
                let t = t();
                let masks = (t.gap > 0. && !backdrop::pieces()).then(|| {
                    let corner = |path: &'static str| svg().path(path).size(px(CARD_R)).text_color(t.pane);
                    [
                        div().absolute().bottom_0().left(px(LIST_PAD)).child(corner("icons/corner-mask-bl.svg")),
                        div().absolute().bottom_0().right(px(LIST_PAD)).child(corner("icons/corner-mask-br.svg")),
                    ]
                });
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(with_scrollbar(self.changes_list(cx), "changes-bar", self.scroll_for("changes")))
                    .children(masks.into_iter().flatten())
                    .into_any_element()
            }
            _ => {
                let roots: Vec<PathBuf> = self.workspaces.active().map(|w| w.folders.clone()).unwrap_or_default();
                self.files(&roots, window, cx).into_any_element()
            }
        };
        // Entre pestañas (Archivos, Cambios, la terminal…), el «fade through» de M3: la nueva
        // entra con fundido subiendo unos píxeles. Solo al cambiar de pestaña, no al abrir el panel.
        let body = if expressive() {
            Enter::new("right-tab-swap")
                .from(0., 6.)
                .on_change(side.map_or(0, |side| side as u64 + 1))
                .apply(div().flex_1().min_h(px(0.)).flex().flex_col().child(body), window, cx)
                .into_any_element()
        } else {
            body
        };
        let t = t();
        // El aire bajo el contenido. En Cambios, con las esquinas que cortan la lista (ver
        // arriba), el mismo de los lados: así la tarjeta queda a igual distancia del borde y
        // concéntrica con el panel. En lo demás, el radio del panel, para no pisar sus esquinas.
        let changes_masked = side == Some(Side::Changes) && !backdrop::pieces();
        let bottom_air = if changes_masked { LIST_PAD } else { t.r_pane };
        // El borde izquierdo se arrastra para cambiar el ancho; se guarda al soltar.
        let this = cx.weak_entity();
        let resize = gpui_m3::ResizeHandle::width("panel-resize", px(width))
            .min(px(PANEL_MIN_W))
            .max(px(max_w))
            .invert(true)
            .on_resize({
                let this = this.clone();
                move |size, _, cx| {
                    let _ = this.update(cx, |view, cx| {
                        view.set_panel_width(f32::from(size), false);
                        cx.notify();
                    });
                }
            })
            .on_resize_end(move |size, _, cx| {
                let _ = this.update(cx, |view, cx| {
                    view.set_panel_width(f32::from(size), true);
                    cx.notify();
                });
            });
        // En Expressive el panel entra desde la derecha con resorte (`m3-panel`, `motion.css:444`).
        let enter = Enter::new("right-panel-enter").from(32., 0.);
        if expressive() { enter.apply(div(), window, cx) } else { div() }
            .relative()
            .w(px(width))
            .flex_none()
            .flex()
            .flex_col()
            .map(|el| {
                if !backdrop::pieces() {
                    return el.bg(t.pane);
                }
                // Liquid Glass por piezas: un vidrio que sale del botón de la cabecera; el
                // contenido aparece cuando ya casi llegó.
                el.child(crate::glass_pieces::morph_slot(self.side_morph.clone(), t.r_pane))
            })
            .map(|el| {
                if t.gap > 0. {
                    el.ml(px(t.gap)).rounded(px(t.r_pane)).overflow_hidden().when(t.style == Style::Glass && !backdrop::pieces(), |el| {
                        el.border_1().border_color(t.highlight.opacity(0.35))
                    })
                } else {
                    el.border_l_1().border_color(line())
                }
            })
            .child(header.opacity(fade))
            // GPUI recorta con un rectángulo, no con la esquina redonda: sin este aire abajo, la
            // lista de Cambios o de Archivos se dibujaba sobre las esquinas del panel flotante.
            .child(div().flex_1().min_h(px(0.)).flex().flex_col().when(t.gap > 0., |el| el.pb(px(bottom_air))).opacity(fade).child(div().flex_1().min_h(px(0.)).flex().flex_col().overflow_hidden().child(body)))
            .child(div().absolute().top_0().bottom_0().left_0().w(px(8.)).child(resize))
    }

    /// Reparte el ancho de la ventana entre las columnas (`Widths`) para este cuadro.
    fn layout_widths(&self, window: &Window) -> Widths {
        let t = t();
        let viewport = f32::from(window.viewport_size().width);
        // Con paneles flotantes, el aire entre ellos tampoco es del chat.
        let room = viewport - CHAT_MIN_W - t.gap * 4.;
        let side_default = if expressive() { super::sidebar::SIDE_W } else { SIDE_W };
        let side_want = self.configs.sidebar_width.unwrap_or(side_default).clamp(SIDE_MIN_W, SIDE_MAX_W);
        let rail_w = if expressive() { RAIL_M3_W } else { RAIL_FLAT_W };
        let right_want = if self.side.is_some() { self.configs.panel_width.unwrap_or(RIGHT_W) } else { 0. };
        split_widths(room, self.sidebar_open, side_want, rail_w, right_want)
    }

    /// El ancho de la barra lateral (el del reparto) y el divisor de su borde derecho,
    /// que se arrastra para cambiarlo y lo guarda al soltar.
    pub(super) fn side_width(&self, cx: &mut Context<Self>) -> (f32, AnyElement) {
        let Widths { side: width, side_max: max_w, .. } = self.widths.get();
        let this = cx.weak_entity();
        let resize = gpui_m3::ResizeHandle::width("side-resize", px(width))
            .min(px(SIDE_MIN_W))
            .max(px(max_w))
            .on_resize({
                let this = this.clone();
                move |size, _, cx| {
                    let _ = this.update(cx, |view, cx| {
                        view.configs.sidebar_width = Some(f32::from(size).round());
                        cx.notify();
                    });
                }
            })
            .on_resize_end(move |size, _, cx| {
                let _ = this.update(cx, |view, cx| {
                    view.configs.sidebar_width = Some(f32::from(size).round());
                    view.configs.save();
                    cx.notify();
                });
            });
        (width, div().absolute().top_0().bottom_0().right_0().w(px(8.)).child(resize).into_any_element())
    }

    /// El ancho del panel derecho mientras se arrastra su borde; al soltar, se guarda.
    fn set_panel_width(&mut self, width: f32, save: bool) {
        self.configs.panel_width = Some(width.round());
        if save {
            self.configs.save();
        }
    }

    /// El panel Archivos: la búsqueda (con el índice) y el árbol o los resultados.
    fn files(&mut self, roots: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.file_search.read(cx).text().trim().to_string();
        let body = if query.is_empty() { self.file_tree(roots, window, cx).into_any_element() } else { self.file_results(&query, roots.len() > 1, cx) };
        let body = with_scrollbar(body, if query.is_empty() { "explorer-bar" } else { "file-results-bar" }, self.scroll_for(if query.is_empty() { "explorer" } else { "file-results" }));
        let this = cx.weak_entity();
        let ignored = gpui_m3::Switch::new("tree-ignored", self.tree_state.show_ignored()).on_toggle(move |on, _, cx| {
            let _ = this.update(cx, |view, _| view.set_show_ignored(on));
        });
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(div().px(px(10.)).pb(px(8.)).child(self.file_search.clone()))
            .child(
                div()
                    .px(px(10.))
                    .pb(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(ignored)
                    .child(div().text_size(px(12.5)).text_color(muted()).child(crate::i18n::t("pill.code.view.showIgnored"))),
            )
            .child(body)
    }

    fn file_results(&self, query: &str, several: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().id("file-results").track_scroll(&self.scroll_for("file-results")).flex_1().min_h(px(0.)).overflow_y_scroll().px(px(8.)).pb(px(12.)).flex().flex_col();
        let Some((_, index)) = self.file_index.as_ref() else {
            return list.child(div().p(px(10.)).text_size(px(13.)).text_color(muted()).child(crate::i18n::t("pill.code.view.searching"))).into_any_element();
        };
        let found = super::files::search(index, query, super::files::MAX_RESULTS);
        if found.is_empty() {
            return list.child(div().p(px(10.)).text_size(px(13.)).text_color(muted()).child(crate::i18n::t("pill.code.view.noResults"))).into_any_element();
        }
        // Con el tope alcanzado, lo dicho: puede haber más archivos que coinciden.
        let capped = found.len() >= super::files::MAX_RESULTS;
        for (row, file) in found.into_iter().enumerate() {
            let name = file.name().to_string();
            let dir = file.dir(several);
            let path = file.path.clone();
            let open = cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.file_cursor = Some(path.clone());
                view.open_doc(path.clone(), false, cx);
            });
            let menu_path = file.path.clone();
            let on_menu = cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_file_menu(menu_path.clone(), false, event.position, window, cx));
            let selected = self.active_file.as_ref().is_some_and(|p| super::same_path(p, &file.path));
            let color = kind_color(super::files::kind_of(&name));
            if expressive() {
                list = list.child(div().on_mouse_down(MouseButton::Right, on_menu).child(
                    gpui_m3::TreeRow::new(("found", row), name.clone())
                        .icon("file")
                        .when_some(color, |r, c| r.icon_color(c))
                        .dimmed(name.starts_with('.'))
                        .selected(selected)
                        .guides(false)
                        .tooltip(file.path.display().to_string())
                        .label_highlights(gpui_m3::match_ranges(&name, query))
                        .trailing(div().max_w(px(160.)).truncate().text_size(px(11.5)).text_color(muted()).child(dir))
                        .on_click(open),
                ));
                continue;
            }
            list = list.child(
                div()
                    .id(("found", row))
                    .tooltip(crate::hover::tip_text(SharedString::from(file.path.display().to_string())))
                    .h(px(30.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(selected, |el| el.bg(selected_bg()))
                    .hover(|el| el.bg(hover_bg()))
                    .on_mouse_down(MouseButton::Right, on_menu)
                    .on_click(open)
                    .child(svg().path("icons/file.svg").size(px(14.)).flex_none().text_color(color.unwrap_or_else(muted)))
                    .child(div().flex_none().text_color(fg()).when(name.starts_with('.'), |el| el.opacity(0.55)).child(highlighted_name(name, query)))
                    .child(div().min_w(px(0.)).truncate().text_size(px(11.5)).text_color(muted()).child(dir)),
            );
        }
        if capped {
            list = list.child(
                div().px(px(10.)).py(px(6.)).text_size(px(12.)).text_color(muted()).child(crate::i18n::tf(
                    "pill.code.view.searchCapped",
                    &[("n", &super::files::MAX_RESULTS)],
                )),
            );
        }
        // Con el índice lleno, lo que no entró no sale ni afinando: se avisa.
        if index.len() >= super::files::MAX_INDEX {
            list = list.child(
                div().px(px(10.)).py(px(6.)).text_size(px(12.)).text_color(muted()).child(crate::i18n::tf(
                    "pill.code.view.indexCapped",
                    &[("n", &super::files::MAX_INDEX)],
                )),
            );
        }
        list.into_any_element()
    }

    fn file_tree(&mut self, roots: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.explorer.rows(roots);
        // Las letras de git por ruta (de `self.repos`, ya cargado): solo lectura.
        let mut status_of: std::collections::HashMap<PathBuf, char> = std::collections::HashMap::new();
        for repo in &self.repos {
            for file in &repo.files {
                status_of.entry(file.path.clone()).or_insert(file.status);
            }
        }
        // Qué carpetas abiertas no muestran nada, para la nota en vez de nada.
        let bare: Vec<bool> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                row.dir && row.open && !rows.get(i + 1).is_some_and(|next| next.depth > row.depth)
            })
            .collect();
        let mut list = div().id("explorer").track_scroll(&self.scroll_for("explorer")).flex_1().min_h(px(0.)).overflow_y_scroll().px(px(8.)).pb(px(12.));
        if rows.is_empty() {
            list = list.child(
                div().p(px(10.)).text_size(px(13.)).text_color(muted()).child(crate::i18n::t("pill.code.view.addFolderHint")),
            );
        }
        let m3 = expressive();
        for (index, row) in rows.into_iter().enumerate() {
            let cursor = self.file_cursor.as_ref().is_some_and(|c| super::same_path(c, &row.path));
            let status = status_of.get(&row.path).copied();
            // La nota bajo una carpeta abierta que no muestra nada (vacía o sin permiso).
            let note = bare[index].then(|| dir_note(row.depth, &row.path));
            // El foco del teclado llega a la fila: su id no cambia si el árbol se reordena.
            let focus_id: gpui::ElementId = SharedString::from(format!("tree-{}", row.path.display())).into();
            if m3 {
                // El árbol de M3: sangría con guías, ícono con el color del tipo,
                // los ocultos atenuados y el archivo abierto resaltado. La letra de
                // git va al final y el cursor del teclado lleva un borde, no el relleno.
                let (root, dir) = (row.depth == 0, row.dir);
                let color = if dir { Some(accent()) } else { kind_color(super::files::kind_of(&row.name)) };
                let selected = !dir && self.active_file.as_ref().is_some_and(|p| super::same_path(p, &row.path));
                let menu_path = row.path.clone();
                let click_path = row.path.clone();
                let tree = gpui_m3::TreeRow::new(("file", index), row.name.clone())
                    .depth(row.depth)
                    .expanded(dir.then_some(row.open))
                    .icon(match (dir, row.open) {
                        (true, true) => "folder-open",
                        (true, false) => "folder",
                        _ => "file",
                    })
                    .when_some(color, |r, c| r.icon_color(c))
                    .root(root)
                    .dimmed(row.name.starts_with('.'))
                    .selected(selected)
                    .tooltip(row.path.display().to_string())
                    .when_some(status, |r, st| {
                        let (fg, bg) = status_badge(st);
                        r.trailing(
                            div()
                                .size(px(20.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .bg(bg)
                                .font_family(mono())
                                .text_size(px(11.))
                                .text_color(fg)
                                .child(st.to_string()),
                        )
                    })
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.file_cursor = Some(click_path.clone());
                        if dir {
                            view.toggle_tree(&click_path, root);
                            cx.notify();
                        } else {
                            view.open_doc(click_path.clone(), false, cx);
                        }
                    }));
                list = list.child(
                    tree_keys(
                        div().id(focus_id.clone()),
                        &focus_id,
                        if root { 17. } else { 15. },
                        row.path.clone(),
                        dir,
                        row.open,
                        root,
                        roots.to_vec(),
                        window,
                        cx,
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_file_menu(menu_path.clone(), dir, event.position, window, cx)),
                    ).child(
                    div()
                        .rounded(px(if root { 17. } else { 15. }))
                        .border_1()
                        .border_color(if cursor { accent() } else { gpui::transparent_black() })
                        .child(tree),
                    ),
                );
                if let Some(note) = note {
                    list = list.child(note);
                }
                continue;
            }
            let menu_path = row.path.clone();
            let click_path = row.path.clone();
            let key_path = row.path.clone();
            let root = row.depth == 0;
            let dir = row.dir;
            let chevron = if !dir {
                None
            } else if row.open {
                Some("icons/chevron-down.svg")
            } else {
                Some("icons/chevron-right.svg")
            };
            let icon = match (dir, row.open) {
                (true, true) => "icons/folder-open.svg",
                (true, false) => "icons/folder.svg",
                _ => "icons/file.svg",
            };
            // Como la referencia: el ícono lleva el color del tipo y el archivo abierto se resalta.
            let icon_color = if dir { accent() } else { kind_color(super::files::kind_of(&row.name)).unwrap_or_else(muted) };
            let selected = !dir && self.active_file.as_ref().is_some_and(|p| super::same_path(p, &row.path));
            let row_el = div()
                    .id(focus_id.clone())
                    .tooltip(crate::hover::tip_text(SharedString::from(row.path.display().to_string())))
                    .h(px(30.))
                    .pl(px(6. + row.depth as f32 * 16.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if cursor { accent() } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .text_size(px(13.5))
                    .when(selected, |el| el.bg(selected_bg()))
                    .when(!selected, |el| el.hover(|el| el.bg(hover_bg())))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_file_menu(menu_path.clone(), dir, event.position, window, cx)),
                    )
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.file_cursor = Some(click_path.clone());
                        if dir {
                            view.toggle_tree(&click_path, root);
                            cx.notify();
                        } else {
                            view.open_doc(click_path.clone(), false, cx);
                        }
                    }))
                    .child(div().w(px(14.)).flex_none().when_some(chevron, |el, chevron| {
                        el.child(svg().path(chevron).size(px(12.)).text_color(faint()))
                    }))
                    .child(svg().path(icon).size(px(15.)).flex_none().text_color(icon_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(fg())
                            .when(root, |el| el.font_weight(FontWeight::SEMIBOLD))
                            .when(row.name.starts_with('.'), |el| el.opacity(0.55))
                            .child(row.name),
                    )
                    .when_some(status, |el, st| {
                        let (fg, bg) = status_badge(st);
                        el.child(
                            div()
                                .flex_none()
                                .min_w(px(20.))
                                .h(px(20.))
                                .px(px(5.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .bg(bg)
                                .font_family(mono())
                                .text_size(px(11.))
                                .text_color(fg)
                                .child(st.to_string()),
                        )
                    });
            // El teclado llega a la fila: Enter o Espacio la activa, ← pliega, → abre
            // y ↑↓ pasan a la fila vecina.
            list = list.child(tree_keys(row_el, &focus_id, 8., key_path, dir, row.open, root, roots.to_vec(), window, cx));
            if let Some(note) = note {
                list = list.child(note);
            }
        }
        // Con el árbol recortado, lo que no entró no se ve: se avisa.
        if self.explorer.truncated() {
            list = list.child(
                div().px(px(10.)).py(px(6.)).text_size(px(12.)).text_color(muted()).child(crate::i18n::tf(
                    "pill.code.view.treeCapped",
                    &[("n", &crate::kit::explorer::MAX_ROWS)],
                )),
            );
        }
        list
    }

    fn changes_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().id("changes").track_scroll(&self.scroll_for("changes")).flex_1().min_h(px(0.)).overflow_y_scroll().px(px(LIST_PAD)).pb(px(12.)).flex().flex_col().gap(px(10.));
        let total = self.changed_files();
        let added: usize = self.repos.iter().flat_map(|r| &r.files).map(|f| f.added).sum();
        let removed: usize = self.repos.iter().flat_map(|r| &r.files).map(|f| f.removed).sum();
        if self.repos.is_empty() {
            let text = if self.refreshing { crate::i18n::t("pill.code.view.checkingChanges") } else { crate::i18n::t("pill.code.view.noFolders") };
            return list.child(div().p(px(8.)).text_size(px(13.)).text_color(muted()).child(text));
        }
        if total == 0 {
            // Git falló: la nota del error en vez de «Todo al día» (vacío no es limpio).
            if let Some(error) = self.repos.iter().filter_map(|r| r.error.clone()).next() {
                let text = crate::i18n::tf("pill.code.view.gitError", &[("error", &error)]);
                if expressive() {
                    let empty = gpui_m3::EmptyState::new("changes-error")
                        .shape(gpui_m3::ShapeName::Cookie9)
                        .tone(gpui_m3::Tone::Tertiary)
                        .size(px(64.))
                        .icon("alert")
                        .title(crate::i18n::t("pill.code.view.gitErrorTitle"))
                        .text(text.clone());
                    return list.child(div().pt(px(24.)).flex().justify_center().child(empty));
                }
                return list.child(
                    div()
                        .pt(px(48.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .size(px(48.))
                                .mb(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(removed_bg())
                                .child(svg().path("icons/circle-x.svg").size(px(22.)).text_color(red())),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(crate::i18n::t("pill.code.view.gitErrorTitle")))
                        .child(div().px(px(16.)).text_center().text_size(px(13.)).text_color(muted()).child(text)),
                );
            }
            // Sin nada que confirmar: «Todo al día», como en la referencia (si alguna carpeta es un repo).
            if self.repos.iter().any(|r| r.is_repo) {
                if expressive() {
                    let empty = gpui_m3::EmptyState::new("changes-clear")
                        .shape(gpui_m3::ShapeName::Cookie9)
                        .tone(gpui_m3::Tone::Primary)
                        .size(px(64.))
                        .icon("check")
                        .title(crate::i18n::t("pill.code.view.allClear"))
                        .text(crate::i18n::t("pill.code.view.noUncommitted"));
                    return list.child(div().pt(px(24.)).flex().justify_center().child(empty));
                }
                return list.child(
                    div()
                        .pt(px(48.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .size(px(48.))
                                .mb(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(added_bg())
                                .child(svg().path("icons/check.svg").size(px(22.)).text_color(green())),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(crate::i18n::t("pill.code.view.allClear")))
                        .child(div().text_size(px(13.)).text_color(muted()).child(crate::i18n::t("pill.code.view.noUncommitted"))),
                );
            }
        }
        if total == 0 {
            for (index, repo) in self.repos.iter().enumerate() {
                list = list.child(self.repo_group(index, repo, cx));
            }
            return list;
        }
        list = list.child(
            div()
                .px(px(6.))
                .flex()
                .items_center()
                .text_size(px(13.))
                .child(div().flex_1().text_color(muted()).child(if total == 1 {
                    crate::i18n::t("pill.code.view.oneFileChanged").to_string()
                } else {
                    tf("pill.code.view.filesChanged", &[("total", &total)])
                }))
                .child(div().font_family(mono()).text_size(px(12.)).text_color(green()).child(format!("+{added}")))
                .child(div().ml(px(6.)).font_family(mono()).text_size(px(12.)).text_color(red()).child(format!("−{removed}"))),
        );
        for (repo_index, repo) in self.repos.iter().enumerate() {
            list = list.child(self.repo_group(repo_index, repo, cx));
        }
        list
    }

    /// Un repositorio del panel de cambios: se pliega si tiene cambios; si no,
    /// dice «Al día» o que la carpeta no es un repositorio git.
    fn repo_group(&self, index: usize, repo: &Repo, cx: &mut Context<Self>) -> AnyElement {
        let count = repo.files.len();
        let clean = repo.is_repo && count == 0;
        let open = count > 0 && !self.collapsed_repos.contains(&repo.root);
        // El +/− total de la tarjeta (contra HEAD, como el global de arriba).
        let added: usize = repo.files.iter().map(|f| f.added).sum();
        let removed: usize = repo.files.iter().map(|f| f.removed).sum();
        let header = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().min_w(px(0.)).truncate().font_weight(FontWeight::SEMIBOLD).child(repo.name.clone()))
            .when(count > 0, |el| {
                el.child(
                    div()
                        .min_w(px(20.))
                        .h(px(20.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(accent_soft())
                        .text_size(px(11.))
                        .text_color(accent())
                        .child(count.to_string()),
                )
            })
            .when(count > 0, |el| {
                el.child(div().font_family(mono()).text_size(px(12.)).text_color(green()).child(format!("+{added}"))).child(
                    div().ml(px(6.)).font_family(mono()).text_size(px(12.)).text_color(red()).child(format!("−{removed}")),
                )
            })
            .child(div().flex_1())
            .when(clean, |el| {
                if let Some(error) = repo.error.clone() {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_size(px(12.))
                            .text_color(amber())
                            .child(svg().path("icons/circle-x.svg").size(px(12.)).text_color(amber()))
                            .child(crate::i18n::tf("pill.code.view.gitError", &[("error", &error)])),
                    )
                } else {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_size(px(12.))
                            .text_color(green())
                            .child(svg().path("icons/check.svg").size(px(12.)).text_color(green()))
                            .child(crate::i18n::t("pill.code.view.upToDate")),
                    )
                }
            })
            .when_some(repo.branch.clone(), |el, branch| {
                // «rama ↑2 ↓1»: lo por subir y por bajar, solo con remoto.
                let label = match repo.ahead_behind {
                    Some((ahead, behind)) => format!("{branch} ↑{ahead} ↓{behind}"),
                    None => branch,
                };
                let chip = div()
                    .id(("branch", index))
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(8.))
                    .bg(code_bg())
                    .text_size(px(12.))
                    .text_color(muted())
                    .child(svg().path("icons/git-branch.svg").size(px(12.)).text_color(muted()))
                    .child(label);
                el.child(match repo.ahead_behind {
                    Some((ahead, behind)) => chip.tooltip(crate::hover::tip_text(
                        tf("pill.code.view.upDownTip", &[("ahead", &ahead), ("behind", &behind)]).into(),
                    )),
                    None => chip,
                })
            });
        // El mensaje y los botones (commit, subir, bajar) van sobre las secciones.
        let mut rows = div().flex().flex_col().pb(px(6.));
        if open {
            rows = rows.child(self.commit_row(index, repo, cx));
        }
        for section in [Section::Staged, Section::Work, Section::Untracked, Section::Conflict] {
            let files: Vec<(usize, &FileChange)> =
                repo.files.iter().enumerate().filter(|(_, f)| f.section() == section).collect();
            if files.is_empty() {
                continue;
            }
            rows = rows.child(self.section_block(index, repo, section, &files, cx));
        }
        let root = repo.root.clone();
        let toggle = cx.listener(move |view, open: &bool, _, cx| {
            if *open {
                view.collapsed_repos.remove(&root);
            } else {
                view.collapsed_repos.insert(root.clone());
            }
            cx.notify();
        });
        if expressive() && count > 0 {
            return gpui_m3::ExpandableCard::new(("repo", index))
                .open(open)
                .header(header)
                .on_toggle(move |open, window, cx| toggle(&open, window, cx))
                .child(rows)
                .into_any_element();
        }
        let chevron = if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" };
        div()
            .rounded(px(r_card()))
            .border_1()
            .border_color(line())
            .bg(card_bg())
            .flex()
            .flex_col()
            .child(
                div()
                    .id(("repo-head", index))
                    .h(px(42.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(count > 0, |el| el.cursor_pointer().on_click(move |_, window, cx| toggle(&!open, window, cx)))
                    .child(if count > 0 {
                        svg().path(chevron).size(px(12.)).flex_none().text_color(faint()).into_any_element()
                    } else {
                        svg().path("icons/folder.svg").size(px(14.)).flex_none().text_color(faint()).into_any_element()
                    })
                    .child(header),
            )
            .when(!repo.is_repo, |el| el.child(div().px(px(14.)).pb(px(12.)).text_size(px(13.)).text_color(muted()).child(crate::i18n::t("pill.code.view.notRepo"))))
            .when(open, |el| el.child(rows))
            .into_any_element()
    }

    /// El mensaje de commit con su botón, y subir/bajar (con spinner en curso).
    /// El botón va deshabilitado sin mensaje o sin nada preparado.
    fn commit_row(&self, index: usize, repo: &Repo, cx: &mut Context<Self>) -> AnyElement {
        let root = repo.root.clone();
        let busy = self.git.busy.contains(&repo.root);
        let field = self.commit_field(&repo.root, cx);
        let can = self.can_commit(&repo.root, cx);
        let commit_id = ("commit", index);
        let commit_label = crate::i18n::t("pill.code.view.commit");
        let commit_btn = if can {
            let root = root.clone();
            div()
                .id(commit_id)
                .h(px(30.))
                .px(px(12.))
                .flex()
                .flex_none()
                .items_center()
                .rounded(px(8.))
                .bg(accent_soft())
                .cursor_pointer()
                .hover(|el| el.bg(hover_bg()))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent())
                .tooltip(crate::hover::tip_text(crate::i18n::t("pill.code.view.commitTip").into()))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.do_commit(root.clone(), cx)))
                .child(commit_label.clone())
        } else {
            div()
                .id(commit_id)
                .h(px(30.))
                .px(px(12.))
                .flex()
                .flex_none()
                .items_center()
                .rounded(px(8.))
                .bg(code_bg())
                .text_size(px(12.5))
                .text_color(faint())
                .child(commit_label)
        };
        let push_label = crate::i18n::t("pill.code.view.pushTip");
        let pull_label = crate::i18n::t("pill.code.view.pullTip");
        let push = if busy {
            div().id(("push-busy", index)).size(px(28.)).flex_none().flex().items_center().justify_center().child(gpui_m3::LoadingIndicator::new().size(px(14.)))
        } else {
            let root = root.clone();
            div()
                .id(("push", index))
                .size(px(28.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|el| el.bg(hover_bg()))
                .tooltip(crate::hover::tip_text(push_label.into()))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.do_push(root.clone(), cx)))
                .child(svg().path("icons/arrow-up.svg").size(px(14.)).text_color(muted()))
        };
        let pull = if busy {
            div().id(("pull-busy", index)).size(px(28.)).flex_none().flex().items_center().justify_center().child(gpui_m3::LoadingIndicator::new().size(px(14.)))
        } else {
            let root = root.clone();
            div()
                .id(("pull", index))
                .size(px(28.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|el| el.bg(hover_bg()))
                .tooltip(crate::hover::tip_text(pull_label.into()))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.do_pull(root.clone(), cx)))
                .child(svg().path("icons/download.svg").size(px(14.)).text_color(muted()))
        };
        div()
            .px(px(6.))
            .pb(px(2.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().flex_1().min_w(px(0.)).child(field))
            .child(commit_btn)
            .child(push)
            .child(pull)
            .into_any_element()
    }

    /// Una sección del repo (Preparados, Cambios, Sin seguimiento, Conflictos)
    /// con su conteo, su +/− y su acción (preparar o sacar todo). Los conflictos
    /// van en rojo, con icono de alerta.
    fn section_block(
        &self,
        index: usize,
        repo: &Repo,
        section: Section,
        files: &[(usize, &FileChange)],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (title, alert) = match section {
            Section::Staged => (crate::i18n::t("pill.code.view.staged"), false),
            Section::Work => (crate::i18n::t("pill.code.view.changes"), false),
            Section::Untracked => (crate::i18n::t("pill.code.view.untracked"), false),
            Section::Conflict => (crate::i18n::t("pill.code.view.conflicts"), true),
        };
        // El +/− de la sección: lo preparado y lo del árbol ya vienen sumados;
        // lo sin seguimiento suma sus líneas (las cuenta el panel).
        let (plus, minus) = match section {
            Section::Staged => (repo.staged_added, repo.staged_removed),
            Section::Work => (repo.work_added, repo.work_removed),
            Section::Untracked => (files.iter().map(|(_, f)| f.added).sum(), 0),
            Section::Conflict => (0, 0),
        };
        let root = repo.root.clone();
        let mut head = div()
            .px(px(14.))
            .pt(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD);
        head = if alert {
            head.text_color(red())
                .child(gpui_m3::Icon::new("alert").size(px(13.)).color(red()))
                .child(div().child(title))
        } else {
            head.text_color(muted()).child(div().child(title))
        };
        head = head
            .child(div().text_color(faint()).child(files.len().to_string()))
            .when(plus + minus > 0, |el| {
                el.child(div().font_family(mono()).text_color(green()).child(format!("+{plus}")))
                    .child(div().font_family(mono()).text_color(red()).child(format!("−{minus}")))
            })
            .child(div().flex_1());
        // La acción de la sección: preparar o sacar todo (los conflictos se resuelven a mano).
        head = match section {
            Section::Staged => {
                let root = root.clone();
                head.child(section_text_btn(
                    ("unstage-all", index),
                    crate::i18n::t("pill.code.view.unstageAll"),
                    cx,
                    move |view, cx| view.unstage_all(root.clone(), cx),
                ))
            }
            Section::Work => {
                let root = root.clone();
                head.child(section_text_btn(
                    ("stage-all-work", index),
                    crate::i18n::t("pill.code.view.stageAll"),
                    cx,
                    move |view, cx| view.stage_section(root.clone(), Section::Work, cx),
                ))
            }
            Section::Untracked => {
                let root = root.clone();
                head.child(section_text_btn(
                    ("stage-all-untracked", index),
                    crate::i18n::t("pill.code.view.stageAll"),
                    cx,
                    move |view, cx| view.stage_section(root.clone(), Section::Untracked, cx),
                ))
            }
            Section::Conflict => head,
        };
        let mut body = div().flex().flex_col();
        for &(file_index, file) in files {
            body = body.child(change_row(index * 10_000 + file_index, &repo.root, file, cx));
        }
        div().flex().flex_col().child(head).child(body).into_any_element()
    }

    /// «¿Descartar los cambios?» (descartar siempre pregunta, como al cerrar con cambios).
    fn git_confirm_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = self.git.confirm.as_ref()?;
        let body = if confirm.untracked {
            tf("pill.code.view.discardUntracked", &[("names", &confirm.display)])
        } else {
            tf("pill.code.view.discardTracked", &[("names", &confirm.display)])
        };
        Some(
            gpui_m3::Dialog::new("git-discard")
                .icon("alert")
                .title(crate::i18n::t("pill.code.view.discardTitle"))
                .width(px(430.))
                .on_dismiss(cx.listener(|view, _: &ClickEvent, _, cx| view.answer_discard(false, cx)))
                .child(div().text_color(muted()).child(body))
                .action(
                    gpui_m3::Button::new("git-discard-cancel", crate::i18n::t("pill.code.editor.cancel"))
                        .text()
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.answer_discard(false, cx))),
                )
                .action(
                    gpui_m3::Button::new("git-discard-ok", crate::i18n::t("pill.code.editor.discard"))
                        .filled()
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.answer_discard(true, cx))),
                )
                .into_any_element(),
        )
    }

    /// El scroll de la lista `key`, el mismo cuadro tras cuadro (`with_scrollbar`).
    pub(super) fn scroll_for(&self, key: impl Into<SharedString>) -> gpui::ScrollHandle {
        self.scrolls.borrow_mut().entry(key.into()).or_insert_with(gpui::ScrollHandle::new).clone()
    }

    fn doc_body(&self) -> impl IntoElement {
        const LINE_H: f32 = 20.0;
        let doc = self.doc.as_ref().expect("visor abierto");
        let body = div().flex_1().min_h(px(0.)).font_family(mono()).text_size(px(12.5)).bg(code_bg()).border_t_1().border_color(line());
        if let Some(note) = &doc.note {
            return body.child(div().p(px(16.)).text_color(muted()).child(note.clone()));
        }
        if let (Some(lines), true) = (&doc.diff, doc.show_diff) {
            // El diff de gpui-m3: números viejo y nuevo, tramos sin cambios plegados y
            // «Mostrar todo». Se interpreta una vez por cambio del archivo.
            let diff = doc_diff(doc, lines);
            let name = file_name(&doc.path);
            let scroll = self.scroll_for(format!("code-doc-diff-{}", doc.id));
            return body.flex().flex_col().child(with_scrollbar(
                div()
                    .id(("code-doc-diff", doc.id as usize))
                    .track_scroll(&scroll)
                    .size_full()
                    .overflow_y_scroll()
                    .p(px(10.))
                    .child(gpui_m3::DiffView::from_diff(("code-doc-diff-view", doc.id as usize), diff).path(name).show_all_label(super::tools::show_all).fold_label(super::tools::folded).nav(true)),
                ("code-doc-diff-bar", doc.id as usize),
                scroll,
            ));
        }
        let lines = doc.lines.clone();
        let syntax = super::highlight::doc_syntax(&doc.lines, &doc.path);
        let gutter = lines.len().max(1).to_string().len() as f32 * 8.0 + 24.0;
        let scroll = self.doc_scrolls.borrow_mut().entry(doc.id as usize).or_insert_with(gpui::UniformListScrollHandle::new).clone();
        body.relative().child(
            gpui::uniform_list(("code-doc", doc.id as usize), lines.len(), move |range, _, cx| {
                // Los colores del resaltado, solo de las filas a la vista.
                let palette = gpui_m3::SyntaxPalette::of(cx);
                range
                    .map(|index| {
                        let text = lines[index].clone();
                        let styled = match syntax.borrow_mut().as_mut() {
                            Some(syntax) => gpui::StyledText::new(text).with_highlights(super::highlight::line_styles(syntax, &lines, index, &palette)),
                            None => gpui::StyledText::new(text),
                        };
                        div()
                            .h(px(LINE_H))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .w(px(gutter))
                                    .flex_none()
                                    .pr(px(12.))
                                    .flex()
                                    .justify_end()
                                    .text_color(muted())
                                    .child((index + 1).to_string()),
                            )
                            .child(div().flex_1().min_w(px(0.)).truncate().text_color(code_text()).child(styled))
                            .into_any_element()
                    })
                    .collect()
            })
            .track_scroll(&scroll)
            .size_full(),
        )
        .child(gpui_m3::Scrollbar::new(("code-doc-bar", doc.id as usize), scroll))
    }
}

/// `list`, que ya se desplaza con `scroll` (su `track_scroll`), con la barra de gpui-m3
/// encima a la derecha. El envoltorio toma el lugar de la lista en la columna: crece y se
/// encoge como ella.
pub(super) fn with_scrollbar(list: impl IntoElement, id: impl Into<gpui::ElementId>, scroll: gpui::ScrollHandle) -> Div {
    div().relative().flex_1().min_h(px(0.)).flex().flex_col().child(list).child(gpui_m3::Scrollbar::new(id, scroll))
}

/// El color del ícono según el tipo de archivo (los de la referencia, que pinta el
/// ícono y deja el nombre en el color del texto).
fn kind_color(kind: super::files::Kind) -> Option<Hsla> {
    use super::files::Kind;
    match kind {
        Kind::Code => Some(accent()),
        Kind::Style => Some(gpui::rgb(0xc678dd).into()),
        Kind::Doc => Some(gpui::rgb(0x56b6c2).into()),
        Kind::Config => Some(amber()),
        Kind::Image => Some(green()),
        Kind::Other => None,
    }
}

/// Una fila del árbol que se alcanza con Tab: Enter o Espacio la activa (abre el
/// archivo o alterna la carpeta, como el clic), ← pliega, → abre, y ↑↓ pasan el
/// foco y el cursor a la fila vecina (el orden de Tab). Como las filas de la
/// barra (`sidebar.rs`).
fn tree_keys(
    el: Stateful<Div>,
    focus_id: &gpui::ElementId,
    radius: f32,
    path: PathBuf,
    dir: bool,
    open: bool,
    root: bool,
    roots: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<CodeView>,
) -> Stateful<Div> {
    // Un clic en la fila le da el foco (gpui-m3 no lo hace solo): así las flechas y Enter
    // funcionan justo después de clicar, sin tener que llegar con Tab.
    let (_, handle, _) = gpui_m3::interaction::use_focus(focus_id, window, cx);
    gpui_m3::interaction::keyboard_focus(el, focus_id, gpui::Corners::all(px(radius)), false, window, cx)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| window.focus(&handle, cx))
        .on_key_down(cx.listener(
        move |view, event: &gpui::KeyDownEvent, window, cx| {
            // Cmd+Retroceso (Ctrl en el resto) elimina lo enfocado, tras confirmar.
            if event.keystroke.key == "backspace" && (event.keystroke.modifiers.platform || event.keystroke.modifiers.control) {
                cx.stop_propagation();
                if let Some(target) = view.file_cursor.clone().or(Some(path.clone())) {
                    view.delete_target(target, window, cx);
                }
                return;
            }
            if event.keystroke.modifiers.modified() {
                return;
            }
            let key = event.keystroke.key.as_str();
            match key {
                // F2 renombra lo enfocado (el diálogo parte con su nombre).
                "f2" => {
                    cx.stop_propagation();
                    if let Some(target) = view.file_cursor.clone().or(Some(path.clone())) {
                        view.rename_target(target, window, cx);
                    }
                }
                "enter" | "space" if !event.is_held => {
                    cx.stop_propagation();
                    view.file_cursor = Some(path.clone());
                    if dir {
                        view.toggle_tree(&path, root);
                        cx.notify();
                    } else {
                        view.open_doc(path.clone(), false, cx);
                    }
                }
                "enter" | "space" => {}
                "up" | "down" => {
                    cx.stop_propagation();
                    // El cursor y el foco pasan a la fila vecina.
                    let rows = view.explorer.rows(&roots);
                    let at = rows.iter().position(|r| super::same_path(&r.path, &path));
                    let next = match (key, at) {
                        ("up", Some(i)) => i.checked_sub(1),
                        ("up", None) => rows.len().checked_sub(1),
                        (_, Some(i)) => Some((i + 1).min(rows.len().saturating_sub(1))),
                        (_, None) => (!rows.is_empty()).then_some(0),
                    };
                    if let Some(n) = next {
                        view.file_cursor = Some(rows[n].path.clone());
                        cx.notify();
                    }
                    if key == "up" {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
                "left" if dir && open => {
                    cx.stop_propagation();
                    view.file_cursor = Some(path.clone());
                    view.toggle_tree(&path, root);
                    cx.notify();
                }
                "right" if dir && !open => {
                    cx.stop_propagation();
                    view.file_cursor = Some(path.clone());
                    view.toggle_tree(&path, root);
                    cx.notify();
                }
                _ => {}
            }
        },
    ))
}

/// La letra de git de una fila del árbol y sus colores, como en `change_row`:
/// verde lo agregado (`A`) o nuevo (`N`), rojo lo borrado (`D`) y ámbar el resto.
fn status_badge(status: char) -> (Hsla, Hsla) {
    match status {
        'A' | 'N' => (green(), added_bg()),
        'D' => (red(), removed_bg()),
        _ => (amber(), code_bg()),
    }
}

/// El nombre de un resultado de la búsqueda con lo que coincide resaltado,
/// en negrita y el acento (como las @-menciones).
fn highlighted_name(name: String, query: &str) -> AnyElement {
    let ranges = gpui_m3::match_ranges(&name, query);
    if ranges.is_empty() {
        return name.into_any_element();
    }
    let style = gpui::HighlightStyle { color: Some(accent()), font_weight: Some(FontWeight(700.)), ..Default::default() };
    let ranges: Vec<_> = ranges
        .into_iter()
        .filter(|r| r.end <= name.len() && name.is_char_boundary(r.start) && name.is_char_boundary(r.end))
        .map(|r| (r, style))
        .collect();
    gpui::StyledText::new(name).with_highlights(ranges).into_any_element()
}

/// La nota bajo una carpeta abierta que no muestra nada: vacía o sin permiso
/// de lectura, en vez de nada.
fn dir_note(depth: usize, path: &std::path::Path) -> impl IntoElement {
    let text = match crate::kit::explorer::dir_note(path) {
        crate::kit::explorer::DirNote::Empty => crate::i18n::t("pill.code.view.emptyFolder"),
        crate::kit::explorer::DirNote::Denied => crate::i18n::t("pill.code.view.unreadableFolder"),
    };
    div()
        .pl(px(6. + (depth + 1) as f32 * 16.))
        .pr(px(8.))
        .py(px(4.))
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.5))
        .text_color(muted())
        .child(svg().path("icons/folder.svg").size(px(13.)).text_color(faint()))
        .child(text)
}

/// El diff del visor: el `git diff` del archivo, o todo agregado si git no lo conoce. Se
/// guarda el último (la tarjeta se dibuja a cada cuadro) y se rehace cuando el visor
/// recarga el archivo, que cambia el `Arc` de las líneas.
fn doc_diff(doc: &crate::kit::viewer::Doc, lines: &std::sync::Arc<Vec<crate::kit::viewer::DiffLine>>) -> std::rc::Rc<gpui_m3::Diff> {
    thread_local! {
        static LAST: std::cell::RefCell<Option<(std::sync::Arc<Vec<crate::kit::viewer::DiffLine>>, std::rc::Rc<gpui_m3::Diff>)>> =
            const { std::cell::RefCell::new(None) };
    }
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        if let Some((of, diff)) = last.as_ref() {
            if std::sync::Arc::ptr_eq(of, lines) {
                return diff.clone();
            }
        }
        let diff = std::rc::Rc::new(match &doc.patch {
            Some(patch) => gpui_m3::Diff::from_unified(patch),
            None => gpui_m3::Diff::new("", &doc.lines.join("
")),
        });
        *last = Some((lines.clone(), diff.clone()));
        diff
    })
}

/// Un botón chico de icono con tooltip (las acciones de cada fila y sección).
fn icon_btn(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    tip: impl Into<SharedString>,
    on_click: impl Fn(&mut CodeView, &mut Context<CodeView>) + 'static,
    cx: &mut Context<CodeView>,
) -> AnyElement {
    div()
        .id(id)
        .size(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|el| el.bg(hover_bg()))
        .tooltip(crate::hover::tip_text(tip.into()))
        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| on_click(view, cx)))
        .child(svg().path(icon).size(px(14.)).text_color(muted()))
        .into_any_element()
}

/// El «Preparar todo» / «Sacar todo» de una sección.
fn section_text_btn(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    cx: &mut Context<CodeView>,
    on_click: impl Fn(&mut CodeView, &mut Context<CodeView>) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    div()
        .id(id)
        .h(px(24.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(accent())
        .hover(|el| el.bg(hover_bg()))
        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| on_click(view, cx)))
        .child(label)
        .into_any_element()
}

fn change_row(id: usize, root: &std::path::Path, file: &FileChange, cx: &mut Context<CodeView>) -> impl IntoElement {
    // Los conflictos van en rojo, con icono de alerta en vez de la letra.
    let conflict = file.is_conflict();
    let (fg, bg) = if conflict {
        (red(), removed_bg())
    } else {
        match file.status {
            'A' | 'N' => (green(), added_bg()),
            'D' => (red(), removed_bg()),
            _ => (amber(), code_bg()),
        }
    };
    let path = file.path.clone();
    let menu_path = file.path.clone();
    let root = root.to_path_buf();
    let mut row = div()
        .id(("change", id))
        .tooltip(crate::hover::tip_text(SharedString::from(file.path.display().to_string())))
        .mx(px(6.))
        .h(px(44.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|el| el.bg(hover_bg()))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_file_menu(menu_path.clone(), false, event.position, window, cx)),
        )
        // También los borrados abren su diff contra HEAD (el visor lo trae de git);
        // la nota `fileGone` queda para lo inexistente sin diff.
        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
            view.open_doc(path.clone(), true, cx);
        }))
        .child(
            div()
                .size(px(22.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(bg)
                .font_family(mono())
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(if conflict {
                    gpui_m3::Icon::new("alert").size(px(12.)).color(fg).into_any_element()
                } else {
                    file.status.to_string().into_any_element()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                // En renombres: «viejo → nuevo».
                .child(div().truncate().text_size(px(13.5)).child(file.display_name()))
                .when(!file.dir.is_empty(), |el| el.child(div().truncate().text_size(px(11.5)).text_color(muted()).child(file.dir.clone()))),
        )
        .when(file.added + file.removed > 0, |el| el.child(gpui_m3::DiffBar::new(file.added, file.removed)))
        .when(file.added > 0, |el| el.child(div().font_family(mono()).text_size(px(12.)).text_color(green()).child(format!("+{}", file.added))))
        .when(file.removed > 0, |el| el.child(div().font_family(mono()).text_size(px(12.)).text_color(red()).child(format!("−{}", file.removed))));
    // Las acciones de la fila: preparar, sacar de preparados o descartar (con
    // confirmación). Los conflictos se resuelven a mano: sin botones.
    match file.section() {
        Section::Staged => {
            let (root, path, name) = (root.clone(), file.path.clone(), file.display_name());
            row = row.child(icon_btn(
                ("unstage", id),
                "icons/minus.svg",
                tf("pill.code.view.unstageTip", &[("name", &name)]),
                move |view, cx| view.unstage_paths(root.clone(), vec![path.clone()], cx),
                cx,
            ));
        }
        Section::Work | Section::Untracked => {
            let untracked = file.section() == Section::Untracked;
            let (root, path, name) = (root.clone(), file.path.clone(), file.display_name());
            let (root_discard, path_discard) = (root.clone(), path.clone());
            row = row
                .child(icon_btn(
                    ("stage", id),
                    "icons/plus.svg",
                    tf("pill.code.view.stageTip", &[("name", &name)]),
                    move |view, cx| view.stage_paths(root.clone(), vec![path.clone()], cx),
                    cx,
                ))
                .child(icon_btn(
                    ("discard", id),
                    "icons/trash.svg",
                    tf("pill.code.view.discardTip", &[("name", &name)]),
                    move |view, cx| view.request_discard(root_discard.clone(), vec![path_discard.clone()], untracked, cx),
                    cx,
                ));
        }
        Section::Conflict => {}
    }
    row
}

pub(super) fn todo_rows(list: &[(String, String)]) -> impl IntoElement {
    let mut rows = div().px(px(14.)).pb(px(12.)).pt(px(2.)).flex().flex_col().gap(px(6.)).border_t_1().border_color(line());
    for (text, status) in list {
        let (icon, color, strike) = match status.as_str() {
            "completed" => ("icons/check.svg", green(), true),
            "in_progress" => ("icons/circle-dot.svg", accent(), false),
            _ => ("icons/circle.svg", faint(), false),
        };
        rows = rows.child(
            div()
                .pt(px(4.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(svg().path(icon).size(px(14.)).flex_none().text_color(color))
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(if strike { muted() } else if status == "in_progress" { accent() } else { fg() })
                        .when(strike, |el| el.line_through())
                        .child(text.clone()),
                ),
        );
    }
    rows
}

/// El input de una herramienta, como mejor se lee: el comando, las líneas de
/// una edición, el contenido escrito o el JSON.
pub(super) fn tool_input(tool: &ToolCall) -> AnyElement {
    let Some(input) = &tool.input else {
        return div().into_any_element();
    };
    let field = |name: &str| input.get(name).and_then(Value::as_str);
    // Lo que se escribe en la terminal, con el `$` de siempre.
    if let Some(command) = field("command") {
        return super::tools::output(format!("{}-command", tool.id), command, 8, Some("$"), false).into_any_element();
    }
    // Edit, MultiEdit y Write: el diff de gpui-m3 con números de línea, tramos sin cambios
    // plegados y «Mostrar todo». MultiEdit, un diff por edición en el orden en que se aplican;
    // Write, todo agregado (pasadas 40 filas, «Mostrar todo»).
    let diffs = super::edits::edit_diffs(&tool.name, input);
    if !diffs.is_empty() {
        let total = diffs.len();
        let mut column = div().flex().flex_col().gap(px(8.));
        for (n, edit) in diffs.iter().enumerate() {
            let view = gpui_m3::DiffView::new(SharedString::from(format!("{}-diff-{n}", tool.id)), &edit.old, &edit.new)
                .show_all_label(super::tools::show_all)
                .fold_label(super::tools::folded)
                .when(tool.name == "Write", |view| view.max_rows(RESULT_LINES));
            column = column
                .when(total > 1, |el| el.child(div().text_size(px(11.5)).text_color(muted()).child(tf("pill.code.view.changeOf", &[("n", &(n + 1)), ("total", &total)]))))
                .child(view);
        }
        return column.into_any_element();
    }
    // NotebookEdit: el código o texto nuevo de la celda; otro `content`, tal cual.
    let text = field("new_source").filter(|_| tool.name == "NotebookEdit").or_else(|| field("content"));
    if let Some(text) = text {
        return super::tools::output(format!("{}-text", tool.id), text, RESULT_LINES, None, false).into_any_element();
    }
    if tool.name == "TodoWrite" {
        return todo_rows(&todos(tool)).into_any_element();
    }
    let json = serde_json::to_string_pretty(input).unwrap_or_default();
    super::tools::output(format!("{}-json", tool.id), &json, RESULT_LINES, None, false).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_check_de_hecho_deja_de_pedir_cuadros_al_asentarse() {
        // Mientras entra con resorte, cada cuadro.
        assert_eq!(done_redraw(0., false), DoneRedraw::EveryFrame);
        assert_eq!(done_redraw(DONE_POP_SECS - 0.01, false), DoneRedraw::EveryFrame);
        // Asentado: un solo redibujo al empezar el fundido y otro al irse.
        assert_eq!(done_redraw(DONE_POP_SECS, false), DoneRedraw::At(DONE_FADE_AT));
        assert_eq!(done_redraw(1.2, false), DoneRedraw::At(DONE_FADE_AT));
        assert_eq!(done_redraw(DONE_FADE_AT + 0.1, false), DoneRedraw::At(DONE_SECS));
        assert_eq!(done_redraw(DONE_SECS, false), DoneRedraw::Never);
        // Con movimiento reducido no hay resorte: ni un cuadro continuo.
        assert_eq!(done_redraw(0., true), DoneRedraw::At(DONE_FADE_AT));
        // El resorte ya se asentó cuando se deja de animar: cortar ahí no salta.
        assert!((gpui_m3::Spring::SPATIAL.step(DONE_POP_SECS) - 1.).abs() < 0.01);
        assert_eq!(done_pop(DONE_POP_SECS, false), 1.);
        assert_eq!(done_pop(0.1, true), 1.);
    }

    #[test]
    fn la_vista_previa_del_razonamiento_es_su_ultima_linea() {
        assert_eq!(last_line("primero\nsegundo\ntercero  \n\n"), "tercero");
        assert_eq!(last_line(""), "");
        // Con un texto largo mira solo el final, sin cortar una letra en dos.
        let long = format!("{}\nfinal con ñ", "á".repeat(500));
        assert_eq!(last_line(&long), "final con ñ");
        assert!(!last_line(&"ñ".repeat(300)).is_empty());
    }

    #[test]
    fn el_chat_conserva_su_minimo_al_repartir_el_ancho() {
        // Ventana ancha: cada columna mide lo que pidió.
        let wide = split_widths(1600. - CHAT_MIN_W, true, 300., 56., 600.);
        assert_eq!((wide.side, wide.right, wide.rail), (300., 600., false));
        // Una barra muy ancha no deja al panel derecho bajo su mínimo, y su divisor lo sabe.
        let crowded = split_widths(1000. - CHAT_MIN_W, true, 480., 56., 600.);
        assert_eq!(crowded.side, 1000. - CHAT_MIN_W - PANEL_MIN_W);
        assert_eq!(crowded.right, PANEL_MIN_W);
        assert!(crowded.side + crowded.right <= 1000. - CHAT_MIN_W);
        // Sin lugar para la barra completa: el riel.
        let narrow = split_widths(800. - CHAT_MIN_W, true, 264., 56., 380.);
        assert!(narrow.rail);
        assert_eq!(narrow.side, 56.);
    }
}

/// El aviso de un chat suelto todavía vacío.
pub(super) fn loose_notice() -> AnyElement {
    if expressive() {
        // El estado vacío de M3: la forma quieta cambia al pasar el mouse (un resorte que se
        // asienta, nada continuo).
        return div()
            .pt(px(110.))
            .flex()
            .justify_center()
            .child(
                gpui_m3::EmptyState::new("loose-empty")
                    .shape(gpui_m3::ShapeName::Cookie9)
                    .breathe_on_hover(gpui_m3::ShapeName::Clover8)
                    .icon("chat")
                    .title(crate::i18n::t("pill.code.view.looseTitle"))
                    .text(crate::i18n::t("pill.code.view.looseText")),
            )
            .into_any_element();
    }
    div()
        .pt(px(140.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.))
        .child(svg().path("icons/agents/claude.svg").size(px(40.)).text_color(faint()))
        .child(div().text_size(px(15.)).text_color(muted()).child(crate::i18n::t("pill.code.view.looseNotice")))
        .into_any_element()
}

/// Cuánto dura el ✓ de la presencia del agente después de un turno, contando el fundido.
const DONE_SECS: f32 = 2.4;
/// Hasta cuándo entra el ✓ con resorte: `Spring::SPATIAL` ya se asentó (≈0,48 s).
const DONE_POP_SECS: f32 = 0.5;
/// Desde cuándo se funde el ✓ (con un resorte de efectos corto, que se detiene solo).
const DONE_FADE_AT: f32 = DONE_SECS - 0.4;

/// Cuándo hay que volver a dibujar el ✓ a los `t` segundos de terminar el turno: cada
/// cuadro solo mientras entra con resorte; después, una vez al empezar el fundido y otra
/// al irse. Entre medio no pide cuadros.
#[derive(Debug, PartialEq)]
enum DoneRedraw {
    EveryFrame,
    At(f32),
    Never,
}

fn done_redraw(t: f32, reduced: bool) -> DoneRedraw {
    if t < DONE_POP_SECS && !reduced {
        DoneRedraw::EveryFrame
    } else if t < DONE_FADE_AT {
        DoneRedraw::At(DONE_FADE_AT)
    } else if t < DONE_SECS {
        DoneRedraw::At(DONE_SECS)
    } else {
        DoneRedraw::Never
    }
}

/// La escala de entrada del ✓ (0 → 1, con rebote) a los `t` segundos.
fn done_pop(t: f32, reduced: bool) -> f32 {
    if reduced || t >= DONE_POP_SECS { 1. } else { gpui_m3::Spring::SPATIAL.step(t) }
}

thread_local! {
    /// Los redibujos diferidos del ✓ ya pedidos (vista, instante): no se apilan temporizadores.
    static DONE_TIMERS: std::cell::RefCell<std::collections::HashSet<(gpui::EntityId, std::time::Instant)>> = Default::default();
}

/// Avisa a la vista que se está dibujando cuando llegue `at`, una sola vez.
fn redraw_at(at: std::time::Instant, window: &mut Window, cx: &mut gpui::App) {
    let view = window.current_view();
    if DONE_TIMERS.with(|timers| timers.borrow_mut().insert((view, at))) {
        let timer = cx.background_executor().timer(at.saturating_duration_since(std::time::Instant::now()));
        cx.spawn(async move |cx| {
            timer.await;
            DONE_TIMERS.with(|timers| timers.borrow_mut().remove(&(view, at)));
            cx.update(|cx| cx.notify(view));
        })
        .detach();
    }
}

/// En qué está la presencia del agente al final del chat.
#[derive(Clone)]
enum Presence {
    /// Hay turno. `dim`: está escribiendo texto (el texto mismo ya dice que trabaja).
    Working { dim: bool },
    /// Terminó el turno en `since`.
    Done { since: std::time::Instant },
    /// Terminó el turno, pero espera a sus subagentes o a algo en segundo plano.
    Waiting { label: String },
}

/// La presencia del agente en Expressive: el indicador que cambia de forma mientras
/// trabaja y, al terminar, la misma marca SoftBurst ✓ que usa la barra para «hecho», que
/// entra con resorte y se apaga sola. Todo sale del estado (`dim`, `since`), no de cuándo
/// se dibujó: abrir la conversación a mitad del ✓ lo muestra en su punto.
#[derive(IntoElement)]
struct AgentPresence {
    mode: Presence,
}

impl RenderOnce for AgentPresence {
    fn render(self, window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        use gpui_m3::{Icon, Shape, ShapeName, Spring};
        let scheme = gpui_m3::Theme::of(cx).clone();
        use gpui_m3::theme::type_scale::{self, TypeScaleExt};
        let row = div().h(px(28.)).flex().items_center().gap(px(10.)).type_style(type_scale::LABEL_LARGE).text_color(muted());
        match self.mode {
            Presence::Working { dim } => {
                // Sin resorte: «dim» cambia cada vez que llega texto, y animarlo pedía
                // 60 cuadros por segundo mientras el agente escribe.
                // Atenuado a 0,65 y no menos: el texto ya es `muted` y tiene que leerse.
                row.opacity(if dim { 0.65 } else { 1. })
                    // En la capa de indicadores (`spinners.rs`): girar no rehace el hilo.
                    // Solo la forma animada: el botón de detener y la barra ya dicen que trabaja.
                    .child(div().size(px(28.)).flex().items_center().justify_center().child(super::spinners::slot(22.)))
            }
            Presence::Done { since } => {
                let t = since.elapsed().as_secs_f32();
                let reduced = gpui_m3::MotionSettings::get(cx).reduced;
                match done_redraw(t, reduced) {
                    DoneRedraw::EveryFrame => gpui_m3::motion::request_animation_frame(window),
                    DoneRedraw::At(at) => redraw_at(since + std::time::Duration::from_secs_f32(at), window, cx),
                    DoneRedraw::Never => {}
                }
                // Entra con el resorte espacial desde 60 %; al final se funde con un resorte de
                // efectos (pide cuadros solo mientras se mueve).
                let pop = done_pop(t, reduced);
                let fade = gpui_m3::motion::animate_f32("agent-presence-fade", Spring::EFFECTS_SLOW, if t < DONE_FADE_AT { 1. } else { 0. }, window, cx);
                let size = 22. * (0.6 + 0.4 * pop);
                row.opacity(fade)
                    .child(
                        div().size(px(28.)).flex().items_center().justify_center().child(
                            Shape::new(ShapeName::SoftBurst).size(px(size)).color(scheme.primary_container).child(Icon::new("check").size(px(size * 0.55)).color(scheme.on_primary_container)),
                        ),
                    )
                    .child(crate::i18n::t("pill.code.view.done"))
            }
            // Quieto: un reloj en su forma, sin girar (no hay nada que mirar hasta que vuelva).
            Presence::Waiting { label } => row
                .child(
                    div().size(px(28.)).flex().items_center().justify_center().child(
                        Shape::new(ShapeName::Cookie4).size(px(22.)).color(scheme.surface_container_highest).child(Icon::new("icons/timer.svg").size(px(13.)).color(scheme.on_surface_variant)),
                    ),
                )
                .child(label),
        }
    }
}
