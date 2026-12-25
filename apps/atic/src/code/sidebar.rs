//! La barra lateral, como la de la referencia: «Nueva conversación»,
//! Historial, los proyectos (cada uno se pliega y muestra sus últimas
//! conversaciones) y abajo el perfil, Apariencia y Configuración. Plegada
//! queda el riel de M3. También la página de historial y el menú contextual
//! de una conversación (abrir, renombrar, eliminar). Las listas de conversaciones
//! (`project_convs`, `loose_chats`, `session_row`) son las de los tres estilos: Formal y
//! Glass dibujan sus filas con `view::flat_session_row` y `view::flat_more`.

use crate::i18n::tf;
use gpui::{
    anchored, deferred, div, point, prelude::*, px, AnyElement, ClickEvent, Context, Anchor, Corners, Div, ElementId, FontWeight, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, SharedString, Window,
};
use gpui_m3::interaction::{focus_ring, focusable, keyboard_focus, use_focus};
use gpui_m3::{
    apply_reorder, Avatar, Badge, Button, Chip, Dialog, EmptyState, Fab, FavStar, GrabHandle, IconButton, MenuItem, NavItem, RailItem, ReorderEvent, ReorderList,
    KeyCombo, KeyNames, Tone,
};
use serde_json::{json, Value};

use super::enter::{stagger, Enter};
use super::marks::{bucket_of, Bucket};
use super::style::t;
use super::chat::RowState;
use super::history_cache::{list_show, ListShow};
use super::{CodeView, SessionInfo, LOOSE};
use gpui_m3::shapes::ShapeName;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

/// El ancho de fábrica de la barra de Expressive (el usuario lo cambia arrastrando).
pub(super) const SIDE_W: f32 = 244.;
const RAIL_W: f32 = super::view::RAIL_M3_W;
const TOP_H: f32 = 48.;
/// Desde qué ancho de barra caben las teclas de «Nueva conversación» junto a su texto (texto
/// ~160 px, ícono, teclas ~56 px y los rellenos de la fila y de la barra), y bajo cuál ni el
/// texto entero cabe y va el corto.
const NEW_CHAT_KEYS_W: f32 = 300.;
const NEW_CHAT_SHORT_W: f32 = 224.;
/// Conversaciones a la vista bajo cada proyecto.
const SHOWN: usize = 3;
/// Chats sueltos a la vista.
const LOOSE_SHOWN: usize = 5;
/// Conversaciones activas a la vista en la barra sin carpetas.
const LIST_SHOWN: usize = 20;
/// La repisa «Hechas» de la barra sin carpetas (no es un proyecto: solo una clave).
const ALL_KEY: u64 = u64::MAX - 1;
/// Las zonas donde se suelta un proyecto arrastrado: cada carpeta (por su id), los proyectos
/// sueltos y el título «Proyectos». Los dos últimos significan «sacar de su carpeta».
const LOOSE_ZONE: u64 = 0;
const HEADER_ZONE: u64 = u64::MAX;
/// Toda la lista de la barra: soltar un proyecto en ella, fuera de otra carpeta, lo deja suelto.
const SIDEBAR_ZONE: u64 = u64::MAX - 2;
/// Las repisas «Hechas» y «Pospuestas» de los chats de una carpeta llevan su id sumado a esto, para
/// no chocar con las de un proyecto.
const GROUP_SHELF: u64 = 1 << 40;
/// Filas de una repisa abierta que se arman de una vez («Ver más» trae otra tanda): armar las
/// ~126 «Hechas» en cada dibujo dejaba el hilo principal al 48 %.
const SHELF_PAGE: usize = 30;
/// Cuántas filas de una repisa entran animadas al abrirla.
const SHELF_ENTERS: usize = 12;

/// Una repisa que se abrió: cuándo (para la entrada de sus filas) y cuántas tandas muestra.
#[derive(Clone, Copy)]
pub(super) struct ShelfView {
    opened: std::time::Instant,
    pages: usize,
}

impl ShelfView {
    fn opened() -> Self {
        Self { opened: std::time::Instant::now(), pages: 1 }
    }
}

/// Cómo entra una fila de la barra.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RowEnter {
    /// Al aparecer: lo que no está en una repisa.
    Mount,
    /// Con la apertura de su repisa. La hora es la de la apertura y no la de la fila: una que
    /// llega después a las primeras ya aparece en su sitio, sin animarse de la nada.
    Since(std::time::Instant),
    /// Sin entrada.
    Still,
}

fn shelf_enter(index: usize, opened: Option<std::time::Instant>) -> RowEnter {
    match opened {
        Some(at) if index < SHELF_ENTERS => RowEnter::Since(at),
        _ => RowEnter::Still,
    }
}

/// Qué filas de una repisa abierta se arman, por su lugar: las primeras `pages` tandas y la
/// elegida aunque quede más abajo (si no, la conversación abierta no se vería en la barra). Y
/// cuántas quedan sin armar.
fn shelf_rows(total: usize, pages: usize, selected: Option<usize>) -> (Vec<usize>, usize) {
    let limit = total.min(pages.max(1).saturating_mul(SHELF_PAGE));
    let mut rows: Vec<usize> = (0..limit).collect();
    rows.extend(selected.filter(|index| (limit..total).contains(index)));
    let hidden = total - rows.len();
    (rows, hidden)
}

/// Teclas de una fila de la barra con el foco: Enter o Espacio la activan con la misma acción
/// del clic, y las flechas pasan a la fila de arriba o de abajo (el orden de Tab).
fn row_keys(activate: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> impl Fn(&KeyDownEvent, &mut Window, &mut gpui::App) + 'static {
    move |event, window, cx| {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" | "space" if !event.is_held => activate(&ClickEvent::default(), window, cx),
            "enter" | "space" => {}
            _ => return arrow_keys(event, window, cx),
        }
        cx.stop_propagation();
    }
}

/// Las flechas arriba y abajo pasan el foco a la fila anterior o siguiente.
fn arrow_keys(event: &KeyDownEvent, window: &mut Window, cx: &mut gpui::App) {
    if event.keystroke.modifiers.modified() {
        return;
    }
    match event.keystroke.key.as_str() {
        "up" => window.focus_prev(cx),
        "down" => window.focus_next(cx),
        _ => return,
    }
    cx.stop_propagation();
}

/// Una fila de la barra que se alcanza con Tab (y las flechas), con el anillo de foco de M3
/// solo cuando llega el teclado. `el` no lleva `on_click` propio: lo activa `row_keys`.
fn keyboard_row(
    el: gpui::Stateful<Div>,
    focus_id: impl Into<ElementId>,
    radius: f32,
    activate: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::Stateful<Div> {
    let focus_id = focus_id.into();
    keyboard_focus(el.relative(), &focus_id, Corners::all(px(radius)), false, window, cx).on_key_down(row_keys(activate))
}

/// Una conversación sobre la que se abrió el menú contextual o se renombra.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SessionRef {
    pub workspace: u64,
    pub session_id: String,
    pub title: String,
}

/// La etiqueta del estado con la hora detrás («Lista · 12 h»); sin estado, solo la hora.
fn state_meta(state: super::chat::RowState, time: Option<String>) -> Option<String> {
    match (state.label(), time) {
        (Some(label), Some(time)) => Some(format!("{label} · {time}")),
        (Some(label), None) => Some(label.to_string()),
        (None, time) => time,
    }
}

/// «ahora», «5 min», «3 h», «2 d»; acepta segundos o milisegundos.
pub(super) fn ago(time: f64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.);
    let seconds = if time > 1e12 { time / 1000. } else { time };
    let elapsed = (now - seconds).max(0.);
    if elapsed < 60. {
        crate::i18n::t("pill.code.sidebar.now").into()
    } else if elapsed < 3600. {
        format!("{} min", (elapsed / 60.) as u64)
    } else if elapsed < 86400. {
        format!("{} h", (elapsed / 3600.) as u64)
    } else {
        format!("{} d", (elapsed / 86400.) as u64)
    }
}

/// El aro del destino de soltar: una pista que no depende solo del color de fondo. Es una sombra
/// sin desenfoque, así que no mueve nada al aparecer.
pub(super) fn drop_ring() -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow { color: t().accent, offset: gpui::point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(1.5), inset: false }]
}

fn section(label: &'static str, action: impl IntoElement) -> Div {
    div()
        .h(px(30.))
        .mt(px(16.))
        .pl(px(10.))
        .pr(px(4.))
        .flex()
        .items_center()
        .justify_between()
        .type_emphasized(type_scale::LABEL_MEDIUM)
        .text_color(t().accent)
        .child(label)
        .child(action)
}

/// Una conversación de la barra: su proyecto, la guardada (si la hay) y la abierta (si la hay).
type Conv<'a> = (u64, Option<&'a SessionInfo>, Option<&'a super::Chat>);

/// Las conversaciones de un grupo en el orden de `list` (los ids que no están, en su orden de
/// siempre y arriba: son las nuevas).
fn arrange<'a>(mut convs: Vec<Conv<'a>>, list: &[String]) -> Vec<Conv<'a>> {
    convs.sort_by_key(|(_, info, _)| info.and_then(|info| list.iter().position(|s| *s == info.session_id)).map_or(0, |at| at + 1));
    convs
}

/// La conversación que delegó en esta, si es un subagente.
fn parent_key<'a>(chat: Option<&'a super::Chat>) -> Option<&'a str> {
    chat.and_then(|c| c.delegation.as_ref()).map(|d| d.parent.as_str())
}

/// Saca de los grupos (Fijadas, Trabajando, Activas, Hechas) los subagentes: se ven solo
/// dentro de su conversación (sus tarjetas y el botón «n agentes»), no en la barra.
/// `parent_open` dice si sigue abierta la conversación (por clave) que delegó en un chat vivo;
/// `saved_parent` da la sesión padre anotada en las marcas, que sobrevive a reiniciar la pill.
/// El de un padre que ya no está queda en su grupo como cualquier conversación, para no
/// perderlo. No toca el orden de los que quedan.
fn hide_subagents<'a>(groups: &mut [Vec<Conv<'a>>; 4], parent_open: impl Fn(&str) -> bool, saved_parent: impl Fn(&str) -> bool) {
    for group in groups.iter_mut() {
        group.retain(|(_, info, chat)| {
            let live = parent_key(*chat).is_some_and(&parent_open);
            let session = info.map(|i| i.session_id.as_str()).or_else(|| chat.and_then(|c| c.listed_session()));
            let saved = session.is_some_and(&saved_parent);
            !(live || saved)
        });
    }
}

/// Las sesiones previas ya reemplazadas por chats vivos visibles en la barra.
fn live_superseded(chats: &[super::Chat], is_shown: impl Fn(&super::Chat) -> bool) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for chat in chats {
        if !is_shown(chat) {
            continue;
        }
        let listed = chat.listed_session();
        for prev in chat.transfer_prev_sessions() {
            if listed != Some(prev) {
                out.insert(prev.to_string());
            }
        }
    }
    out
}

/// La fecha de una sesión en segundos (el sidecar la da en segundos o en milisegundos).
fn seconds(time: Option<f64>) -> f64 {
    let time = time.unwrap_or(0.);
    if time > 1e12 {
        time / 1000.
    } else {
        time
    }
}

/// Dos proyectos con las mismas carpetas leen las mismas sesiones: en la lista de todos, cada
/// conversación va una vez, en el proyecto de su chat abierto si lo tiene (`opened_in`).
fn dedupe_sessions<'a>(all: Vec<(u64, &'a SessionInfo)>, opened_in: impl Fn(&str) -> Option<u64>) -> Vec<(u64, &'a SessionInfo)> {
    let mut out: Vec<(u64, &'a SessionInfo)> = Vec::with_capacity(all.len());
    for (workspace, info) in all {
        match out.iter_mut().find(|(_, seen)| seen.session_id == info.session_id) {
            Some(seen) => {
                if opened_in(&info.session_id) == Some(workspace) {
                    seen.0 = workspace;
                }
            }
            None => out.push((workspace, info)),
        }
    }
    out
}

/// El título pequeño de un grupo de conversaciones (Fijadas, Trabajando, Activas). `muted` y
/// no `faint`: sobre el fondo claro de Formal y de Liquid Glass `faint` no se lee.
fn group_label(text: impl Into<SharedString>) -> Div {
    div().px(px(10.)).pt(px(8.)).pb(px(2.)).type_style(type_scale::LABEL_SMALL).text_color(t().muted).child(text.into())
}

fn hint(text: &'static str) -> Div {
    div().px(px(10.)).py(px(4.)).type_style(type_scale::BODY_SMALL).text_color(t().muted).child(text)
}

/// «Cargando…» con el indicador de M3 al lado (en la capa de indicadores: girar no rehace la
/// barra).
fn loading_hint() -> Div {
    let text = crate::i18n::t("pill.code.sidebar.loading");
    if !super::view::expressive() {
        return hint(text);
    }
    hint(text).flex().items_center().gap(px(8.)).child(super::spinners::slot(14.))
}

/// El pie de la lista sin carpetas: «Hechas» y «Pospuestas» justo sobre el perfil. Abiertas
/// crecen hacia arriba hasta un tope y se desplazan solas, sin empujar el perfil fuera.
pub(super) fn shelf_dock(id: &'static str, shelves: Div) -> gpui::Stateful<Div> {
    div().id(id).flex_none().max_h(px(280.)).overflow_y_scroll().px(px(8.)).pt(px(4.)).border_t_1().border_color(t().border.opacity(0.6)).child(shelves)
}

impl CodeView {
    /// «Nueva conversación» arriba de la barra: un botón tonal a lo ancho, alineado con las
    /// filas de abajo (sin la sombra del FAB, que flotaba sobre todo lo demás), y el atajo a
    /// la derecha.
    pub(super) fn new_chat_button(&self, id: &'static str, label: &'static str, on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> AnyElement {
        let key = super::shortcuts::effective(&self.configs.shortcuts).into_iter().find(|(row, _)| row.id == "new_conversation").map(|(_, key)| key);
        // El texto se recorta antes que el atajo (y nunca el atajo por el borde).
        // Con la barra muy angosta, el nombre corto (entero, sin recortar).
        let side = self.widths.get().side;
        let label = if side < NEW_CHAT_SHORT_W { crate::i18n::t("pill.code.sidebar.newChatShort") } else { label };
        // `Medium`: el alto y la letra (13,5) de las filas de abajo, de la misma familia.
        let button = Button::new(id, label).tonal().icon("plus").size(gpui_m3::ButtonSize::Medium).full_width(true).truncate(true).on_click(on_click);
        // Las teclas, como en Atajos (`KeyCombo`), solo si caben enteras junto al texto; con la
        // barra angosta el atajo pasa al globito.
        let roomy = side >= NEW_CHAT_KEYS_W;
        match key {
            Some(key) if roomy => button
                .trailing(KeyCombo::new(SharedString::from(format!("{id}-keys")), key).names(KeyNames::spanish()).small(true).muted(true))
                .into_any_element(),
            Some(key) => button.tooltip(format!("{label} · {}", super::shortcuts::label(&key))).into_any_element(),
            None => button.into_any_element(),
        }
    }

    pub(super) fn sidebar_m3(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Plegada por el usuario o porque la ventana no da para la barra completa.
        if !self.sidebar_open || self.widths.get().rail {
            return self.rail(cx);
        }
        let top = div()
            .relative()
            .h(px(TOP_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(10.))
            .child(crate::kit::chrome::drag_backdrop_inset(crate::kit::chrome::top_inset(super::style::t().gap), true, false))
            .child(div().flex_none().w(px(crate::kit::chrome::LIGHTS_W)).h_full())
            .child(div().flex_1())
            .child(crate::kit::chrome::no_drag(
                IconButton::new("side-search", "search").size(px(32.)).tooltip(crate::keymap::hint(crate::i18n::t("pill.code.sidebar.commandsTip"))).on_click(cx.listener(
                    |view, _: &ClickEvent, window, cx| view.open_palette(window, cx),
                )),
            ))
            .child(crate::kit::chrome::no_drag(
                IconButton::new("side-hide", "panel-left").size(px(32.)).tooltip(crate::keymap::hint(crate::i18n::t("pill.code.sidebar.sidebarTip"))).on_click(cx.listener(
                    |view, _: &ClickEvent, _, cx| {
                        view.sidebar_open = false;
                        cx.notify();
                    },
                )),
            ));
        let on_new = cx.listener(|view, _: &ClickEvent, window, cx| view.new_conversation(window, cx));
        // Sin proyecto activo, la «Nueva conversación» ofrece dónde empezar; sin
        // ningún proveedor listo, el chat nuevo lo avisa con un botón a Agentes.
        let pick = self.new_pick.then(|| self.new_pick_panel(cx));
        let warn = (self.page == super::Page::Chat && self.active_chat().is_none_or(|chat| chat.items.is_empty() && chat.session_id.is_none()) && self.no_provider_ready(cx))
            .then(|| self.no_provider_panel(cx));
        let nav = div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .px(px(8.))
            .pb(px(4.))
            .child(div().flex().mt(px(2.)).mb(px(6.)).child(self.new_chat_button("chat-new", crate::i18n::t("pill.code.sidebar.newConversation"), on_new)))
            .children(pick)
            .children(warn)
            .child(div().relative().child(crate::glide::mark_on(self.side_glide(cx), super::view::side_key("nav-history"), self.page == super::Page::History, Some(17.))).child(NavItem::new("nav-history", crate::i18n::t("pill.code.sidebar.history")).icon("history").indicator(false).selected(self.page == super::Page::History).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.page = super::Page::History;
                    view.load_history(cx);
                    cx.notify();
                },
            ))))
            .children(self.inbox_listed().then(|| {
                let on = self.page == super::Page::Inbox;
                let count = self.inbox_count();
                let mut item = NavItem::new("nav-inbox", crate::i18n::t("pill.code.inbox.title")).icon("check").indicator(false).selected(on);
                if count > 0 {
                    item = item.trailing(Badge::new(count.to_string()));
                }
                div()
                    .relative()
                    .child(crate::glide::mark_on(self.side_glide(cx), super::view::side_key("nav-inbox"), on, Some(17.)))
                    .child(item.on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.open_inbox(cx))))
            }));

        let list_mode = self.configs.sidebar_list;
        let layout = IconButton::new("side-layout", if list_mode { "folder" } else { "layers" })
            .size(px(32.))
            .tooltip(if list_mode { crate::i18n::t("pill.code.sidebar.layoutFolders") } else { crate::i18n::t("pill.code.sidebar.layoutList") })
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_sidebar_list(cx)));
        let new_space = IconButton::new("ws-create", "folder-plus")
            .size(px(32.))
            .tooltip(crate::i18n::t("pill.code.sidebar.newSpace"))
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.open_new_space(window, cx)));
        let new_group = IconButton::new("group-create", "icons/folders.svg")
            .size(px(32.))
            .tooltip(crate::i18n::t("pill.code.sidebar.newGroup"))
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.new_group(None, window, cx)));
        let actions = div().flex().items_center().child(layout).child(new_space);
        // Las cabeceras pegadas de las repisas se eligen antes de armar las listas.
        let floats = &self.side_floats;
        floats.list.begin();
        floats.dock.begin();
        let scroll = div()
            .id("side-scroll")
            .track_scroll(floats.list.scroll())
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .px(px(8.))
            .pb(px(12.))
            .on_hover(cx.listener(|view, on: &bool, _, cx| view.hover_zone_set(SIDEBAR_ZONE, *on, cx)))
            // Un chat soltado en la barra, fuera de una carpeta, vuelve a «Chats».
            .on_drop::<super::split::ChatDrag>(cx.listener(|view, drag: &super::split::ChatDrag, _, cx| view.drop_chat_in_group(None, drag, cx)));
        let scroll = match self.split_groups_m3(window, cx) {
            Some(groups) => scroll.child(groups),
            None => scroll,
        };
        let mut bottom = None;
        let scroll = if list_mode {
            // Sin carpetas: todas las conversaciones en una lista, cada una con su proyecto arriba.
            let (list, shelves) = self.conversation_list(window, cx);
            // Abiertas, las hechas siguen la lista en el mismo desplazamiento: en el pie la
            // partían en dos. Cerradas, solo su fila queda en el pie.
            let open = self.settled_open.contains(&ALL_KEY) || self.snoozed_open.contains(&ALL_KEY);
            let scroll = scroll.child(section(crate::i18n::t("pill.code.sidebar.conversations"), actions)).child(list);
            if open {
                scroll.children(shelves)
            } else {
                bottom = shelves;
                scroll
            }
        } else {
            // Las carpetas van primero (se reordenan arrastrándolas) y debajo los proyectos
            // sueltos. Un proyecto se arrastra dentro de su lista o encima de otra carpeta
            // (o de «Proyectos» para sacarlo); también se mueve desde su menú.
            let actions = div().flex().items_center().child(new_group).child(actions);
            let layout = self.configs.layout(&self.sidebar_ids());
            let mut folders = ReorderList::new("folders").gap(px(2.));
            for (id, members) in &layout.groups {
                if let Some(group) = self.configs.groups.iter().find(|g| g.id == *id) {
                    folders = folders.row_with(format!("group-{id}"), 0, |grab| self.group_m3(group, members, grab, window, cx).into_any_element());
                }
            }
            let (view, view_pos) = (cx.entity().downgrade(), cx.entity().downgrade());
            let group_names: Vec<SharedString> = layout.groups.iter().filter_map(|(id, _)| self.configs.groups.iter().find(|g| g.id == *id)).map(|g| g.name.clone().into()).collect();
            let folders = folders
                .on_reorder(move |event, _, cx| {
                    view.update(cx, |view, cx| view.reorder_groups(event, cx)).ok();
                })
                .on_drag_pos(move |pos, _, cx| {
                    let ghost = pos.and_then(|(row, at)| group_names.get(row).map(|name| (name.clone(), at)));
                    view_pos.update(cx, |view, cx| view.set_drag_ghost(ghost, cx)).ok();
                });
            let mut loose = self.project_list(0, None, &layout.loose, window, cx);
            if self.workspaces.list().is_empty() {
                loose = loose.item(hint(crate::i18n::t("pill.code.sidebar.addFolderHint")));
            }
            let loose_target = self.project_drop == Some(LOOSE_ZONE);
            let loose = div()
                .id("loose-zone")
                .rounded(px(12.))
                .when(loose_target, |el| el.bg(t().accent_soft.opacity(0.4)).shadow(drop_ring()))
                .on_hover(cx.listener(|view, on: &bool, _, cx| view.hover_zone_set(LOOSE_ZONE, *on, cx)))
                .child(loose);
            let head = section(crate::i18n::t("pill.code.sidebar.projects"), actions)
                .id("projects-head")
                .rounded(px(12.))
                .when(loose_target, |el| el.bg(t().accent_soft.opacity(0.4)).shadow(drop_ring()))
                .on_hover(cx.listener(|view, on: &bool, _, cx| view.hover_zone_set(HEADER_ZONE, *on, cx)));
            // Soltar un chat de una carpeta sobre «Chats» lo devuelve a la lista de chats.
            let chats_head = section(
                crate::i18n::t("pill.code.sidebar.chats"),
                IconButton::new("loose-new", "plus")
                    .size(px(32.))
                    .tooltip(crate::i18n::t("pill.code.sidebar.newLooseChat"))
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.new_loose_chat(window, cx))),
            )
            .drag_over::<super::split::ChatDrag>(|el, drag, _, _| if drag.workspace == LOOSE { el.bg(t().accent_soft.opacity(0.4)).shadow(drop_ring()) } else { el })
            .on_drop::<super::split::ChatDrag>(cx.listener(|view, drag: &super::split::ChatDrag, _, cx| view.drop_chat_in_group(None, drag, cx)));
            let chats = div()
                .on_drop::<super::split::ChatDrag>(cx.listener(|view, drag: &super::split::ChatDrag, _, cx| view.drop_chat_in_group(None, drag, cx)))
                .child(self.loose_chats(window, cx));
            scroll.child(head).child(folders).child(loose).child(chats_head).child(chats)
        };
        let (width, resize) = self.side_width(cx);
        // La barra entra deslizándose desde la izquierda con resorte (`m3-side`, `motion.css:444`).
        // La elegida (conversación, Historial) es una píldora que se desliza de una fila a otra,
        // como el indicador del riel de navegación de M3; se estira en el camino y se recoge al
        // llegar. Pinta solo mientras viaja (~0,5 s) y en esta sección.
        // Tonal neutro también en la lista: el acento competía con tus burbujas.
        let fill = gpui_m3::Theme::of(cx).secondary_container;
        Enter::new("side-enter")
            .from(-24., 0.)
            .apply(div(), window, cx)
            .relative()
            .w(px(width))
            .flex_none()
            .flex()
            .flex_col()
            .child(crate::glide::indicator_marked(self.side_glide(cx), crate::glide::Look { fill, radius: 15., edge: None }))
            .child(top)
            .child(nav)
            .child(self.with_shelf_float(&self.side_floats.list, "side-scroll-bar", scroll, cx).flex_1().min_h(px(0.)))
            .children(bottom.map(|shelves| self.with_shelf_float(&self.side_floats.dock, "side-shelves-bar", shelf_dock("side-shelves", shelves).track_scroll(self.side_floats.dock.scroll()), cx).flex_none()))
            .child(div().p(px(8.)).child(self.side_profile(cx)))
            .child(resize)
            .into_any_element()
    }

    /// Una lista con scroll de la barra con, encima, la cabecera pegada de la repisa abierta
    /// cuya cabecera quedó arriba, fuera de la vista. Un clic la pliega. Y su barra de scroll.
    fn with_shelf_float(&self, float: &super::shelf_float::ShelfFloat, bar_id: &'static str, list: gpui::Stateful<Div>, cx: &mut Context<Self>) -> Div {
        let folding = float.clone();
        let on_fold = cx.listener(move |view, _: &ClickEvent, _, cx| {
            let Some((key, snoozed)) = folding.fold() else { return };
            let set = if snoozed { &mut view.snoozed_open } else { &mut view.settled_open };
            set.remove(&key);
            cx.notify();
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .child(list)
            .child(float.check())
            .children(float.bar(on_fold, cx))
            .child(gpui_m3::Scrollbar::new(bar_id, float.scroll().clone()))
    }

    /// Las claves de las conversaciones que están en una vista dividida (la de ahora o una
    /// guardada): la barra las muestra juntas en su tarjeta.
    pub(super) fn grouped_keys(&self) -> Vec<String> {
        if !super::view::expressive() {
            return Vec::new();
        }
        self.split_groups().into_iter().flat_map(|group| group.keys).collect()
    }

    /// Las vistas divididas, arriba de las conversaciones: cada una es una tarjeta con sus
    /// conversaciones en el orden en que se ven. La de ahora lleva el borde del acento y la
    /// píldora de la barra en la enfocada; un clic en el título de una guardada la devuelve
    /// tal como estaba, y en una de sus conversaciones, con esa enfocada.
    fn split_groups_m3(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let groups = self.split_groups();
        if groups.is_empty() {
            return None;
        }
        let s = *gpui_m3::Theme::of(cx);
        let mut block = div().flex().flex_col().gap(px(6.)).child(section(crate::i18n::t("pill.code.split.groups"), div()));
        let mut index = 0;
        for group in groups {
            let id = group.id;
            let count = group.keys.len();
            let icon = gpui::svg().path("icons/columns-2.svg").size(px(16.)).flex_none().text_color(if group.current { s.primary } else { s.on_surface_variant });
            let mut head = NavItem::new(SharedString::from(format!("split-group-{id}")), crate::i18n::t("pill.code.split.group"))
                .leading(icon)
                .indicator(false)
                .dense(true)
                .muted(!group.current)
                .emphasized(group.current);
            if group.current {
                head = head.meta(count.to_string());
            } else {
                // Volver a la vista dividida; la «×» la deshace (las conversaciones quedan sueltas).
                head = head
                    .meta(count.to_string())
                    .trailing(
                        IconButton::new(SharedString::from(format!("split-group-x-{id}")), "x")
                            .size(px(24.))
                            .tooltip(crate::i18n::t("pill.code.split.ungroup"))
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                view.dissolve_group(id, cx);
                            })),
                    )
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.restore_group(id, None, window, cx)));
            }
            let head = div().id(SharedString::from(format!("split-group-head-{id}"))).when(!group.current, |el| el.tooltip(crate::hover::tip(crate::i18n::t("pill.code.split.restoreTip")))).child(head);
            let mut card = div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .p(px(3.))
                // Sin fondo: la píldora de la elegida se dibuja debajo de las filas (`side_glide`).
                // Concéntrica con las filas de adentro: su radio (12) más el margen de 3.
                .rounded(px(15.))
                .border_1()
                .border_color(if group.current { s.primary } else { s.outline_variant })
                .child(head);
            for key in &group.keys {
                let Some(chat) = self.chats.iter().find(|c| &c.key == key) else {
                    continue;
                };
                let info = chat.listed_session().and_then(|session| self.history.get(&chat.workspace)?.iter().find(|i| i.session_id == session));
                card = card.child(self.session_row(chat.workspace, info, Some(chat), index, false, RowEnter::Mount, window, cx));
                index += 1;
            }
            // Entra con el resorte espacial al formarse (o al guardarse por primera vez).
            block = block.child(Enter::new(SharedString::from(format!("split-group-in-{id}"))).from(-12., 0.).apply(card, window, cx));
        }
        Some(block)
    }

    /// Los espacios en el orden de la barra: favoritos primero y luego el que dejó el usuario.
    pub(super) fn sidebar_ids(&self) -> Vec<u64> {
        let ids: Vec<u64> = self.workspaces.list().iter().map(|w| w.id).collect();
        super::config::sidebar_order(&ids, &self.configs.favorites, &self.configs.order)
    }

    /// Los proyectos `ids` como una lista que se reordena arrastrando: los favoritos (grupo 0)
    /// se quedan con los favoritos. Solo el encabezado del proyecto lo mueve: sus
    /// conversaciones se arrastran al chat. `slot` es 0 para los sueltos y el id de la carpeta
    /// para los de una carpeta (cada lista lleva su propio id de elemento).
    fn project_list(&self, slot: u64, group: Option<u64>, ids: &[u64], window: &mut Window, cx: &mut Context<Self>) -> ReorderList {
        let mut projects = ReorderList::new(("projects", slot as usize)).gap(px(0.));
        let mut rows = Vec::new();
        let mut names: Vec<SharedString> = Vec::new();
        for id in ids {
            if let Some(workspace) = self.workspaces.get(*id) {
                names.push(workspace.name.clone().into());
                let favorite_group = usize::from(!self.configs.favorites.contains(id));
                projects = projects.row_with(format!("project-{id}"), favorite_group, |grab| self.project_m3(workspace.id, workspace.name.clone(), workspace.collapsed, grab, window, cx).into_any_element());
                rows.push(*id);
            }
        }
        let (view, view_pos, view_out, view_when) = (cx.entity().downgrade(), cx.entity().downgrade(), cx.entity().downgrade(), cx.entity().downgrade());
        let (rows_pos, rows_out) = (rows.clone(), rows);
        projects
            .on_reorder(move |event, _, cx| {
                view.update(cx, |view, cx| view.reorder_spaces(group, event, cx)).ok();
            })
            .on_drag_pos(move |pos, _, cx| {
                let dragged = pos.and_then(|(row, _)| rows_pos.get(row).copied());
                let ghost = pos.and_then(|(row, at)| names.get(row).map(|name| (name.clone(), at)));
                view_pos.update(cx, |view, cx| view.project_drag_over(dragged, ghost, cx)).ok();
            })
            // Soltar sobre otra zona (carpeta, sueltos, «Proyectos») gana sobre reordenar.
            .outside_when(move |cx| view_when.read_with(cx, |view, _| view.project_drop.is_some()).unwrap_or(false))
            .on_drop_outside(move |row, _, _, cx| {
                if let Some(id) = rows_out.get(row) {
                    view_out.update(cx, |view, cx| view.drop_project(*id, cx)).ok();
                }
            })
    }

    /// El cursor entró o salió de una zona donde se suelta un proyecto: una carpeta, los
    /// proyectos sueltos o el título «Proyectos» (estos dos sacan el proyecto de su carpeta).
    pub(super) fn hover_zone_set(&mut self, zone: u64, on: bool, cx: &mut Context<Self>) {
        if on {
            self.hover_zones.insert(zone);
        } else {
            self.hover_zones.remove(&zone);
        }
        self.refresh_project_drop(cx);
    }

    /// La zona donde caería el proyecto que se arrastra: la carpeta que tiene el cursor encima
    /// o, si no hay ninguna pero el cursor sigue en la barra, los sueltos. Es `None` si cae donde ya está.
    fn project_drop_target(&self) -> Option<u64> {
        let dragged = self.dragging_project?;
        let folder = self.configs.groups.iter().map(|g| g.id).find(|id| self.hover_zones.contains(id));
        let zone = match folder {
            Some(id) => id,
            None if self.hover_zones.is_empty() => return None,
            None => LOOSE_ZONE,
        };
        (zone != self.configs.group_of(dragged).unwrap_or(LOOSE_ZONE)).then_some(zone)
    }

    fn refresh_project_drop(&mut self, cx: &mut Context<Self>) {
        let target = self.project_drop_target();
        if self.project_drop != target {
            self.project_drop = target;
            cx.notify();
        }
    }

    /// Se arrastra un proyecto (`Some`) o se terminó de arrastrar (`None`): resalta la zona de
    /// abajo si no es la suya y, al terminar, recuerda dónde caía para `drop_project`.
    pub(super) fn project_drag_over(&mut self, dragged: Option<u64>, ghost: Option<(SharedString, Point<Pixels>)>, cx: &mut Context<Self>) {
        self.dragging_project = dragged;
        self.drag_ghost = ghost;
        cx.notify();
        if dragged.is_none() {
            self.last_project_drop = self.project_drop.take();
            cx.notify();
        } else {
            self.refresh_project_drop(cx);
        }
    }

    /// Se soltó un proyecto sobre otra zona: pasa a esa carpeta, o sale de la suya si cayó sobre
    /// los sueltos o «Proyectos».
    pub(super) fn drop_project(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(zone) = self.last_project_drop.take() {
            self.configs.move_to_group(id, (zone != LOOSE_ZONE).then_some(zone));
        }
        cx.notify();
    }

    pub(super) fn set_drag_ghost(&mut self, ghost: Option<(SharedString, Point<Pixels>)>, cx: &mut Context<Self>) {
        self.drag_ghost = ghost;
        cx.notify();
    }

    /// La tarjeta con el nombre de lo que se arrastra (un proyecto o una carpeta), pegada al
    /// cursor. No lleva zona de clic: no debe tapar lo que hay debajo.
    pub(super) fn drag_ghost_layer(&self) -> Option<AnyElement> {
        let (name, at) = self.drag_ghost.clone()?;
        let tokens = t();
        let chip = div()
            .max_w(px(240.))
            .px(px(14.))
            .py(px(8.))
            .rounded(px(16.))
            .bg(tokens.accent_soft)
            .text_color(tokens.on_accent_soft)
            .text_size(px(13.))
            .font_family(tokens.font)
            .shadow(super::view::float_shadow())
            .truncate()
            .child(name);
        Some(deferred(anchored().position(point(at.x + px(14.), at.y + px(10.))).anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(chip)).with_priority(3).into_any_element())
    }

    /// Una carpeta se soltó en otro lugar de la lista de carpetas: se guarda el orden.
    pub(super) fn reorder_groups(&mut self, event: ReorderEvent, cx: &mut Context<Self>) {
        let mut groups = self.configs.groups.clone();
        apply_reorder(&mut groups, event);
        self.configs.set_groups(groups);
        cx.notify();
    }

    /// Un proyecto se soltó en otro lugar de su lista (los sueltos o los de una carpeta): se
    /// guarda el orden en `code-claude.json` sin mover a los de las otras listas.
    pub(super) fn reorder_spaces(&mut self, group: Option<u64>, event: ReorderEvent, cx: &mut Context<Self>) {
        let all = self.sidebar_ids();
        let layout = self.configs.layout(&all);
        let old = match group {
            Some(id) => layout.groups.into_iter().find(|(g, _)| *g == id).map(|(_, members)| members).unwrap_or_default(),
            None => layout.loose,
        };
        let mut members = old.clone();
        apply_reorder(&mut members, event);
        self.configs.set_order(super::config::replace_in_slots(&all, &old, members));
        cx.notify();
    }

    /// Lo mismo para la barra plana de otros estilos, que muestra todos los proyectos en una
    /// sola lista sin carpetas.
    pub(super) fn reorder_all_spaces(&mut self, event: ReorderEvent, cx: &mut Context<Self>) {
        let mut order = self.sidebar_ids();
        apply_reorder(&mut order, event);
        self.configs.set_order(order);
        cx.notify();
    }

    /// El encabezado plegable de una carpeta con sus proyectos debajo. Plegada, avisa con un
    /// punto o el giro de la barra si algo adentro trabaja o te espera.
    fn group_m3(&self, group: &super::config::SpaceGroup, members: &[u64], grab: &GrabHandle, window: &mut Window, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let id = group.id;
        if self.renaming_group == Some(id) {
            return div().id(("group-rename", id as usize)).mt(px(2.)).child(self.space_rename_field.clone());
        }
        let tokens = t();
        let open = !group.collapsed;
        // Plegada, avisa si algo adentro (un proyecto o un chat suelto suyo) trabaja o te espera.
        let activity = if open {
            None
        } else {
            self.activity_mark(|chat| members.contains(&chat.workspace) || (chat.workspace == LOOSE && self.chat_folder(chat.listed_session()) == Some(id)))
        };
        let leading = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(gpui_m3::Icon::new(if open { "chevron-down" } else { "chevron-right" }).size(px(12.)).color(tokens.muted))
            .child(gpui_m3::Icon::new(if open { "folder-open" } else { "folder" }).size(px(15.)).color(tokens.muted));
        let count = div().flex_none().text_size(px(11.)).text_color(tokens.muted).child((members.len() + self.folder_chat_count(id)).to_string());
        // «⋯» al pasar el cursor: las mismas opciones del clic derecho, a la vista.
        let hover_group = SharedString::from(format!("group-head-{id}"));
        let more = IconButton::new(("group-more", id as usize), "more").size(px(22.)).tooltip(crate::i18n::t("pill.code.sidebar.moreTip")).on_click(cx.listener(
            move |view, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                view.open_group_menu(id, event.position(), window, cx);
            },
        ));
        let row = NavItem::new(("group", id as usize), group.name.clone())
            .group(hover_group.clone())
            .leading(leading)
            .trailing(div().flex().items_center().gap(px(4.)).children(activity).child(div().invisible().group_hover(hover_group, |el| el.visible()).child(more)).child(count))
            .focusable(false)
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_group(id, cx)));
        // Con Tab llega el foco a la fila y Enter o Espacio la pliegan, como en los proyectos.
        let focus_id = ElementId::from(("group-focus", id as usize));
        let (focus, handle, ring_visible) = use_focus(&focus_id, window, cx);
        let ring = focus_ring(&focus_id, ring_visible, Corners::all(px(17.)), window, cx);
        let head = focusable(div().id(focus_id).relative(), &focus, &handle)
            .on_key_down(row_keys(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_group(id, cx))))
            .children(ring)
            .on_mouse_down(MouseButton::Right, cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_group_menu(id, event.position, window, cx)))
            .child(row);
        // Soltar aquí un proyecto (arrastrado desde la lista) o un chat suelto lo mete en la carpeta.
        let target = self.project_drop == Some(id);
        let mut block = div()
            .id(("group-zone", id as usize))
            .mt(px(2.))
            .rounded(px(12.))
            .flex()
            .flex_col()
            .when(target, |el| el.bg(tokens.accent_soft.opacity(0.4)).shadow(drop_ring()))
            .drag_over::<super::split::ChatDrag>(move |el, drag, _, _| if drag.workspace == LOOSE { el.bg(t().accent_soft.opacity(0.4)).shadow(drop_ring()) } else { el })
            .on_drop::<super::split::ChatDrag>(cx.listener(move |view, drag: &super::split::ChatDrag, _, cx| view.drop_chat_in_group(Some(id), drag, cx)))
            .on_hover(cx.listener(move |view, on: &bool, _, cx| view.hover_zone_set(id, *on, cx)))
            .child(grab.wrap(head));
        if open {
            let chats = self.folder_chats(id, window, cx);
            let mut body = div().flex().flex_col();
            if members.is_empty() && chats.is_none() {
                body = body.child(hint(crate::i18n::t("pill.code.sidebar.groupEmpty")));
            }
            if !members.is_empty() {
                body = body.child(self.project_list(id, Some(id), members, window, cx));
            }
            body = body.children(chats);
            block = block.child(body.ml(px(13.)).pl(px(8.)).border_l_1().border_color(tokens.border));
        }
        block
    }

    /// El aviso de un encabezado plegado: el giro de «trabajando» como en las filas de chat, o
    /// un punto si algo adentro te espera (un permiso o una pregunta). `inside` dice qué chats
    /// cuentan.
    fn activity_mark(&self, inside: impl Fn(&super::Chat) -> bool) -> Option<AnyElement> {
        let (mut working, mut calls_you) = (false, false);
        for chat in self.chats.iter().filter(|chat| inside(chat)) {
            working |= self.still_working(chat);
            calls_you |= matches!(chat.row_state(), RowState::NeedsYou | RowState::Asking);
        }
        if calls_you {
            Some(div().flex_none().size(px(8.)).rounded_full().bg(t().attention).into_any_element())
        } else if working {
            Some(div().flex_none().child(super::spinners::slot(16.)).into_any_element())
        } else {
            None
        }
    }

    /// En qué carpeta de la barra está el chat suelto con esa sesión, si está en una.
    fn chat_folder(&self, session: Option<&str>) -> Option<u64> {
        session.and_then(|session| self.configs.group_of_session(session))
    }

    /// Los chats sueltos (abiertos y guardados) de una carpeta (`Some`) o los que no están en
    /// ninguna (`None`).
    fn folder_convs(&self, folder: Option<u64>) -> (Vec<&super::Chat>, Vec<(u64, &SessionInfo)>) {
        let live = self
            .chats
            .iter()
            .filter(|c| c.workspace == LOOSE && self.unlisted(c) && self.chat_folder(c.folder_session()) == folder)
            .collect();
        let sessions = self.visible_sessions(LOOSE).into_iter().filter(|info| self.chat_folder(Some(&info.session_id)) == folder).map(|info| (LOOSE, info)).collect();
        (live, sessions)
    }

    /// Los chats de una carpeta, para su contador.
    fn folder_chat_count(&self, id: u64) -> usize {
        let superseded = self.superseded_sessions();
        self.history
            .get(&LOOSE)
            .into_iter()
            .flatten()
            .filter(|info| !superseded.contains(&info.session_id) && self.chat_folder(Some(&info.session_id)) == Some(id))
            .count()
    }

    /// Los chats sueltos de una carpeta, con las mismas secciones que «Chats» (Fijadas,
    /// Trabajando, Activas, Hechas y Pospuestas) y sin tope.
    fn folder_chats(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let (live, sessions) = self.folder_convs(Some(id));
        let snoozed = self.snoozed_chats(Some(id));
        if live.is_empty() && sessions.is_empty() && snoozed.is_empty() {
            return None;
        }
        let list = div().flex().flex_col().gap(px(1.));
        let (list, _, settled) = self.grouped_convs(list, live, sessions, usize::MAX, false, window, cx);
        let list = self.shelf(list, GROUP_SHELF + id, settled, false, false, window, cx);
        Some(self.shelf(list, GROUP_SHELF + id, snoozed, true, false, window, cx))
    }

    /// Las pospuestas entre los chats sueltos de una carpeta (o de ninguna), para su repisa.
    fn snoozed_chats(&self, folder: Option<u64>) -> Vec<Conv<'_>> {
        self.snoozed_convs(Some(LOOSE)).into_iter().filter(|(_, info, _)| self.chat_folder(info.map(|i| i.session_id.as_str())) == folder).collect()
    }

    /// Se soltó un chat sobre una carpeta (`Some`) o sobre «Chats» (`None`). Solo los chats
    /// sueltos se mueven: los de un proyecto pertenecen a él.
    pub(super) fn drop_chat_in_group(&mut self, group: Option<u64>, drag: &super::split::ChatDrag, cx: &mut Context<Self>) {
        self.dragging_chat = false;
        self.side_drop = None;
        let session = drag
            .session
            .as_ref()
            .map(|info| info.session_id.clone())
            .or_else(|| drag.key.as_ref().and_then(|key| self.chats.iter().find(|c| &c.key == key)).and_then(|c| c.listed_session().map(str::to_string)));
        if let Some(session) = session.filter(|_| drag.workspace == LOOSE) {
            self.configs.move_session_to_group(&session, group);
        }
        cx.notify();
    }

    pub(super) fn toggle_group(&mut self, id: u64, cx: &mut Context<Self>) {
        self.configs.toggle_group(id);
        cx.notify();
    }

    /// Crea una carpeta (con `with` adentro, si se pide) y deja su nombre listo para escribir.
    pub(super) fn new_group(&mut self, with: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.configs.create_group(crate::i18n::t("pill.code.sidebar.newGroupName"));
        if let Some(workspace) = with {
            self.configs.move_to_group(workspace, Some(id));
        }
        self.start_group_rename(id, window, cx);
    }

    fn start_group_rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.configs.groups.iter().find(|g| g.id == id).map(|g| g.name.clone()) else {
            return;
        };
        self.renaming_space = None;
        self.renaming_group = Some(id);
        self.space_rename_had_focus = false;
        self.space_rename_field.update(cx, |field, cx| field.set_text(name, cx));
        self.space_rename_field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    /// Pliega o despliega un espacio; al abrirlo carga sus conversaciones si faltan.
    pub(super) fn toggle_project(&mut self, id: u64, cx: &mut Context<Self>) {
        self.workspaces.toggle(id);
        if self.workspaces.get(id).is_some_and(|w| !w.collapsed) && !self.history.contains_key(&id) {
            self.load_history_for(id, cx);
        }
        cx.notify();
    }

    fn project_m3(&self, id: u64, name: String, collapsed: bool, grab: &GrabHandle, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let active = self.workspaces.active_id() == Some(id);
        let in_list = self.active_chat().is_some_and(|c| c.workspace == id);
        let group = SharedString::from(format!("project-{id}"));
        let new_here = IconButton::new(("project-new", id as usize), "plus").size(px(22.)).tooltip(crate::i18n::t("pill.code.sidebar.newConversation")).on_click(cx.listener(
            move |view, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                view.page = super::Page::Chat;
                view.new_chat(id, window, cx);
            },
        ));
        let more_here = IconButton::new(("project-more", id as usize), "more").size(px(22.)).tooltip(crate::i18n::t("pill.code.sidebar.moreTip")).on_click(cx.listener(
            move |view, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                view.open_space_menu(id, event.position(), window, cx);
            },
        ));
        if self.renaming_space == Some(id) {
            return div().mt(px(2.)).child(self.space_rename_field.clone());
        }
        let favorite = self.configs.favorites.contains(&id);
        let toggle_favorite = cx.listener(move |view, _: &bool, _, cx| {
            view.configs.toggle_favorite(id);
            cx.notify();
        });
        let star = FavStar::new(("project-fav", id as usize), favorite)
            .hover_group(group.clone())
            .on_toggle(move |on, window, cx| toggle_favorite(&on, window, cx));
        // El avatar gira 40° con el cursor sobre toda la fila, no solo sobre él (`motion.css:770`).
        let row_hover = window.use_keyed_state(ElementId::from(("project-hover", id as usize)), cx, |_, _| false);
        let hovered = *row_hover.read(cx);
        // Plegado, avisa si un chat suyo trabaja o te espera (abierto se ve en sus filas).
        let activity = if collapsed { self.activity_mark(|chat| chat.workspace == id) } else { None };
        let row = NavItem::new(("project", id as usize), name.clone())
            .group(group.clone())
            .leading(Avatar::new(name).size(px(22.)).hover_spin(("project-spin", id as usize)).hovered(hovered))
            .selected(active && self.page == super::Page::Chat && !in_list && collapsed)
            .trailing(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .children(activity)
                    .child(star)
                    .child(div().invisible().group_hover(group, |el| el.visible()).flex().items_center().gap(px(2.)).child(new_here).child(more_here)),
            )
            .focusable(false)
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_project(id, cx)));
        // Con Tab llega el foco a la fila y Enter o Espacio la pliegan (`Sidebar.tsx:207`).
        // El contenedor es la parada de foco; el NavItem va con focusable(false).
        let focus_id = ElementId::from(("project-focus", id as usize));
        let (focus, handle, ring_visible) = use_focus(&focus_id, window, cx);
        let ring = focus_ring(&focus_id, ring_visible, Corners::all(px(17.)), window, cx);
        let row = focusable(div().id(focus_id).relative(), &focus, &handle)
            .on_hover(move |on, _, cx| {
                row_hover.update(cx, |hovered, cx| {
                    if *hovered != *on {
                        *hovered = *on;
                        cx.notify();
                    }
                })
            })
            .on_key_down(row_keys(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_project(id, cx))))
            .children(ring)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_space_menu(id, event.position, window, cx)),
            )
            .child(row);
        // Solo el encabezado levanta el proyecto al arrastrar: sus conversaciones se arrastran al chat.
        let mut block = div().mt(px(2.)).flex().flex_col().child(grab.wrap(row));
        if !collapsed {
            block = block.child(self.project_convs(id, window, cx));
        }
        block
    }

    /// Los chats sueltos (sin proyecto), al final de la barra: los cinco
    /// últimos y «Ver todos (n)», como en la referencia.
    pub(super) fn loose_chats(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let list = div().flex().flex_col().gap(px(1.)).pb(px(4.));
        let (live, sessions) = self.folder_convs(None);
        let total = live.len() + sessions.len();
        if total == 0 {
            return list.child(hint(crate::i18n::t("pill.code.sidebar.looseHint")));
        }
        let limit = if self.loose_all { usize::MAX } else { LOOSE_SHOWN };
        let (mut list, active, settled) = self.grouped_convs(list, live, sessions, limit, false, window, cx);
        if active > LOOSE_SHOWN {
            let label = if self.loose_all { crate::i18n::t("pill.code.sidebar.seeLess").to_string() } else { tf("pill.code.sidebar.seeAll", &[("total", &active)]) };
            let toggle = cx.listener(|view, _: &ClickEvent, _, cx| {
                view.loose_all = !view.loose_all;
                cx.notify();
            });
            list = list.child(if super::view::expressive() {
                let toggle = std::rc::Rc::new(toggle);
                let key_toggle = toggle.clone();
                let item = NavItem::new("loose-all", label).dense(true).muted(true).focusable(false).on_click(move |e, w, cx| toggle(e, w, cx));
                keyboard_row(div().id("loose-all-focus"), "loose-all-focus", 17., move |e, w, cx| key_toggle(e, w, cx), window, cx).child(item).into_any_element()
            } else {
                super::view::flat_more("loose-all", label, toggle)
            });
        }
        let list = self.shelf(list, LOOSE, settled, false, false, window, cx);
        self.shelf(list, LOOSE, self.snoozed_chats(None), true, false, window, cx)
    }

    /// La barra sin carpetas: las conversaciones de todos los proyectos (y los chats sueltos)
    /// en una sola lista, las más recientes primero y cada una con su proyecto arriba. Fijadas,
    /// Trabajando, Activas y Hechas funcionan igual que dentro de cada proyecto.
    /// Devuelve la lista y, aparte, las repisas «Hechas» y «Pospuestas», que van al pie de la
    /// barra, sobre el perfil, para que no queden pegadas a las activas.
    pub(super) fn conversation_list(&self, window: &mut Window, cx: &mut Context<Self>) -> (Div, Option<Div>) {
        let list = div().flex().flex_col().gap(px(1.)).pb(px(4.));
        let shelves = div().flex().flex_col().gap(px(1.));
        let live: Vec<&super::Chat> = self.chats.iter().filter(|c| self.unlisted(c)).collect();
        let sessions = self.scoped_sessions(None);
        let total = live.len() + sessions.len();
        match list_show(total, !self.history.is_empty()) {
            ListShow::Rows => {}
            ListShow::Loading => return (list.child(loading_hint()), None),
            // La barra entera vacía: el estado vacío de M3, chico (es una columna angosta).
            ListShow::Empty if super::view::expressive() => {
                let empty = EmptyState::new("side-empty").shape(ShapeName::Cookie9).size(px(56.)).icon("chat").title(crate::i18n::t("pill.code.sidebar.noConversations"));
                return (list.child(empty), None);
            }
            ListShow::Empty => return (list.child(hint(crate::i18n::t("pill.code.sidebar.noConversations"))), None),
        }
        let (mut list, active, settled) = self.grouped_convs(list, live, sessions, LIST_SHOWN, true, window, cx);
        if active > LIST_SHOWN {
            let all = cx.listener(|view, _: &ClickEvent, _, cx| {
                view.page = super::Page::History;
                cx.notify();
            });
            let label = tf("pill.code.sidebar.seeAllChats", &[("total", &total)]);
            list = list.child(if super::view::expressive() {
                let all = std::rc::Rc::new(all);
                let key_all = all.clone();
                let item = NavItem::new("list-all", label).dense(true).muted(true).focusable(false).on_click(move |e, w, cx| all(e, w, cx));
                keyboard_row(div().id("list-all-focus"), "list-all-focus", 17., move |e, w, cx| key_all(e, w, cx), window, cx).child(item).into_any_element()
            } else {
                super::view::flat_more("list-all", label, all)
            });
        }
        let snoozed = self.snoozed_convs(None);
        if settled.is_empty() && snoozed.is_empty() {
            return (list, None);
        }
        let shelves = self.shelf(shelves, ALL_KEY, settled, false, true, window, cx);
        (list, Some(self.shelf(shelves, ALL_KEY, snoozed, true, true, window, cx)))
    }

    /// Las conversaciones guardadas que se ven en la barra: las de un proyecto (`Some`) o las de
    /// todos, con los chats sueltos, de la más reciente a la más antigua (`None`).
    fn scoped_sessions(&self, scope: Option<u64>) -> Vec<(u64, &SessionInfo)> {
        match scope {
            Some(workspace) => self.visible_sessions(workspace).into_iter().map(|info| (workspace, info)).collect(),
            None => {
                let superseded = self.superseded_sessions();
                let mut all: Vec<(u64, &SessionInfo)> = self
                    .workspaces
                    .list()
                    .iter()
                    .map(|w| w.id)
                    .chain(std::iter::once(LOOSE))
                    .flat_map(|id| self.visible_sessions_in(id, &superseded).into_iter().map(move |info| (id, info)))
                    .collect();
                all.sort_by(|a, b| seconds(b.1.modified).total_cmp(&seconds(a.1.modified)));
                dedupe_sessions(all, |session| self.chats.iter().find(|c| c.listed_session() == Some(session)).map(|c| c.workspace))
            }
        }
    }

    /// Las pospuestas (salvo la que está abierta), para su repisa.
    fn snoozed_convs(&self, scope: Option<u64>) -> Vec<Conv<'_>> {
        let superseded = self.superseded_sessions();
        let spaces: Vec<u64> = match scope {
            Some(workspace) => vec![workspace],
            None => self.workspaces.list().iter().map(|w| w.id).chain(std::iter::once(LOOSE)).collect(),
        };
        let mut out: Vec<Conv<'_>> = spaces
            .into_iter()
            .flat_map(|workspace| self.history.get(&workspace).into_iter().flatten().map(move |info| (workspace, info)))
            .filter(|(_, info)| !superseded.contains(&info.session_id) && self.is_snoozed(&info.session_id))
            .filter_map(|(workspace, info)| {
                let chat = self.chats.iter().find(|c| c.listed_session() == Some(info.session_id.as_str()));
                // La abierta sigue a la vista entre las demás: no va a la repisa.
                let open = chat.is_some_and(|c| self.active.as_deref() == Some(c.key.as_str()));
                (!open).then_some((workspace, Some(info), chat))
            })
            .collect();
        out.sort_by(|a, b| seconds(b.1.and_then(|i| i.modified)).total_cmp(&seconds(a.1.and_then(|i| i.modified))));
        out
    }

    /// El grupo de la barra en que cae una conversación guardada.
    fn bucket_for(&self, workspace: u64, session: &str) -> Option<Bucket> {
        let info = self.history.get(&workspace)?.iter().find(|i| i.session_id == session)?;
        Some(self.bucket_of_session(info))
    }

    /// Va con las que trabajan: tiene turno, o lo terminó y espera a sus subagentes o a algo
    /// en segundo plano.
    fn still_working(&self, chat: &super::Chat) -> bool {
        chat.in_working_group() || (!chat.busy && chat.pending(&self.chats).any())
    }

    fn bucket_of_session(&self, info: &SessionInfo) -> Bucket {
        let chat = self.chats.iter().find(|c| c.listed_session() == Some(info.session_id.as_str()));
        let working = chat.is_some_and(|c| self.still_working(c));
        bucket_of(self.is_bookmarked(&info.session_id), working, self.is_settled(&info.session_id))
    }

    /// Los ids de un grupo (Fijadas o Activas) en el orden en que se ven, para moverlos.
    fn group_sequence(&self, scope: Option<u64>, bucket: Bucket) -> Vec<String> {
        let list = if bucket == Bucket::Pinned { self.marks.pinned() } else { self.marks.order() };
        let mut ids: Vec<&SessionInfo> = self.scoped_sessions(scope).into_iter().map(|(_, info)| info).filter(|info| self.bucket_of_session(info) == bucket).collect();
        ids.sort_by_key(|info| list.iter().position(|s| *s == info.session_id).map_or(0, |at| at + 1));
        ids.into_iter().map(|info| info.session_id.clone()).collect()
    }

    /// ¿Puede esta conversación subir (`-1`) o bajar (`1`) dentro de su grupo?
    fn can_move(&self, workspace: u64, session: &str, scope: Option<u64>, delta: i32) -> bool {
        match self.bucket_for(workspace, session) {
            Some(bucket @ (Bucket::Pinned | Bucket::Active)) => super::marks::moved_ids(&self.group_sequence(scope, bucket), session, delta).is_some(),
            _ => false,
        }
    }

    /// Sube o baja una conversación dentro de su grupo (Fijadas o Activas) y guarda el orden.
    pub(super) fn move_session(&mut self, workspace: u64, session: &str, scope: Option<u64>, delta: i32, cx: &mut Context<Self>) {
        let Some(bucket) = self.bucket_for(workspace, session) else {
            return;
        };
        let Some(next) = super::marks::moved_ids(&self.group_sequence(scope, bucket), session, delta) else {
            return;
        };
        match bucket {
            Bucket::Pinned => self.marks.set_pinned_order(&next),
            Bucket::Active => self.marks.set_active_order(&next),
            _ => return,
        }
        cx.notify();
    }

    /// Se soltó una conversación sobre la fila `target`: queda antes o después de ella según la
    /// mitad donde se soltó, y pasa a su grupo (Fijadas o Activas) si venía de otro. Sobre una
    /// «hecha», la marca como hecha. En la barra con carpetas solo cuenta dentro del mismo proyecto.
    fn drop_on_row(&mut self, drag: &super::split::ChatDrag, target: &str, target_workspace: u64, cx: &mut Context<Self>) {
        let before = self.side_drop.take().filter(|(row, _)| row == target).map_or(true, |(_, before)| before);
        self.dragging_chat = false;
        let Some(dragged) = drag.session.as_ref().map(|s| s.session_id.clone()) else {
            cx.notify();
            return;
        };
        // Un chat suelto soltado sobre la fila de otro queda en la carpeta de esa fila (o fuera de toda carpeta).
        if drag.workspace == LOOSE && target_workspace == LOOSE {
            let folder = self.chat_folder(Some(target));
            if self.chat_folder(Some(&dragged)) != folder {
                self.configs.move_session_to_group(&dragged, folder);
            }
        }
        let scope = if self.configs.sidebar_list { None } else { Some(target_workspace) };
        if dragged == target || scope.is_some_and(|workspace| workspace != drag.workspace) {
            cx.notify();
            return;
        }
        match self.bucket_for(target_workspace, target) {
            Some(Bucket::Pinned) => {
                if !self.marks.is_bookmarked(&dragged) {
                    self.marks.toggle_bookmark(&dragged);
                }
                self.place(scope, Bucket::Pinned, &dragged, target, before);
            }
            Some(Bucket::Active) => {
                if self.marks.is_bookmarked(&dragged) {
                    self.marks.toggle_bookmark(&dragged);
                }
                self.marks.unsettle(&dragged);
                self.place(scope, Bucket::Active, &dragged, target, before);
            }
            Some(Bucket::Settled) => self.marks.settle(&dragged),
            _ => {}
        }
        cx.notify();
    }

    /// Deja `dragged` junto a `target` dentro del grupo `bucket` y guarda el orden.
    fn place(&mut self, scope: Option<u64>, bucket: Bucket, dragged: &str, target: &str, before: bool) {
        let mut sequence = self.group_sequence(scope, bucket);
        sequence.retain(|id| id != dragged);
        let Some(at) = sequence.iter().position(|id| id == target) else {
            return;
        };
        sequence.insert(if before { at } else { at + 1 }, dragged.to_string());
        match bucket {
            Bucket::Pinned => self.marks.set_pinned_order(&sequence),
            Bucket::Active => self.marks.set_active_order(&sequence),
            _ => {}
        }
    }

    /// Se soltó una conversación sobre la repisa «Hechas»: queda hecha.
    fn drop_settle(&mut self, drag: &super::split::ChatDrag, cx: &mut Context<Self>) {
        self.dragging_chat = false;
        self.side_drop = None;
        if let Some(session) = drag.session.as_ref() {
            self.settle_session(&session.session_id, cx);
        } else {
            cx.notify();
        }
    }

    /// Se soltó una conversación sobre el título «Fijadas»: queda fijada, arriba de todas.
    fn drop_pin_top(&mut self, drag: &super::split::ChatDrag, cx: &mut Context<Self>) {
        self.dragging_chat = false;
        self.side_drop = None;
        if let Some(session) = drag.session.as_ref() {
            let id = session.session_id.clone();
            if !self.marks.is_bookmarked(&id) {
                self.marks.toggle_bookmark(&id);
            }
            let scope = if self.configs.sidebar_list { None } else { Some(drag.workspace) };
            let mut sequence = self.group_sequence(scope, Bucket::Pinned);
            sequence.retain(|other| *other != id);
            sequence.insert(0, id);
            self.marks.set_pinned_order(&sequence);
        }
        cx.notify();
    }

    /// El título de un grupo que también acepta soltar encima («Fijadas»).
    fn pin_zone(&self, text: &'static str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("pin-zone")
            .on_drop::<super::split::ChatDrag>(cx.listener(|view, drag: &super::split::ChatDrag, _, cx| view.drop_pin_top(drag, cx)))
            .child(group_label(text))
            .into_any_element()
    }

    /// Abre una conversación en un panel a la derecha del que está enfocado.
    pub(super) fn open_beside(&mut self, target: &SessionRef, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.chats.iter().find(|c| c.listed_session() == Some(target.session_id.as_str())).map(|c| c.key.clone());
        let info = SessionInfo { session_id: target.session_id.clone(), title: target.title.clone(), modified: None, branch: None, agent: None };
        let drag = super::split::ChatDrag { key, session: Some(info), workspace: target.workspace, title: target.title.clone().into() };
        let pane = self.panes.focused;
        self.drop_chat(&drag, pane, super::split::Zone::Right, window, cx);
    }

    /// Copia el id de la sesión al portapapeles.
    pub(super) fn copy_session_id(&mut self, session: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(session.to_string()));
        self.show_toast(crate::i18n::t("pill.code.sidebar.copiedId"), cx);
    }

    /// Cuánto falta para que vuelva una conversación pospuesta, si lo está.
    fn wake_label(&self, info: Option<&SessionInfo>) -> Option<String> {
        let until = self.marks.snoozed_until(&info?.session_id)?;
        let left = until.saturating_sub(super::marks::now_secs());
        (left > 0).then(|| tf("pill.code.sidebar.snoozedBack", &[("t", &super::marks::duration_label(left))]))
    }

    /// El nombre del proyecto de una conversación, para la barra sin carpetas.
    fn project_name(&self, workspace: u64) -> String {
        if workspace == LOOSE {
            return crate::i18n::t("pill.code.sidebar.noProject").to_string();
        }
        self.workspaces.get(workspace).map(|w| w.name.clone()).unwrap_or_default()
    }

    /// Cambia la barra entre carpetas por proyecto y una sola lista de conversaciones.
    pub(super) fn toggle_sidebar_list(&mut self, cx: &mut Context<Self>) {
        self.configs.set_sidebar_list(!self.configs.sidebar_list);
        if self.configs.sidebar_list {
            // La lista junta las de todos los proyectos, estén abiertos o no.
            self.load_history(cx);
        }
        cx.notify();
    }

    /// Las conversaciones guardadas de un espacio que se ven en la barra: las pospuestas se
    /// esconden (siguen en el Historial), salvo la que está abierta.
    /// Una conversación abierta que el historial todavía no lista: la nueva sin sesión y la
    /// que ya recibió su sesión pero espera a que el historial se recargue (al terminar el
    /// turno). Sin esto, desaparecía de la barra durante todo el primer turno.
    fn unlisted(&self, chat: &super::Chat) -> bool {
        if chat.items.is_empty() {
            return false;
        }
        match chat.listed_session() {
            None => true,
            Some(id) => chat.live && !self.history.values().flatten().any(|info| info.session_id == id),
        }
    }

    fn session_in_history(&self, session: &str) -> bool {
        self.history.values().flatten().any(|info| info.session_id == session)
    }

    fn is_known_session(&self, session: &str) -> bool {
        self.chats.iter().any(|c| c.listed_session() == Some(session)) || self.session_in_history(session)
    }

    fn is_shown_session(&self, session: &str) -> bool {
        self.chats.iter().any(|c| {
            c.listed_session() == Some(session)
                && (self.active.as_deref() == Some(c.key.as_str()) || self.panes.pane_of(c.key.clone()).is_some())
        })
    }

    pub(super) fn superseded_sessions(&self) -> std::collections::HashSet<String> {
        let mut out = super::transfer::superseded_with(|next| self.is_known_session(next));
        out.extend(live_superseded(&self.chats, |chat| {
            self.unlisted(chat) || chat.listed_session().is_some_and(|id| self.session_in_history(id))
        }));
        out
    }

    fn visible_sessions_in(&self, workspace: u64, superseded: &std::collections::HashSet<String>) -> Vec<&SessionInfo> {
        self.history
            .get(&workspace)
            .into_iter()
            .flatten()
            .filter(|info| {
                let active = self.is_shown_session(&info.session_id);
                (!superseded.contains(&info.session_id) || active) && (!self.is_snoozed(&info.session_id) || active)
            })
            .collect()
    }

    fn visible_sessions(&self, workspace: u64) -> Vec<&SessionInfo> {
        let superseded = self.superseded_sessions();
        self.visible_sessions_in(workspace, &superseded)
    }

    /// Reparte las conversaciones de un espacio en la barra: Fijadas arriba, Trabajando (el
    /// agente está respondiendo; si pide un permiso o una respuesta vuelve a Activas, que es
    /// donde se nota), y Activas, con tope `limit`. Devuelve la lista, cuántas Activas hay y
    /// las Hechas, que van aparte (`settled_shelf`).
    /// Con `listed`, cada fila lleva su proyecto arriba (la barra sin carpetas).
    #[allow(clippy::too_many_arguments)]
    fn grouped_convs<'a>(&'a self, mut list: Div, live: Vec<&'a super::Chat>, sessions: Vec<(u64, &'a SessionInfo)>, limit: usize, listed: bool, window: &mut Window, cx: &mut Context<Self>) -> (Div, usize, Vec<Conv<'a>>) {
        let working = |chat: Option<&super::Chat>| chat.is_some_and(|c| self.still_working(c));
        // Las de una vista dividida van juntas en su tarjeta (`split_groups_m3`), no aquí.
        let grouped = self.grouped_keys();
        let in_group = |chat: Option<&super::Chat>| chat.is_some_and(|c| grouped.contains(&c.key));
        let mut groups: [Vec<Conv<'a>>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for chat in live {
            if in_group(Some(chat)) {
                continue;
            }
            let pinned = chat.listed_session().or_else(|| chat.last_transfer_prev()).is_some_and(|s| self.is_bookmarked(s));
            groups[bucket_of(pinned, working(Some(chat)), false) as usize].push((chat.workspace, None, Some(chat)));
        }
        for (workspace, info) in sessions {
            let chat = self.chats.iter().find(|c| c.listed_session() == Some(info.session_id.as_str()));
            if in_group(chat) {
                continue;
            }
            let bucket = bucket_of(self.is_bookmarked(&info.session_id), working(chat), self.is_settled(&info.session_id));
            groups[bucket as usize].push((workspace, Some(info), chat));
        }
        let [pinned, running, active, settled] = groups;
        // Las fijadas y las activas siguen el orden del usuario (lo nuevo va arriba); las que
        // esperan una respuesta suben al tope de las activas.
        let pinned = arrange(pinned, self.marks.pinned());
        let mut active = arrange(active, self.marks.order());
        active.sort_by_key(|(_, _, chat)| !chat.is_some_and(|c| !c.permissions.is_empty()));
        // Los subagentes se ven dentro de su conversación, no en la barra.
        let mut groups = [pinned, running, active, settled];
        let known = |session: &str| self.chats.iter().any(|c| c.listed_session() == Some(session)) || self.history.values().flatten().any(|i| i.session_id == session);
        hide_subagents(
            &mut groups,
            |parent| self.chats.iter().any(|c| c.key == parent),
            |session| self.marks.subagent_parent(session).is_some_and(known),
        );
        let [pinned, running, active, settled] = groups;
        debug_assert_eq!([Bucket::Pinned, Bucket::Working, Bucket::Active, Bucket::Settled].map(|b| b as usize), [0, 1, 2, 3]);
        let mut shown = 0;
        // Con grupos por encima, las Activas también llevan su título.
        let titled = !pinned.is_empty() || !running.is_empty();
        if !pinned.is_empty() {
            list = list.child(self.pin_zone(crate::i18n::t("pill.code.sidebar.pinned"), cx));
        } else if listed && self.dragging_chat {
            // Sin fijadas aún, mientras se arrastra aparece dónde soltar para fijar.
            list = list.child(self.pin_zone(crate::i18n::t("pill.code.sidebar.dropToPin"), cx));
        }
        for (workspace, info, chat) in pinned {
            list = list.child(self.session_row(workspace, info, chat, shown, listed, RowEnter::Mount, window, cx));
            shown += 1;
        }
        if !running.is_empty() {
            list = list.child(group_label(crate::i18n::t("pill.code.sidebar.working")));
        }
        for (workspace, info, chat) in running {
            list = list.child(self.session_row(workspace, info, chat, shown, listed, RowEnter::Mount, window, cx));
            shown += 1;
        }
        let active_count = active.len();
        if titled && active_count > 0 {
            list = list.child(group_label(crate::i18n::t("pill.code.sidebar.active")));
        }
        for (workspace, info, chat) in active.into_iter().take(limit) {
            list = list.child(self.session_row(workspace, info, chat, shown, listed, RowEnter::Mount, window, cx));
            shown += 1;
        }
        (list, active_count, settled)
    }

    /// Una repisa plegada al final de un espacio («Hechas (n)» o «Pospuestas (n)»): al abrirla
    /// muestra sus filas. `key` dice de qué espacio es (o `ALL_KEY` en la barra sin carpetas).
    #[allow(clippy::too_many_arguments)]
    fn shelf(&self, list: Div, key: u64, items: Vec<Conv<'_>>, snoozed: bool, listed: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if items.is_empty() {
            return list;
        }
        let open = if snoozed { self.snoozed_open.contains(&key) } else { self.settled_open.contains(&key) };
        let (shelf_label, hide_label) = if snoozed { ("pill.code.sidebar.snoozedShelf", "pill.code.sidebar.snoozedHide") } else { ("pill.code.sidebar.settledShelf", "pill.code.sidebar.settledHide") };
        // Siempre «Hechas (n)»: abierta o cerrada lo dice el chevrón, no otro texto.
        let label = tf(shelf_label, &[("n", &items.len())]);
        let toggle = cx.listener(move |view, _: &ClickEvent, _, cx| {
            let set = if snoozed { &mut view.snoozed_open } else { &mut view.settled_open };
            if !set.remove(&key) {
                set.insert(key);
                view.shelf_views.insert((key, snoozed), ShelfView::opened());
            }
            cx.notify();
        });
        let id = SharedString::from(format!("shelf-{}-{key}", u8::from(snoozed)));
        let header = if super::view::expressive() {
            // El chevrón dice que se abre (antes «Hechas (35)» parecía un texto suelto).
            let ink = gpui_m3::Theme::of(cx).on_surface_variant;
            // Gira con resorte al abrir o cerrar la repisa.
            let turn = gpui_m3::motion::animate_f32(
                gpui_m3::motion::key(&gpui::ElementId::from(id.clone()), "chevron"),
                gpui_m3::Spring::SPATIAL_FAST,
                if open { std::f32::consts::PI } else { 0. },
                window,
                cx,
            );
            let chevron = gpui_m3::Icon::new("chevron-down").size(px(14.)).color(ink).rotate(turn);
            let toggle = std::rc::Rc::new(toggle);
            let key_toggle = toggle.clone();
            // Como los títulos de grupo («Activas», «Trabajando»): la misma letra chica y tenue,
            // sin fondo tonal; el chevrón dice que se abre.
            let item = div()
                .id(id.clone())
                .h(px(30.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(15.))
                .cursor_pointer()
                .hover(|el| el.bg(t().hover))
                .type_style(type_scale::LABEL_SMALL)
                .text_color(t().muted)
                .child(label)
                .child(chevron)
                .on_click(move |e, w, cx| toggle(e, w, cx));
            let focus_id = SharedString::from(format!("{id}-focus"));
            keyboard_row(div().id(focus_id.clone()), focus_id, 17., move |e, w, cx| key_toggle(e, w, cx), window, cx).child(item).into_any_element()
        } else {
            super::view::flat_more(id.clone(), label, toggle)
        };
        // La cabecera y sus filas van juntas: abierta, la caja se anota para la cabecera
        // pegada (`shelf_float.rs`). El mismo espacio entre filas que la lista.
        // Soltar una conversación sobre «Hechas» la marca como hecha.
        let mut block = div().flex().flex_col().gap(px(1.)).child(if snoozed {
            header
        } else {
            div()
                .id(SharedString::from(format!("{id}-drop")))
                .on_drop::<super::split::ChatDrag>(cx.listener(|view, drag: &super::split::ChatDrag, _, cx| view.drop_settle(drag, cx)))
                .child(header)
                .into_any_element()
        });
        if open {
            let shelf = self.shelf_views.get(&(key, snoozed)).copied();
            let selected = items.iter().position(|(_, _, chat)| self.page == super::Page::Chat && chat.is_some_and(|c| self.active.as_deref() == Some(c.key.as_str())));
            let (rows, hidden) = shelf_rows(items.len(), shelf.map_or(1, |s| s.pages), selected);
            for index in rows {
                let (workspace, info, chat) = items[index];
                let enter = shelf_enter(index, shelf.map(|s| s.opened));
                block = block.child(self.session_row(workspace, info, chat, index, listed, enter, window, cx));
            }
            if hidden > 0 {
                block = block.child(self.shelf_more(key, snoozed, hidden, window, cx));
            }
            if super::view::expressive() {
                let float = if key == ALL_KEY { &self.side_floats.dock } else { &self.side_floats.list };
                block = block.relative().child(float.probe(key, snoozed, SharedString::from(crate::i18n::t(hide_label).to_string())));
            }
        }
        list.child(block)
    }

    /// «Ver más (n)», al pie de las filas de una repisa: otra tanda (`SHELF_PAGE`).
    fn shelf_more(&self, key: u64, snoozed: bool, hidden: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let more = cx.listener(move |view, _: &ClickEvent, _, cx| {
            view.shelf_views.entry((key, snoozed)).or_insert_with(ShelfView::opened).pages += 1;
            cx.notify();
        });
        let label = tf("pill.code.sidebar.shelfMore", &[("n", &hidden)]);
        let id = SharedString::from(format!("shelf-more-{}-{key}", u8::from(snoozed)));
        if !super::view::expressive() {
            return super::view::flat_more(id, label, more);
        }
        let more = std::rc::Rc::new(more);
        let key_more = more.clone();
        let item = NavItem::new(id.clone(), label).dense(true).muted(true).focusable(false).on_click(move |e, w, cx| more(e, w, cx));
        let focus_id = SharedString::from(format!("{id}-focus"));
        keyboard_row(div().id(focus_id.clone()), focus_id, 17., move |e, w, cx| key_more(e, w, cx), window, cx).child(item).into_any_element()
    }

    /// Las conversaciones de un proyecto: primero las abiertas sin guardar, luego el historial.
    pub(super) fn project_convs(&self, workspace: u64, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let m3 = super::view::expressive();
        let list = div().flex().flex_col().gap(px(1.)).pt(px(1.)).pb(px(4.)).pl(px(if m3 { 26. } else { 22. }));
        let live: Vec<&super::Chat> = self.chats.iter().filter(|c| c.workspace == workspace && self.unlisted(c)).collect();
        let sessions: Vec<(u64, &SessionInfo)> = self.visible_sessions(workspace).into_iter().map(|info| (workspace, info)).collect();
        let total = live.len() + sessions.len();
        match list_show(total, self.history.contains_key(&workspace)) {
            ListShow::Rows => {}
            ListShow::Loading => return list.child(loading_hint()),
            ListShow::Empty => return list.child(hint(crate::i18n::t("pill.code.sidebar.noConversations"))),
        }
        let (mut list, active, settled) = self.grouped_convs(list, live, sessions, SHOWN, false, window, cx);
        if active > SHOWN {
            let all = cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.select_workspace(workspace, cx);
                view.page = super::Page::History;
                cx.notify();
            });
            let label = tf("pill.code.sidebar.seeAllChats", &[("total", &total)]);
            list = list.child(if m3 {
                let all = std::rc::Rc::new(all);
                let key_all = all.clone();
                let item = NavItem::new(("project-all", workspace as usize), label).dense(true).muted(true).focusable(false).on_click(move |e, w, cx| all(e, w, cx));
                let focus_id = ElementId::from(("project-all-focus", workspace as usize));
                keyboard_row(div().id(focus_id.clone()), focus_id, 17., move |e, w, cx| key_all(e, w, cx), window, cx).child(item).into_any_element()
            } else {
                super::view::flat_more(SharedString::from(format!("project-all-{workspace}")), label, all)
            });
        }
        let list = self.shelf(list, workspace, settled, false, false, window, cx);
        self.shelf(list, workspace, self.snoozed_convs(Some(workspace)), true, false, window, cx)
    }

    /// Una conversación de la barra. `index` es su lugar en la lista: las filas entran desde el
    /// borde una tras otra, 30 ms entre sí (`m3-row-in`, `motion.css:727`); `enter`, si entran.
    #[allow(clippy::too_many_arguments)]
    fn session_row(&self, workspace: u64, info: Option<&SessionInfo>, chat: Option<&super::Chat>, index: usize, listed: bool, enter: RowEnter, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Recién vaciada con `/clear`, la suya: su archivo trae el nombre de la anterior.
        let title = chat
            .filter(|c| info.is_none() || c.cleared || !super::chat::is_default_title(&c.title))
            .map(|c| c.title.clone())
            .or_else(|| info.map(|i| i.title.clone()))
            .unwrap_or_default();
        let running = chat.is_some_and(|c| c.in_working_group() || !c.permissions.is_empty());
        let state = match chat {
            Some(chat) => chat.row_state_with(chat.pending(&self.chats)),
            None => info.and_then(|i| self.session_ends.get(&i.session_id)).copied().unwrap_or(super::chat::RowState::Idle),
        };
        // Mientras espera a sus subagentes o a algo en segundo plano no está «por revisar».
        let pending = matches!(state, super::chat::RowState::Waiting(_));
        let unread = !running && !pending && chat.is_some_and(|c| c.unread);
        let on = self.page == super::Page::Chat && chat.is_some_and(|c| self.active.as_deref() == Some(c.key.as_str()));
        // El borrador sin enviar de una conversación que no es la activa (la activa lo tiene en la
        // caja); una guardada que no está abierta lo tiene con su sesión.
        let draft = match chat {
            Some(c) => (!on).then(|| self.draft_of(c)).flatten(),
            None => info.and_then(|i| self.drafts.get(&i.session_id)),
        }
        .and_then(|content| draft_preview(&content.text));
        let has_draft = draft.is_some();
        let key = chat.map(|c| c.key.clone());
        let session = info.cloned();
        let row_id = SharedString::from(match (&session, &key) {
            (Some(s), _) => format!("session-{}", s.session_id),
            (None, Some(k)) => format!("chat-{k}"),
            _ => "session".into(),
        });
        let enter_key = key.clone().or_else(|| session.as_ref().map(|s| s.session_id.clone())).unwrap_or_default();
        let open_key = key.clone();
        let open_session = session.clone();
        let (drop_key, drop_session) = (key.clone(), session.clone());
        let (key_key, key_session) = (key.clone(), session.clone());
        let session_id = session
            .as_ref()
            .map(|s| s.session_id.clone())
            .or_else(|| chat.and_then(|c| c.listed_session().or_else(|| c.last_transfer_prev()).map(str::to_string)));
        let bookmarked = session_id.is_some_and(|s| self.is_bookmarked(&s));
        let open = cx.listener({
            let (open_key, open_session) = (open_key.clone(), open_session.clone());
            move |view, _: &ClickEvent, window, cx| view.pick_chat(open_key.clone(), open_session.clone(), workspace, window, cx)
        });
        // Formal y Glass: la misma información con sus piezas (y «×» en las abiertas).
        let flat_row = (!listed && !super::view::expressive()).then(|| {
            let waiting = chat.is_some_and(|c| !c.permissions.is_empty());
            let meta = state_meta(state, (!running).then(|| info.and_then(|i| i.modified).map(ago)).flatten());
            let close = chat.filter(|_| info.is_none()).map(|c| {
                let key = c.key.clone();
                cx.listener(move |view, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    view.close_chat(&key, cx);
                })
            });
            super::view::flat_session_row(self.side_glide(cx), row_id.clone(), title.clone(), on, bookmarked, running, waiting, unread, has_draft, meta, close, open)
        });
        // Sin carpetas: el proyecto arriba, el título y la rama, en los tres estilos.
        let listed_row = listed.then(|| {
            let (listed_key, listed_session) = (open_key.clone(), open_session.clone());
            let open = cx.listener(move |view, _: &ClickEvent, window, cx| view.pick_chat(listed_key.clone(), listed_session.clone(), workspace, window, cx));
            let waiting = chat.is_some_and(|c| !c.permissions.is_empty());
            let meta = self.wake_label(info).or_else(|| (!running).then(|| info.and_then(|i| i.modified).map(ago)).flatten());
            let close = chat.filter(|_| info.is_none()).map(|c| {
                let key = c.key.clone();
                cx.listener(move |view, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    view.close_chat(&key, cx);
                })
            });
            self.listed_row(row_id.clone(), workspace, title.clone(), info.and_then(|i| i.branch.clone()), meta, on, bookmarked, running, waiting, unread, state, has_draft, close, open, info.map(|i| SessionRef { workspace, session_id: i.session_id.clone(), title: title.clone() }), cx)
        });
        let mut row = NavItem::new(row_id.clone(), title.clone())
            .when(bookmarked, |row| row.icon("bookmark"))
            // Su fondo de elegida es la píldora de la barra, que se desliza de una fila a otra.
            .indicator(false)
            .dense(true)
            .muted(!on && !unread && !running)
            .emphasized(unread)
            .selected(on)
            .focusable(false)
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.pick_chat(open_key.clone(), open_session.clone(), workspace, window, cx)));
        if running {
            // En la capa de indicadores (`spinners.rs`): girar no rehace la barra.
            row = row.trailing(super::spinners::slot(18.));
        } else if pending {
            // Un reloj tenue, no el ✓: el globito dice a qué espera.
            let label = SharedString::from(state.label().unwrap_or_default());
            row = row.trailing(
                div()
                    .id(SharedString::from(format!("{row_id}-waiting")))
                    .tooltip(crate::hover::tip_text(label))
                    .child(gpui_m3::Icon::new("icons/timer.svg").size(px(14.)).color(t().faint)),
            );
        } else if unread {
            row = row.trailing(Badge::dot().size(px(10.)).strong(Tone::Tertiary).pop(SharedString::from(format!("{row_id}-dot"))));
        } else if has_draft {
            // Un lápiz tenue: hay algo escrito sin enviar (el globito de la fila lo muestra).
            row = row.trailing(gpui::svg().path("icons/pencil.svg").size(px(14.)).text_color(t().faint));
        } else if let Some(meta) = state_meta(state, info.and_then(|i| i.modified).map(ago)) {
            row = row.meta(meta);
        }
        let renaming = !self.rename_in_header && self.renaming.as_ref().zip(session.as_ref()).is_some_and(|(r, s)| r.session_id == s.session_id);
        if renaming {
            return div().child(self.rename_field.clone()).into_any_element();
        }
        let drag = super::split::ChatDrag { key: key.clone(), session: session.clone(), workspace, title: title.clone().into() };
        let target = session.map(|s| SessionRef { workspace, session_id: s.session_id, title });
        let bar_target = target.clone();
        let row: AnyElement = match (listed_row, flat_row) {
            (Some(listed), _) => listed,
            (None, Some(flat)) => flat,
            // Por proyecto: la misma barrita de fijar, archivar y borrar que en la vista por
            // tarea; una conversación sin sesión guardada solo trae el borrar.
            (None, None) => {
                let group = SharedString::from(format!("{row_id}-nav"));
                let tokens = t();
                let bar = match bar_target {
                    Some(target) => Some(self.session_actions(&row_id, target, bookmarked, on, true, &group, cx).top(px(3.))),
                    None => chat.filter(|_| info.is_none()).map(|c| {
                        let key = c.key.clone();
                        div()
                            .absolute()
                            .top(px(3.))
                            .right(px(6.))
                            .when(!on, |el| el.invisible())
                            .group_hover(group.clone(), |el| el.visible())
                            .flex()
                            .items_center()
                            .p(px(2.))
                            .rounded_full()
                            .bg(tokens.raised)
                            .border_1()
                            .border_color(tokens.border)
                            .child(
                                div()
                                    .id(SharedString::from(format!("{row_id}-close")))
                                    .size(px(22.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .hover(|el| el.bg(tokens.hover))
                                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.sidebar.deleteChatTip")))
                                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        view.close_chat(&key, cx);
                                    }))
                                    .child(gpui::svg().path("icons/trash.svg").size(px(13.)).text_color(tokens.text)),
                            )
                    }),
                };
                div().id(SharedString::from(format!("{row_id}-navwrap"))).group(group).relative().w_full().child(row.into_any_element()).children(bar).into_any_element()
            }
        };
        // Arrastrar una conversación sobre ésta la deja antes o después (según la mitad), y la
        // pasa a su grupo si venía de otro. Una línea del acento marca dónde caerá.
        let drop_id = info.map(|i| i.session_id.clone());
        let drop_line = self.side_drop.as_ref().filter(|(row, _)| self.dragging_chat && Some(row) == drop_id.as_ref()).map(|(_, before)| *before);
        // La entrada se ata a la conversación abierta si la hay (su clave no cambia cuando le
        // llega el id de sesión) y, si no, al id de la sesión guardada.
        let drag_el = self.chat_drag(div().id(SharedString::from(format!("drag-{row_id}"))), drag, cx);
        // Llegada a Hechas tras migrar (paso 6): la original, ya marcada como
        // hecha, entra en su sitio al final del tramo A, una sola vez. El id es
        // nuevo (la `conv-in` estable no reanima, regla 4) y con movimiento
        // reducido no se envuelve: aparece en su sitio. Es una sola entrada
        // (regla 1): cuando hay retardo de asentamiento sustituye a la
        // `conv-in` en vez de apilarse sobre ella.
        let settle_sid = info.map(|i| i.session_id.clone()).or_else(|| chat.and_then(|c| c.session_id.clone()));
        let settle = settle_sid.as_deref().and_then(|sid| {
            self.migrate_settle_delay(Some(sid), gpui_m3::MotionSettings::get(cx).reduced, std::time::Instant::now())
        });
        let entering = match settle {
            Some(delay) => Enter::new(SharedString::from(format!("migrate-settle-{}", settle_sid.as_deref().unwrap_or_default())))
                .from(0., 6.)
                .delay(delay)
                .apply(drag_el, window, cx),
            None => {
                let slide = |id: String| Enter::new(SharedString::from(id)).from(-12., 0.).delay(stagger(index, 0.03, 6));
                match enter {
                    RowEnter::Mount => slide(format!("conv-in-{enter_key}")).apply(drag_el, window, cx),
                    RowEnter::Since(at) => slide(format!("conv-in-{enter_key}")).since(at).apply(drag_el, window, cx),
                    RowEnter::Still => drag_el,
                }
            }
        };
        // Tab o las flechas llegan a la fila y Enter o Espacio la abren, como el clic.
        let key_open = cx.listener(move |view, _: &ClickEvent, window, cx| view.pick_chat(key_key.clone(), key_session.clone(), workspace, window, cx));
        keyboard_row(entering, SharedString::from(format!("{row_id}-focus")), 12., key_open, window, cx)
            .when(super::view::expressive() && !listed, |el| el.child(crate::glide::mark_on(self.side_glide(cx), super::view::side_key(&row_id), on, Some(15.))))
            // Soltar archivos o imágenes sobre una conversación que no está a la vista la abre
            // y los deja adjuntos en su caja, listos para escribir y mandar.
            .rounded(px(12.))
            .drag_over::<gpui::ExternalPaths>(|el, _, _, _| el.bg(t().accent.opacity(0.14)))
            .on_drop(cx.listener({
                move |view, paths: &gpui::ExternalPaths, window, cx| {
                    view.pick_chat(drop_key.clone(), drop_session.clone(), workspace, window, cx);
                    view.take_files(paths.paths().to_vec(), cx);
                    view.focus_composer(window, cx);
                }
            }))
            .when_some(draft, |el, preview| el.tooltip(crate::hover::tip_text(tf("pill.code.sidebar.draftTip", &[("text", &preview)]).into())))
            .when_some(target, |el, target| {
                el.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_session_menu(target.clone(), event.position, window, cx)),
                )
            })
            .when_some(drop_id, |el, id| {
                let (hover_id, target_id) = (id.clone(), id);
                el.on_drag_move::<super::split::ChatDrag>(cx.listener(move |view, event: &gpui::DragMoveEvent<super::split::ChatDrag>, _, cx| {
                    let saved = event.drag(cx).session.is_some();
                    let want = (saved && event.bounds.contains(&event.event.position)).then(|| (hover_id.clone(), event.event.position.y < event.bounds.center().y));
                    match want {
                        Some(want) if view.side_drop.as_ref() != Some(&want) => {
                            view.side_drop = Some(want);
                            cx.notify();
                        }
                        None if view.side_drop.as_ref().is_some_and(|(row, _)| *row == hover_id) => {
                            view.side_drop = None;
                            cx.notify();
                        }
                        _ => {}
                    }
                }))
                .on_drop::<super::split::ChatDrag>(cx.listener(move |view, drag: &super::split::ChatDrag, _, cx| view.drop_on_row(drag, &target_id, workspace, cx)))
            })
            .when_some(drop_line, |el, before| {
                let line = div().absolute().left(px(6.)).right(px(6.)).h(px(2.)).rounded_full().bg(t().accent);
                el.child(if before { line.top(px(-1.)) } else { line.bottom(px(-1.)) })
            })
            .child(row)
            .into_any_element()
    }

    /// La barrita flotante de una fila. Por proyecto (`archive`): fijar, archivar, borrar
    /// y el menú, siempre a la vista en la elegida (así se descubre). Por tarea: fijar,
    /// marcar como hecha (el ✓) y el menú, solo al pasar el cursor sobre el grupo `group`. Flota sobre la hora y el estado, así que su base es
    /// `raised` (no `control`, que en vidrio deja ver lo de abajo).
    fn session_actions(&self, id: &SharedString, target: SessionRef, bookmarked: bool, on: bool, archive: bool, group: &SharedString, cx: &mut Context<Self>) -> Div {
        let tokens = t();
        let settled = self.is_settled(&target.session_id);
        let button = |key: &'static str, icon: &'static str, tip: &'static str, lit: bool| {
            div()
                .id(SharedString::from(format!("{id}-{key}")))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(|el| el.bg(tokens.hover))
                .tooltip(crate::hover::tip(tip))
                .child(gpui::svg().path(icon).size(px(13.)).text_color(if lit { tokens.accent } else { tokens.text }))
        };
        let (pin_id, settle_id) = (target.session_id.clone(), target.session_id.clone());
        let pin = button("pin", "icons/pin.svg", if bookmarked { crate::i18n::t("pill.code.sidebar.removeBookmarkTip") } else { crate::i18n::t("pill.code.sidebar.addBookmarkTip") }, bookmarked).on_click(cx.listener(
            move |view, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                view.toggle_bookmark(&pin_id, cx);
            },
        ));
        let (settle_icon, settle_tip) = if archive { ("icons/archive.svg", crate::i18n::t("pill.code.sidebar.archiveTip")) } else { ("icons/circle-check.svg", crate::i18n::t("pill.code.sidebar.settle")) };
        let settle = button("settle", settle_icon, if settled { crate::i18n::t("pill.code.sidebar.unsettle") } else { settle_tip }, settled).on_click(cx.listener(
            move |view, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if settled {
                    view.unsettle_session(&settle_id, cx);
                } else {
                    view.settle_session(&settle_id, cx);
                }
            },
        ));
        let delete_target = target.clone();
        let trash = button("trash", "icons/trash.svg", crate::i18n::t("pill.code.sidebar.deleteTip"), false).on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
            cx.stop_propagation();
            let target = delete_target.clone();
            // macOS confirma con su aviso nativo; en Windows el menú de la conversación
            // trae «Eliminar» con su confirmación en dos clics.
            #[cfg(target_os = "macos")]
            {
                let _ = event;
                let title = target.title.clone();
                view.confirm_native(
                    &tf("pill.code.sidebar.deleteTitle", &[("title", &title)]),
                    crate::i18n::t("pill.code.sidebar.deleteBody"),
                    crate::i18n::t("pill.code.sidebar.delete"),
                    Box::new(move |view, _, cx| view.delete_session(target, cx)),
                    window,
                    cx,
                );
            }
            #[cfg(not(target_os = "macos"))]
            view.open_session_menu(target, event.position(), window, cx);
        }));
        let more = button("more", "icons/ellipsis.svg", crate::i18n::t("pill.code.sidebar.moreTip"), false).on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
            cx.stop_propagation();
            view.open_session_menu(target.clone(), event.position(), window, cx);
        }));
        div()
            .absolute()
            .top(px(5.))
            .right(px(6.))
            // En la fila elegida siempre se ve (así se descubre); en las demás, al pasar el cursor.
            .when(!(archive && on), |el| el.invisible())
            .group_hover(group.clone(), |el| el.visible())
            .flex()
            .items_center()
            .gap(px(1.))
            .p(px(2.))
            .rounded_full()
            .bg(tokens.raised)
            .border_1()
            .border_color(tokens.border)
            .child(pin)
            .child(settle)
            .when(archive, |el| el.child(trash))
            .child(more)
    }

    /// La fila de la barra sin carpetas: arriba el proyecto (su inicial, su nombre y el estado o
    /// la hora), debajo el título y, si la hay, la rama. Usa pares de color que ya contrastan:
    /// la elegida en Expressive lleva `accent_soft` con `on_accent_soft`; en Formal y Glass,
    /// la píldora de la barra con `text`. Lo secundario, la hora y la rama van en `muted`
    /// (`faint`, el outline de M3, no llega a 4,5:1 como texto en claro).
    #[allow(clippy::too_many_arguments)]
    fn listed_row(
        &self,
        id: SharedString,
        workspace: u64,
        title: String,
        branch: Option<String>,
        meta: Option<String>,
        on: bool,
        bookmarked: bool,
        running: bool,
        waiting: bool,
        unread: bool,
        state: super::chat::RowState,
        has_draft: bool,
        close: Option<impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static>,
        open: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
        session: Option<SessionRef>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = t();
        let m3 = super::view::expressive();
        let picked = on && m3;
        // La rama solo cuando dice algo: la principal (o «HEAD», sin rama) se da por sabida.
        let branch = branch.filter(|b| !matches!(b.as_str(), "main" | "master" | "HEAD"));
        // Las «hechas» se leen más tenues (`muted`), pero siguen contrastando.
        let done = !running && session.as_ref().is_some_and(|s| self.is_settled(&s.session_id));
        // La elegida va sobre el tonal neutro (`secondary_container`): sus textos, los de siempre.
        let ink = if picked || !done { tokens.text } else { tokens.muted };
        let second = tokens.muted;
        let quiet = tokens.muted;
        let hot = tokens.accent;
        let name = self.project_name(workspace);
        let group = SharedString::from(format!("{id}-listed"));
        let (chip_bg, chip_fg) = if picked { (tokens.raised, tokens.text) } else { (tokens.accent_soft, tokens.on_accent_soft) };
        // Al pasar el cursor, una barrita flotante con fijar, marcar como hecha y el menú. Flota
        // sobre la hora y el estado, así que su base es `raised` (no `control`, que en vidrio
        // deja ver lo de abajo) y sus íconos van en `text`; el activo, en el acento.
        let has_actions = session.is_some();
        let actions = session.map(|target| self.session_actions(&id, target, bookmarked, on, false, &group, cx));
        let chip = div()
            .size(px(16.))
            .flex_none()
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .bg(chip_bg)
            .text_color(chip_fg)
            .text_size(px(8.5))
            .font_weight(FontWeight::BOLD)
            .child(if workspace == LOOSE { gpui_m3::Icon::new("chat").size(px(10.)).color(chip_fg).into_any_element() } else { initials(&name).into_any_element() });
        // El estado va abajo a la derecha, en negrita, lejos de la barrita de acciones; la hora
        // queda arriba, donde la tapa la barrita sin perder nada importante.
        let live = waiting || running || state.calls_you();
        let label = if live {
            Some(state.label().unwrap_or_else(|| if waiting { crate::i18n::t("pill.code.sidebar.needsInput") } else { crate::i18n::t("pill.code.sidebar.working") }.to_string()))
        } else {
            state.label()
        };
        // «Lista» ya leída no dice nada: se ve solo mientras no la hayas mirado.
        let label = label.filter(|_| live || unread || !matches!(state, RowState::Done));
        // Trabajando basta con la forma que gira (el grupo ya se llama «Trabajando»).
        let quiet_work = running && !waiting && matches!(state, RowState::Working | RowState::Idle);
        // En espera: un ícono con su número por cosa (subagentes, tareas en segundo plano) y
        // el texto entero en el globito; «Esperando a 2 subagentes · 2 tareas…» no cabía.
        let pending = match state {
            RowState::Waiting(pending) => Some(pending),
            _ => None,
        };
        let status = label.map(|label| {
            // «Lista» o «Se detuvo» en el acento mientras no la hayas mirado.
            let color = if live || unread { hot } else { second };
            // Su marca: un círculo que, mientras pide que lo mires, se vuelve otra forma de M3
            // (con resorte, de ida y de vuelta) según cómo quedó.
            let lit = live || unread;
            let ink = if !lit { second } else { tokens.on_accent };
            let glyph = |icon: &'static str| gpui_m3::Icon::new(icon).size(px(9.)).color(ink).into_any_element();
            let mark = match state {
                RowState::Done => Some((glyph("check"), ShapeName::SoftBurst)),
                RowState::Asking | RowState::NeedsYou => Some((div().text_size(px(9.5)).font_weight(FontWeight::EXTRA_BOLD).text_color(ink).child("?").into_any_element(), ShapeName::Puffy)),
                RowState::Stopped => Some((glyph("pause"), ShapeName::Square)),
                RowState::Waiting(_) => Some((glyph("icons/timer.svg"), ShapeName::Cookie4)),
                RowState::Working | RowState::Idle => None,
            };
            // Ya mirada, sin marca: el círculo gris con su ícono casi invisible era ruido; el
            // texto («Se detuvo») ya lo dice.
            let mark = mark.filter(|_| lit).map(|(child, other)| {
                gpui_m3::Shape::new(ShapeName::Circle)
                    .size(px(15.))
                    .color(if lit { hot } else { second.opacity(0.18) })
                    .breathe_on_hover(SharedString::from(format!("{id}-mark")), other)
                    .hovered(lit)
                    .child(child)
            });
            // Encoge y corta con «…»: «Esperando a 2 subagentes» se salía de la tarjeta.
            div()
                .min_w(px(0.))
                // En espera son solo íconos con su número: no se achica, se corta la rama.
                .when(pending.is_some(), |el| el.flex_none())
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .when(running && !waiting, |el| el.child(div().flex_none().child(if m3 { super::spinners::slot(12.).into_any_element() } else { div().size(px(6.)).rounded_full().bg(hot).into_any_element() })))
                .children(mark.map(|mark| div().flex_none().child(mark)))
                .map(|el| match pending {
                    Some(pending) => {
                        let count = |icon: &'static str, n: usize| {
                            (n > 0).then(|| {
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .child(gpui::svg().path(icon).size(px(12.)).text_color(color))
                                    .child(n.to_string())
                            })
                        };
                        el.child(
                            div()
                                .id(SharedString::from(format!("{id}-pending")))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .tooltip(crate::hover::tip_text(label.into()))
                                .children(count("icons/bot.svg", pending.subagents))
                                .children(count("icons/square-terminal.svg", pending.background)),
                        )
                    }
                    None if quiet_work => el,
                    None => el.child(div().min_w(px(0.)).truncate().child(label)),
                })
        });
        let time = meta.map(|meta| div().flex_none().text_size(px(11.)).text_color(quiet).child(meta));
        div()
            .id(id.clone())
            .group(group.clone())
            .relative()
            .w_full()
            .px(px(10.))
            .py(px(7.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(px(if m3 { 12. } else { 8. }))
            .cursor_pointer()
            .when(!on, |el| el.hover(|el| el.bg(tokens.hover)))
            // El fondo de la elegida es la píldora que se desliza entre las filas (`side_glide`).
            .child(crate::glide::mark_on(self.side_glide(cx), super::view::side_key(&id), on, Some(if m3 { 12. } else { 8. })))
            .on_click(open)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(chip)
                    .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(11.5)).text_color(second).child(name))
                    // Con la barrita de acciones encima, la hora se esconde (sin mover nada).
                    .children(time.map(|time| if has_actions { time.group_hover(group.clone(), |el| el.invisible()) } else { time })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(if unread {
                                FontWeight::SEMIBOLD
                            } else if running || picked {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(ink)
                            .child(title),
                    )
                    .when(has_draft, |el| el.child(gpui::svg().path("icons/pencil.svg").size(px(11.)).flex_none().text_color(quiet)))
                    .when(unread, |el| {
                        if m3 {
                            // Aparece con un salto chico (una vez, al quedar sin leer).
                            el.child(div().flex_none().child(Badge::dot().strong(Tone::Primary).size(px(7.)).pop(SharedString::from(format!("{id}-unread")))))
                        } else {
                            el.child(div().size(px(7.)).flex_none().rounded_full().bg(hot))
                        }
                    })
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
                                    .hover(|el| el.bg(tokens.hover))
                                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.view.close")))
                                    .on_click(close)
                                    .child(gpui::svg().path("icons/x.svg").size(px(11.)).text_color(second)),
                            ),
                        )
                    }),
            )
            .when(branch.is_some() || status.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(11.))
                        .text_color(quiet)
                        .when_some(branch, |el, branch| el.child(gpui::svg().path("icons/git-branch.svg").size(px(10.)).flex_none().text_color(quiet)).child(div().min_w(px(0.)).truncate().child(branch)))
                        .child(div().flex_1())
                        .children(status),
                )
            })
            .children(actions)
            .into_any_element()
    }

    /// Pie de la barra: el perfil, Apariencia y Configuración.
    fn side_profile(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .id("profile-btn")
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(44.))
                    .pl(px(6.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .rounded(px(22.))
                    .hover(|el| el.bg(t().control).rounded(px(16.)))
                    .cursor_pointer()
                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.sidebar.yourProfile")))
                    .on_click(cx.listener(|view, event: &ClickEvent, window, cx| view.toggle_profile(event.position(), window, cx)))
                    // Solo el avatar: el nombre no cabía («C…»); el globito dice que es tu perfil.
                    .child(self.profile_avatar("side-avatar", px(30.), cx)),
            )
            .child(crate::coach::help_button(&super::view::GUIDE, px(32.)))
            .child(IconButton::new("side-style", "palette").size(px(32.)).tooltip(crate::i18n::t("pill.code.sidebar.appearance")).on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                view.toggle_style_menu(event.position(), cx);
            })))
            .child(IconButton::new("side-settings", "gear").size(px(32.)).tooltip(crate::keymap::hint(crate::i18n::t("pill.code.sidebar.settingsTip"))).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.settings_open = !view.settings_open;
                    cx.notify();
                },
            )))
    }

    /// La barra plegada: el riel de M3.
    fn rail(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .w(px(RAIL_W))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .pb(px(8.))
            .child(div().relative().h(px(crate::kit::chrome::RAIL_TOP)).w_full().child(crate::kit::chrome::drag_backdrop_inset(crate::kit::chrome::top_inset(super::style::t().gap), true, false)))
            .child(IconButton::new("rail-menu", "panel-left").size(px(40.)).tooltip(crate::keymap::hint(crate::i18n::t("pill.code.sidebar.sidebarTip"))).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.sidebar_open = true;
                    cx.notify();
                },
            )))
            .child(
                div().mt(px(4.)).mb(px(12.)).child(
                    Fab::new("rail-fab", "plus").on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.new_conversation(window, cx))),
                ),
            )
            .child(RailItem::new("rail-chat", "chat", crate::i18n::t("pill.code.sidebar.chat")).selected(self.page == super::Page::Chat).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.page = super::Page::Chat;
                cx.notify();
            })))
            .child(RailItem::new("rail-history", "history", crate::i18n::t("pill.code.sidebar.history")).selected(self.page == super::Page::History).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.page = super::Page::History;
                    view.load_history(cx);
                    cx.notify();
                },
            )))
            .children(self.inbox_listed().then(|| {
                let count = self.inbox_count();
                div()
                    .relative()
                    .child(
                        RailItem::new("rail-inbox", "check", crate::i18n::t("pill.code.inbox.title"))
                            .selected(self.page == super::Page::Inbox)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.open_inbox(cx))),
                    )
                    .when(count > 0, |el| el.child(div().absolute().top(px(0.)).right(px(8.)).child(Badge::new(count.to_string()))))
            }))
            .child(RailItem::new("rail-search", "search", crate::i18n::t("pill.code.sidebar.search")).selected(self.palette_open).on_click(cx.listener(
                |view, _: &ClickEvent, window, cx| view.open_palette(window, cx),
            )))
            .child(div().relative().flex_1().w_full().child(crate::kit::chrome::drag_backdrop_inset(0.0, true, false)))
            .child(crate::coach::help_button(&super::view::GUIDE, px(40.)))
            .child(IconButton::new("rail-style", "palette").size(px(40.)).tooltip(crate::i18n::t("pill.code.sidebar.appearance")).on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                view.toggle_style_menu(event.position(), cx);
            })))
            .child(IconButton::new("rail-settings", "gear").size(px(40.)).tooltip(crate::keymap::hint(crate::i18n::t("pill.code.sidebar.settingsTip"))).on_click(cx.listener(
                |view, _: &ClickEvent, _, cx| {
                    view.settings_open = !view.settings_open;
                    cx.notify();
                },
            )))
            .child(
                div()
                    .id("rail-avatar")
                    .mt(px(6.))
                    .cursor_pointer()
                    .tooltip(crate::hover::tip(crate::i18n::t("pill.code.sidebar.openSidebar")))
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.sidebar_open = true;
                        cx.notify();
                    }))
                    .child(self.profile_avatar("rail-avatar-shape", px(36.), cx)),
            )
            .into_any_element()
    }

    /// La página de historial: las conversaciones de todos los espacios y de los chats
    /// sueltos, de la más reciente a la más vieja, cada una con el nombre de su espacio.
    /// (Antes solo se veía el espacio activo, y una conversación de otro no aparecía.)
    pub(super) fn history_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let query = self.history_search.read(cx).text().trim().to_lowercase();
        let marked = self.history_marked;
        let spaces: Vec<(u64, String)> = self
            .workspaces
            .list()
            .iter()
            .map(|w| (w.id, w.name.clone()))
            .chain(std::iter::once((super::LOOSE, crate::i18n::t("pill.code.sidebar.chats").to_string())))
            .collect();
        let superseded = self.superseded_sessions();
        let mut sessions: Vec<(u64, String, SessionInfo)> = spaces
            .iter()
            .flat_map(|(id, name)| self.history.get(id).into_iter().flatten().map(move |s| (*id, name.clone(), s.clone())))
            .filter(|(_, _, s)| !superseded.contains(&s.session_id))
            .filter(|(_, _, s)| !marked || self.is_bookmarked(&s.session_id))
            .filter(|(_, name, s)| query.is_empty() || s.title.to_lowercase().contains(&query) || name.to_lowercase().contains(&query))
            .collect();
        sessions.sort_by(|a, b| b.2.modified.unwrap_or(0.).total_cmp(&a.2.modified.unwrap_or(0.)));
        let several = spaces.iter().filter(|(id, _)| self.history.get(id).is_some_and(|l| !l.is_empty())).count() > 1;
        let filters = div().mb(px(10.)).flex().items_center().gap(px(8.)).child(div().flex_1().child(self.history_search.clone())).child(
            Chip::new("history-marked", crate::i18n::t("pill.code.sidebar.bookmarks")).icon("bookmark").filter(marked).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.history_marked = !view.history_marked;
                cx.notify();
            })),
        );
        let none_marked = marked && sessions.is_empty();
        let muted = t().muted;
        let mut list = div().flex().flex_col().gap(px(2.));
        // Las filas entran una tras otra, 25 ms entre sí (`motion.css:784`).
        let none = sessions.is_empty();
        for (index, (workspace, name, info)) in sessions.into_iter().enumerate() {
            let enter = Enter::new(SharedString::from(format!("history-in-{}", info.session_id))).delay(stagger(index, 0.025, 8));
            list = list.child(enter.apply(div(), window, cx).child(self.history_row(workspace, info, several.then_some(name), window, cx)));
        }
        let empty = if none_marked {
            Some(crate::i18n::t("pill.code.sidebar.noBookmarks"))
        } else if none && query.is_empty() {
            Some(crate::i18n::t("pill.code.sidebar.noneYet"))
        } else {
            None
        };
        let scroll = self.scroll_for("history");
        let page = div()
            .id("history")
            .track_scroll(&scroll)
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .child(
                // Sin entrada propia: la página ya la mueve `page-swap` y cada fila entra sola;
                // con tres, las filas bajaban en diagonal y con la opacidad multiplicada.
                div()
                    .w_full()
                    .px(px(32.))
                    .pt(px(8.))
                    .pb(px(32.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(filters)
                    .child(list)
                    .when_some(empty, |el, text| {
                        if super::view::expressive() {
                            let icon = if none_marked { "bookmark" } else { "history" };
                            el.child(div().pt(px(48.)).flex().justify_center().child(EmptyState::new("history-empty").shape(ShapeName::Cookie9).icon(icon).title(text)))
                        } else {
                            el.child(div().p(px(16.)).text_center().text_color(muted).child(text))
                        }
                    }),
            );
        super::view::with_scrollbar(page, "history-bar", scroll).into_any_element()
    }

    fn history_row(&self, workspace: u64, info: SessionInfo, space: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let renaming = !self.rename_in_header && self.renaming.as_ref().is_some_and(|r| r.session_id == info.session_id);
        if renaming {
            return div().mx(px(8.)).my(px(6.)).child(self.rename_field.clone()).into_any_element();
        }
        let id = info.session_id.clone();
        let bookmarked = self.is_bookmarked(&id);
        let mark_id = id.clone();
        let group = SharedString::from(format!("history-{id}"));
        let confirming = self.confirm_delete.as_deref() == Some(id.as_str());
        let target = SessionRef { workspace, session_id: id.clone(), title: info.title.clone() };
        let (open_info, rename_target, delete_target, menu_target) = (info.clone(), target.clone(), target.clone(), target);
        let focus_id = ElementId::from(SharedString::from(format!("history-open-{id}")));
        div()
            .id(SharedString::from(format!("history-row-{id}")))
            .group(group.clone())
            .flex()
            .items_center()
            .gap(px(8.))
            .pr(px(6.))
            .rounded(px(12.))
            .hover(|el| el.bg(t.hover))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| view.open_session_menu(menu_target.clone(), event.position, window, cx)),
            )
            .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                if !hovered && view.confirm_delete.is_some() {
                    view.confirm_delete = None;
                    cx.notify();
                }
            }))
            .child(keyboard_focus(
                div()
                    .id(SharedString::from(format!("history-open-{id}")))
                    .relative()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .px(px(12.))
                    .py(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.pick_chat(None, Some(open_info.clone()), workspace, window, cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when(bookmarked, |el| el.child(gpui_m3::Icon::new("bookmark").size(px(14.)).color(t.accent)))
                            .child(div().min_w(px(0.)).truncate().font_weight(FontWeight::MEDIUM).child(info.title.clone())),
                    )
                    .when(info.modified.is_some() || info.branch.is_some() || space.is_some(), |el| {
                        // «espacio · hace X · rama», como el historial de la referencia más el espacio.
                        let meta = [space.clone(), info.modified.map(ago), info.branch.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                        el.child(div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_size(px(12.)).text_color(t.muted).child(meta))
                    }),
                // Tab o las flechas llegan a ella; Enter o Espacio disparan su `on_click`.
                &focus_id,
                Corners::all(px(12.)),
                false,
                window,
                cx,
            )
            .on_key_down(arrow_keys))
            .child(
                div()
                    .flex()
                    .invisible()
                    .group_hover(group, |el| el.visible())
                    .when(confirming, |el| el.visible())
                    .child(
                        IconButton::new(SharedString::from(format!("history-mark-{id}")), "bookmark")
                            .size(px(32.))
                            .selected(bookmarked)
                            .tooltip(if bookmarked { crate::i18n::t("pill.code.sidebar.removeBookmarkTip") } else { crate::i18n::t("pill.code.sidebar.addBookmarkTip") })
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_bookmark(&mark_id, cx))),
                    )
                    .child(IconButton::new(SharedString::from(format!("history-rename-{id}")), "pen").size(px(32.)).tooltip(crate::i18n::t("pill.code.sidebar.rename")).on_click(
                        cx.listener(move |view, _: &ClickEvent, window, cx| view.start_rename(rename_target.clone(), window, cx)),
                    ))
                    .child(
                        div()
                            .when(confirming, |el| el.rounded(px(16.)).bg(t.bad.opacity(0.14)))
                            .child(
                                IconButton::new(SharedString::from(format!("history-delete-{id}")), "trash")
                                    .size(px(32.))
                                    .tooltip(if confirming { crate::i18n::t("pill.code.sidebar.clickAgainDelete") } else { crate::i18n::t("pill.code.sidebar.delete") })
                                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                        if view.confirm_delete.as_deref() == Some(delete_target.session_id.as_str()) {
                                            view.confirm_delete = None;
                                            view.delete_session(delete_target.clone(), cx);
                                        } else {
                                            view.confirm_delete = Some(delete_target.session_id.clone());
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Abre el menú del clic derecho sobre una conversación: en macOS, el del
    /// sistema; si no, el dibujado (`session_menu_layer`).
    pub(super) fn open_session_menu(&mut self, target: SessionRef, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            use crate::platform::popup_menu::{Entry, Item};
            let bookmarked = self.is_bookmarked(&target.session_id);
            let snoozed = self.is_snoozed(&target.session_id);
            let snooze_id = target.session_id.clone();
            let settled = self.is_settled(&target.session_id);
            let settle_id = target.session_id.clone();
            let scope = if self.configs.sidebar_list { None } else { Some(target.workspace) };
            let can_up = self.can_move(target.workspace, &target.session_id, scope, -1);
            let can_down = self.can_move(target.workspace, &target.session_id, scope, 1);
            let (move_workspace, move_id, copy_id, beside) = (target.workspace, target.session_id.clone(), target.session_id.clone(), target.clone());
            let (open, rename, mark, delete) = (target.clone(), target.clone(), target.clone(), target);
            let mut entries: Vec<(Item, Option<super::NativeAction>)> = vec![
                (Item::Entry(Entry { symbol: Some("bubble.left"), ..Entry::new(crate::i18n::t("pill.code.sidebar.open")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    let info = SessionInfo { session_id: open.session_id.clone(), title: open.title.clone(), modified: None, branch: None, agent: None };
                    view.pick_chat(None, Some(info), open.workspace, window, cx);
                }))),
                (Item::Entry(Entry { symbol: Some("pencil"), ..Entry::new(crate::i18n::t("pill.code.sidebar.rename")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.start_rename(rename, window, cx);
                }))),
                (
                    Item::Entry(Entry {
                        symbol: Some(if bookmarked { "bookmark.slash" } else { "bookmark" }),
                        ..Entry::new(if bookmarked { crate::i18n::t("pill.code.sidebar.removeBookmark") } else { crate::i18n::t("pill.code.sidebar.addBookmark") })
                    }),
                    Some(Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| view.toggle_bookmark(&mark.session_id, cx))),
                ),
                (Item::Separator, None),
                (Item::Entry(Entry { symbol: Some("trash"), ..Entry::new(crate::i18n::t("pill.code.sidebar.deleteEllipsis")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    let title = delete.title.clone();
                    view.confirm_native(
                        &tf("pill.code.sidebar.deleteTitle", &[("title", &title)]),
                        crate::i18n::t("pill.code.sidebar.deleteBody"),
                        crate::i18n::t("pill.code.sidebar.delete"),
                        Box::new(move |view, _, cx| view.delete_session(delete, cx)),
                        window,
                        cx,
                    );
                }))),
            ];
            // Posponer (o dejar de posponer) va justo después del marcador.
            let snooze_entries: Vec<(Item, Option<super::NativeAction>)> = if snoozed {
                let action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| view.unsnooze_session(&snooze_id, cx));
                vec![(Item::Entry(Entry { symbol: Some("clock"), ..Entry::new(crate::i18n::t("pill.code.sidebar.unsnooze")) }), Some(action))]
            } else {
                [("pill.code.sidebar.snoozeHour", super::marks::SNOOZE_HOUR), ("pill.code.sidebar.snoozeDay", super::marks::SNOOZE_DAY), ("pill.code.sidebar.snoozeWeek", super::marks::SNOOZE_WEEK)]
                    .into_iter()
                    .map(|(label, secs)| {
                        let id = snooze_id.clone();
                        let action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| view.snooze_session(&id, secs, cx));
                        (Item::Entry(Entry { symbol: Some("clock"), ..Entry::new(crate::i18n::t(label)) }), Some(action))
                    })
                    .collect()
            };
            let settle_action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                if settled {
                    view.unsettle_session(&settle_id, cx)
                } else {
                    view.settle_session(&settle_id, cx)
                }
            });
            let settle_label = if settled { crate::i18n::t("pill.code.sidebar.unsettle") } else { crate::i18n::t("pill.code.sidebar.settle") };
            let mut extra = vec![(Item::Entry(Entry { symbol: Some("checkmark.circle"), ..Entry::new(settle_label) }), Some(settle_action))];
            let mut slot = 0;
            for (allowed, delta, symbol, label) in [(can_up, -1, "arrow.up", "pill.code.sidebar.moveUp"), (can_down, 1, "arrow.down", "pill.code.sidebar.moveDown")] {
                if allowed {
                    let id = move_id.clone();
                    let action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| view.move_session(move_workspace, &id, scope, delta, cx));
                    extra.insert(slot, (Item::Entry(Entry { symbol: Some(symbol), ..Entry::new(crate::i18n::t(label)) }), Some(action)));
                    slot += 1;
                }
            }
            extra.extend(snooze_entries);
            let copy_action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| view.copy_session_id(&copy_id, cx));
            extra.push((Item::Entry(Entry { symbol: Some("doc.on.doc"), ..Entry::new(crate::i18n::t("pill.code.sidebar.copyId")) }), Some(copy_action)));
            let beside_action: super::NativeAction = Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| view.open_beside(&beside, window, cx));
            extra.push((Item::Entry(Entry { symbol: Some("rectangle.split.2x1"), ..Entry::new(crate::i18n::t("pill.code.sidebar.openBeside")) }), Some(beside_action)));
            // Los chats sueltos se pueden meter en una carpeta de la barra o sacar de ella.
            if move_workspace == LOOSE {
                let current = self.configs.group_of_session(&move_id);
                for group in self.configs.groups.iter().filter(|g| Some(g.id) != current) {
                    let (group_id, session) = (group.id, move_id.clone());
                    let action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        view.configs.move_session_to_group(&session, Some(group_id));
                        cx.notify();
                    });
                    extra.push((Item::Entry(Entry { symbol: Some("folder"), ..Entry::new(tf("pill.code.sidebar.moveToGroup", &[("name", &group.name)])) }), Some(action)));
                }
                if current.is_some() {
                    let session = move_id.clone();
                    let action: super::NativeAction = Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        view.configs.move_session_to_group(&session, None);
                        cx.notify();
                    });
                    extra.push((Item::Entry(Entry { symbol: Some("folder.badge.minus"), ..Entry::new(crate::i18n::t("pill.code.sidebar.removeFromGroup")) }), Some(action)));
                }
            }
            if move_workspace != LOOSE && self.workspaces.get(move_workspace).is_some() {
                let edit_action: super::NativeAction = Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| view.open_edit_space(move_workspace, window, cx));
                extra.push((Item::Entry(Entry { symbol: Some("folder.badge.gearshape"), ..Entry::new(crate::i18n::t("pill.code.sidebar.editSpaceEllipsis")) }), Some(edit_action)));
            }
            entries.splice(3..3, extra);
            self.pop_native_menu(at, entries, window, cx);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = window;
            self.session_menu = Some((target, at));
            cx.notify();
        }
    }

    /// Abre el menú del clic derecho sobre un espacio: en macOS, el del sistema;
    /// si no, el dibujado (`space_menu_layer`).
    pub(super) fn open_space_menu(&mut self, id: u64, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            use crate::platform::popup_menu::{Entry, Item};
            let favorite = self.configs.favorites.contains(&id);
            let name = self.workspaces.get(id).map(|w| w.name.clone()).unwrap_or_default();
            let mut entries: Vec<(Item, Option<super::NativeAction>)> = vec![
                (Item::Entry(Entry { symbol: Some("pencil"), ..Entry::new(crate::i18n::t("pill.code.sidebar.rename")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.start_space_rename(id, window, cx);
                }))),
                (
                    Item::Entry(Entry {
                        symbol: Some(if favorite { "star.slash" } else { "star" }),
                        ..Entry::new(if favorite { crate::i18n::t("pill.code.sidebar.removeFavorite") } else { crate::i18n::t("pill.code.sidebar.markFavorite") })
                    }),
                    Some(Box::new(move |view: &mut Self, _: &mut Window, _: &mut Context<Self>| view.configs.toggle_favorite(id))),
                ),
                (Item::Entry(Entry { symbol: Some("folder.badge.gearshape"), ..Entry::new(crate::i18n::t("pill.code.sidebar.editSpaceEllipsis")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.open_edit_space(id, window, cx);
                }))),
                (Item::Entry(Entry { symbol: Some("folder.badge.plus"), ..Entry::new(crate::i18n::t("pill.code.sidebar.addFolders")) }), Some(Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    view.pick_folders(Some(id), cx);
                }))),
                (Item::Separator, None),
                (Item::Entry(Entry { symbol: Some("xmark"), ..Entry::new(crate::i18n::t("pill.code.sidebar.removeFromListEllipsis")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.confirm_native(
                        &tf("pill.code.sidebar.removeTitle", &[("name", &name)]),
                        crate::i18n::t("pill.code.sidebar.removeBody"),
                        crate::i18n::t("pill.code.sidebar.remove"),
                        Box::new(move |view, _, cx| view.remove_workspace(id, cx)),
                        window,
                        cx,
                    );
                }))),
            ];
            // Las carpetas de la barra: pasar el proyecto a otra, sacarlo o crear una con él.
            let current = self.configs.group_of(id);
            let mut by_group: Vec<(Item, Option<super::NativeAction>)> = vec![(Item::Separator, None)];
            for group in self.configs.groups.iter().filter(|g| Some(g.id) != current) {
                let group_id = group.id;
                by_group.push((
                    Item::Entry(Entry { symbol: Some("folder"), ..Entry::new(tf("pill.code.sidebar.moveToGroup", &[("name", &group.name)])) }),
                    Some(Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        view.configs.move_to_group(id, Some(group_id));
                        cx.notify();
                    })),
                ));
            }
            if current.is_some() {
                by_group.push((
                    Item::Entry(Entry { symbol: Some("folder.badge.minus"), ..Entry::new(crate::i18n::t("pill.code.sidebar.removeFromGroup")) }),
                    Some(Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        view.configs.move_to_group(id, None);
                        cx.notify();
                    })),
                ));
            }
            by_group.push((
                Item::Entry(Entry { symbol: Some("folder.badge.plus"), ..Entry::new(crate::i18n::t("pill.code.sidebar.newGroupWithSpace")) }),
                Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| view.new_group(Some(id), window, cx))),
            ));
            let tail = entries.split_off(4);
            entries.extend(by_group);
            entries.extend(tail);
            self.pop_native_menu(at, entries, window, cx);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = window;
            self.space_menu = Some((id, at));
            cx.notify();
        }
    }

    /// El clic derecho sobre una carpeta de la barra: el menú nativo en macOS; si no, el dibujado
    /// (`group_menu_layer`).
    pub(super) fn open_group_menu(&mut self, id: u64, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            use crate::platform::popup_menu::{Entry, Item};
            let entries: Vec<(Item, Option<super::NativeAction>)> = vec![
                (Item::Entry(Entry { symbol: Some("pencil"), ..Entry::new(crate::i18n::t("pill.code.sidebar.rename")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.start_group_rename(id, window, cx);
                }))),
                (Item::Entry(Entry { symbol: Some("folder.badge.plus"), ..Entry::new(crate::i18n::t("pill.code.sidebar.newGroup")) }), Some(Box::new(move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.new_group(None, window, cx);
                }))),
                (Item::Separator, None),
                (Item::Entry(Entry { symbol: Some("trash"), ..Entry::new(crate::i18n::t("pill.code.sidebar.deleteGroup")) }), Some(Box::new(move |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    view.configs.delete_group(id);
                    cx.notify();
                }))),
            ];
            self.pop_native_menu(at, entries, window, cx);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = window;
            self.group_menu = Some((id, at));
            cx.notify();
        }
    }

    /// El menú del clic derecho sobre una conversación.
    pub(super) fn session_menu_layer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.session_menu_last.show("session-menu-presence", self.session_menu.clone(), window, cx)?;
        let (target, at): (SessionRef, Point<Pixels>) = shown.value.clone();
        let leaving = shown.leaving;
        let (open, rename, mark, delete) = (target.clone(), target.clone(), target.clone(), target);
        let bookmarked = self.is_bookmarked(&mark.session_id);
        let snoozed = self.is_snoozed(&mark.session_id);
        let settle = settle_item(cx, self.is_settled(&mark.session_id), &mark.session_id);
        let scope = if self.configs.sidebar_list { None } else { Some(mark.workspace) };
        let mut moves = Vec::new();
        if self.can_move(mark.workspace, &mark.session_id, scope, -1) {
            moves.push(move_item(cx, "session-up", crate::i18n::t("pill.code.sidebar.moveUp"), "chevron-up", mark.workspace, &mark.session_id, scope, -1));
        }
        if self.can_move(mark.workspace, &mark.session_id, scope, 1) {
            moves.push(move_item(cx, "session-down", crate::i18n::t("pill.code.sidebar.moveDown"), "chevron-down", mark.workspace, &mark.session_id, scope, 1));
        }
        let copy_id = {
            let session = mark.session_id.clone();
            MenuItem::new("session-copy-id", crate::i18n::t("pill.code.sidebar.copyId")).icon("copy").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.session_menu = None;
                view.copy_session_id(&session, cx);
            }))
        };
        let beside = {
            let target = mark.clone();
            MenuItem::new("session-beside", crate::i18n::t("pill.code.sidebar.openBeside")).icon("panel-right").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.session_menu = None;
                view.open_beside(&target, window, cx);
            }))
        };
        let snooze_items: Vec<MenuItem> = if snoozed {
            vec![snooze_item(cx, "session-unsnooze", crate::i18n::t("pill.code.sidebar.unsnooze"), None, &mark.session_id)]
        } else {
            [("session-snooze-hour", "pill.code.sidebar.snoozeHour", super::marks::SNOOZE_HOUR), ("session-snooze-day", "pill.code.sidebar.snoozeDay", super::marks::SNOOZE_DAY), ("session-snooze-week", "pill.code.sidebar.snoozeWeek", super::marks::SNOOZE_WEEK)]
                .into_iter()
                .map(|(id, label, secs)| snooze_item(cx, id, crate::i18n::t(label), Some(secs), &mark.session_id))
                .collect()
        };
        // Los chats sueltos se pueden meter en una carpeta de la barra o sacar de ella.
        let mut group_items: Vec<MenuItem> = Vec::new();
        if mark.workspace == LOOSE {
            let current = self.configs.group_of_session(&mark.session_id);
            for group in self.configs.groups.iter().filter(|g| Some(g.id) != current) {
                let (group_id, session) = (group.id, mark.session_id.clone());
                group_items.push(MenuItem::new(("session-move-group", group_id as usize), tf("pill.code.sidebar.moveToGroup", &[("name", &group.name)])).icon("folder").on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| {
                        view.session_menu = None;
                        view.configs.move_session_to_group(&session, Some(group_id));
                        cx.notify();
                    },
                )));
            }
            if current.is_some() {
                let session = mark.session_id.clone();
                group_items.push(MenuItem::new("session-unmove-group", crate::i18n::t("pill.code.sidebar.removeFromGroup")).icon("folder-open").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.session_menu = None;
                    view.configs.move_session_to_group(&session, None);
                    cx.notify();
                })));
            }
        }
        let menu = gpui_m3::Menu::new("session-menu")
            .origin(Anchor::TopLeft)
            .width(230.)
            .item(MenuItem::new("session-open", crate::i18n::t("pill.code.sidebar.open")).icon("chevron-right").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.session_menu = None;
                let info = SessionInfo { session_id: open.session_id.clone(), title: open.title.clone(), modified: None, branch: None, agent: None };
                view.pick_chat(None, Some(info), open.workspace, window, cx);
            })))
            .item(MenuItem::new("session-rename", crate::i18n::t("pill.code.sidebar.rename")).icon("pen").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.session_menu = None;
                view.start_rename(rename.clone(), window, cx);
            })))
            .item(
                MenuItem::new("session-mark", if bookmarked { crate::i18n::t("pill.code.sidebar.removeBookmark") } else { crate::i18n::t("pill.code.sidebar.addBookmark") }).icon("bookmark").on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| {
                        view.session_menu = None;
                        view.toggle_bookmark(&mark.session_id, cx);
                    },
                )),
            );
        // Editar el proyecto de la conversación (sus carpetas y su nombre); los chats sueltos no tienen.
        let edit_project = (mark.workspace != LOOSE && self.workspaces.get(mark.workspace).is_some()).then(|| {
            let workspace = mark.workspace;
            MenuItem::new("session-edit-project", crate::i18n::t("pill.code.sidebar.editSpaceEllipsis")).icon("folder-open").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.session_menu = None;
                view.open_edit_space(workspace, window, cx);
            }))
        });
        let menu = moves.into_iter().chain(std::iter::once(settle)).chain(snooze_items).chain([copy_id, beside]).chain(group_items).chain(edit_project).fold(menu, |menu, item| menu.item(item));
        let menu = menu
            .item(MenuItem::new("session-delete", crate::i18n::t("pill.code.sidebar.delete")).icon("trash").danger(true).confirm(crate::i18n::t("pill.code.sidebar.confirmDelete")).on_click(cx.listener(
                move |view, _: &ClickEvent, _, cx| {
                    view.session_menu = None;
                    view.delete_session(delete.clone(), cx);
                },
            )));
        Some(
            deferred(
                div()
                    .absolute()
                    .occlude().inset_0()
                    .when(!leaving, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                view.session_menu = None;
                                cx.notify();
                            }),
                        )
                    })
                    .child(
                        anchored().position(point(at.x, at.y)).anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(
                            div()
                                .id("session-menu-card")
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(shown.shrink(Anchor::TopLeft, menu)),
                        ),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// El menú del clic derecho sobre un espacio: renombrar, agregar carpetas, quitar.
    pub(super) fn space_menu_layer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.space_menu_last.show("space-menu-presence", self.space_menu, window, cx)?;
        let (id, at) = shown.value;
        let leaving = shown.leaving;
        let favorite = self.configs.favorites.contains(&id);
        let mut menu = gpui_m3::Menu::new("space-menu")
            .origin(Anchor::TopLeft)
            .width(220.)
            .item(MenuItem::new("space-rename", crate::i18n::t("pill.code.sidebar.rename")).icon("pen").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.space_menu = None;
                view.start_space_rename(id, window, cx);
            })))
            .item(
                MenuItem::new("space-fav", if favorite { crate::i18n::t("pill.code.sidebar.removeFavorite") } else { crate::i18n::t("pill.code.sidebar.markFavorite") }).icon("star").on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| {
                        view.space_menu = None;
                        view.configs.toggle_favorite(id);
                        cx.notify();
                    },
                )),
            )
            .item(MenuItem::new("space-edit", crate::i18n::t("pill.code.sidebar.editSpaceEllipsis")).icon("folder-open").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.space_menu = None;
                view.open_edit_space(id, window, cx);
            })))
            .item(MenuItem::new("space-add", crate::i18n::t("pill.code.sidebar.addFolders")).icon("folder-plus").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.space_menu = None;
                view.pick_folders(Some(id), cx);
            })))
            .separator();
        // Las carpetas de la barra: pasar el proyecto a otra, sacarlo o crear una con él.
        let current = self.configs.group_of(id);
        for group in self.configs.groups.iter().filter(|g| Some(g.id) != current) {
            let group_id = group.id;
            menu = menu.item(
                MenuItem::new(("space-move", group_id as usize), tf("pill.code.sidebar.moveToGroup", &[("name", &group.name)])).icon("folder").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.space_menu = None;
                    view.configs.move_to_group(id, Some(group_id));
                    cx.notify();
                })),
            );
        }
        if current.is_some() {
            menu = menu.item(MenuItem::new("space-unmove", crate::i18n::t("pill.code.sidebar.removeFromGroup")).icon("folder-open").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.space_menu = None;
                view.configs.move_to_group(id, None);
                cx.notify();
            })));
        }
        menu = menu
            .item(MenuItem::new("space-new-group", crate::i18n::t("pill.code.sidebar.newGroupWithSpace")).icon("folder-plus").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.space_menu = None;
                view.new_group(Some(id), window, cx);
            })))
            .separator()
            .item(
                MenuItem::new("space-remove", crate::i18n::t("pill.code.sidebar.removeFromList")).icon("x").danger(true).confirm(crate::i18n::t("pill.code.sidebar.confirmRemove")).on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| {
                        view.space_menu = None;
                        view.remove_workspace(id, cx);
                    },
                )),
            );
        Some(
            deferred(
                div()
                    .absolute()
                    .occlude().inset_0()
                    .when(!leaving, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                view.space_menu = None;
                                cx.notify();
                            }),
                        )
                    })
                    .child(
                        anchored().position(point(at.x, at.y)).anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(
                            div()
                                .id("space-menu-card")
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(shown.shrink(Anchor::TopLeft, menu)),
                        ),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// El menú del clic derecho sobre una carpeta de la barra: renombrar, crear otra, borrarla.
    pub(super) fn group_menu_layer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.group_menu_last.show("group-menu-presence", self.group_menu, window, cx)?;
        let (id, at) = shown.value;
        let leaving = shown.leaving;
        let menu = gpui_m3::Menu::new("group-menu")
            .origin(Anchor::TopLeft)
            .width(220.)
            .item(MenuItem::new("group-rename", crate::i18n::t("pill.code.sidebar.rename")).icon("pen").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.group_menu = None;
                view.start_group_rename(id, window, cx);
            })))
            .item(MenuItem::new("group-new", crate::i18n::t("pill.code.sidebar.newGroup")).icon("folder-plus").on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.group_menu = None;
                view.new_group(None, window, cx);
            })))
            .separator()
            .item(MenuItem::new("group-delete", crate::i18n::t("pill.code.sidebar.deleteGroup")).icon("trash").danger(true).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.group_menu = None;
                view.configs.delete_group(id);
                cx.notify();
            })));
        Some(
            deferred(
                div()
                    .absolute()
                    .occlude().inset_0()
                    .when(!leaving, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                view.group_menu = None;
                                cx.notify();
                            }),
                        )
                    })
                    .child(
                        anchored().position(point(at.x, at.y)).anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(
                            div()
                                .id("group-menu-card")
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(shown.shrink(Anchor::TopLeft, menu)),
                        ),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn start_space_rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.workspaces.get(id).map(|w| w.name.clone()) else {
            return;
        };
        self.renaming_group = None;
        self.renaming_space = Some(id);
        self.space_rename_had_focus = false;
        self.space_rename_field.update(cx, |field, cx| field.set_text(name, cx));
        self.space_rename_field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    /// Guarda el nombre del espacio o de la carpeta que se está renombrando (en un espacio,
    /// vacío vuelve al que sale de las carpetas; una carpeta no queda sin nombre).
    pub(super) fn commit_space_rename(&mut self, cx: &mut Context<Self>) {
        let name = self.space_rename_field.read(cx).text().to_string();
        if let Some(group) = self.renaming_group.take() {
            self.configs.rename_group(group, &name);
            cx.notify();
            return;
        }
        let Some(id) = self.renaming_space.take() else {
            return;
        };
        if self.workspaces.get(id).is_some_and(|w| w.name != name.trim()) {
            self.workspaces.rename(id, &name);
        }
        cx.notify();
    }

    pub(super) fn cancel_space_rename(&mut self, cx: &mut Context<Self>) {
        self.renaming_space = None;
        self.renaming_group = None;
        cx.notify();
    }

    /// Guarda los renombres cuando su campo pierde el foco, como la referencia.
    pub(super) fn commit_renames_on_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            if self.rename_field.read(cx).is_focused(window) {
                self.rename_had_focus = true;
            } else if self.rename_had_focus {
                // Fuera del dibujado: guardar el nombre puede buscar en disco la cuenta de la sesión.
                self.rename_had_focus = false;
                cx.defer_in(window, |view, _, cx| view.commit_rename(cx));
            }
        }
        if self.renaming_space.is_some() || self.renaming_group.is_some() {
            if self.space_rename_field.read(cx).is_focused(window) {
                self.space_rename_had_focus = true;
            } else if self.space_rename_had_focus {
                self.commit_space_rename(cx);
            }
        }
    }

    /// El diálogo «Nuevo espacio»: un nombre y sus carpetas (`Overlays.tsx` de la referencia).
    pub(super) fn open_new_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_space = Some(Vec::new());
        self.editing_space = None;
        self.space_name_field.update(cx, |field, cx| field.set_text("", cx));
        self.space_name_field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
        // Lo que hay en VS Code y Cursor se busca aparte: lee varios archivos.
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { super::vscode::detected() }).await;
            let _ = this.update(cx, |view, cx| {
                view.vscode_found = found;
                cx.notify();
            });
        })
        .detach();
    }

    /// Deja un espacio de VS Code en el diálogo «Nuevo espacio», con su nombre, para crearlo.
    fn use_imported(&mut self, imported: super::vscode::Imported, window: &mut Window, cx: &mut Context<Self>) {
        self.new_space = Some(imported.folders);
        self.editing_space = None;
        self.space_name_field.update(cx, |field, cx| field.set_text(&imported.name, cx));
        self.space_name_field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    /// «Editar proyecto…»: el mismo diálogo con su nombre y sus carpetas, para agregar o quitar.
    pub(super) fn open_edit_space(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.workspaces.get(id) else {
            return;
        };
        let (name, folders) = (space.name.clone(), space.folders.clone());
        self.new_space = Some(folders);
        self.editing_space = Some(id);
        self.space_name_field.update(cx, |field, cx| field.set_text(&name, cx));
        self.space_name_field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    /// Elige un `.code-workspace` de VS Code y deja sus carpetas en el diálogo
    /// «Nuevo espacio», con el nombre del archivo, para revisarlas y crear.
    pub(super) fn import_vscode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(crate::i18n::t("pill.code.sidebar.import").into()) });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(file) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |view, window, cx| match super::vscode::read(&file) {
                Ok(imported) => {
                    let note = super::vscode::missing_note(&imported.folders);
                    view.use_imported(imported, window, cx);
                    view.show_toast(note.map_or_else(|| crate::i18n::t("pill.code.sidebar.imported").to_string(), |n| tf("pill.code.sidebar.importedNote", &[("note", &n)])), cx);
                }
                Err(error) => view.show_toast(error, cx),
            });
        })
        .detach();
    }

    fn add_new_space_folders(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: true, prompt: Some(crate::i18n::t("pill.code.sidebar.add").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if let Some(folders) = view.new_space.as_mut() {
                    for path in paths {
                        if !folders.iter().any(|f| crate::kit::workspaces::same(f, &path)) {
                            folders.push(path);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn create_space(&mut self, cx: &mut Context<Self>) {
        let Some(folders) = self.new_space.clone().filter(|f| !f.is_empty()) else {
            return;
        };
        self.new_space = None;
        let name = self.space_name_field.read(cx).text().trim().to_string();
        if let Some(id) = self.editing_space.take() {
            self.workspaces.set_folders(id, folders);
            self.workspaces.rename(id, &name);
            cx.notify();
            return;
        }
        let id = self.workspaces.create(folders);
        if !name.is_empty() {
            self.workspaces.rename(id, &name);
        }
        self.page = super::Page::Chat;
        self.select_workspace(id, cx);
    }

    pub(super) fn new_space_dialog(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.new_space_last.show("new-space-presence", self.new_space.clone(), window, cx)?;
        let folders = &shown.value;
        let progress = shown.progress;
        let editing = self.editing_space.is_some();
        let t = t();
        let auto = crate::kit::workspaces::name_for(folders);
        let mut list = div().flex().flex_col().gap(px(2.));
        for (index, folder) in folders.iter().enumerate() {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(12.))
                    .pr(px(4.))
                    .h(px(40.))
                    .rounded(px(12.))
                    .bg(t.hover)
                    .child(gpui_m3::Icon::new("folder").size(px(16.)).color(t.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).text_color(t.text).child(crate::kit::workspaces::short_name(folder)))
                            .child(div().truncate().text_size(px(11.5)).text_color(t.muted).child(folder.display().to_string())),
                    )
                    .child(IconButton::new(("new-space-remove", index), "x").size(px(28.)).tooltip(crate::i18n::t("pill.code.sidebar.remove")).on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| {
                            if let Some(folders) = view.new_space.as_mut() {
                                if index < folders.len() {
                                    folders.remove(index);
                                }
                            }
                            cx.notify();
                        },
                    ))),
            );
        }
        if folders.is_empty() {
            list = list.child(div().py(px(10.)).text_color(t.muted).child(crate::i18n::t("pill.code.sidebar.pickFolders")));
        }
        // Sin carpetas elegidas, los espacios de VS Code y Cursor que todavía no están en Atic.
        let offered: Vec<&super::vscode::Imported> = if editing || !folders.is_empty() {
            Vec::new()
        } else {
            self.vscode_found.iter().filter(|found| !self.workspaces.list().iter().any(|w| found.folders.iter().all(|f| w.contains(f)))).take(4).collect()
        };
        let mut from_vscode = div().flex().flex_col().gap(px(2.));
        for (index, found) in offered.iter().enumerate() {
            let imported = (*found).clone();
            let detail = tf("pill.code.sidebar.vscodeFolders", &[("n", &found.folders.len()), ("names", &found.folders.iter().map(|f| crate::kit::workspaces::short_name(f)).collect::<Vec<_>>().join(", "))]);
            from_vscode = from_vscode.child(
                div()
                    .id(("new-space-found", index))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(12.))
                    .pr(px(10.))
                    .h(px(44.))
                    .rounded(px(14.))
                    .cursor_pointer()
                    .hover(|el| el.bg(t.hover))
                    .child(gpui_m3::Icon::new("import").size(px(16.)).color(t.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).text_color(t.text).child(found.name.clone()))
                            .child(div().truncate().text_size(px(11.5)).text_color(t.muted).child(detail)),
                    )
                    .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.accent).child(crate::i18n::t("pill.code.sidebar.use")))
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                        if let Some(note) = super::vscode::missing_note(&imported.folders) {
                            view.show_toast(note, cx);
                        }
                        view.use_imported(imported.clone(), window, cx);
                    })),
            );
        }
        let hint = if folders.is_empty() { crate::i18n::t("pill.code.sidebar.noNameFolders").to_string() } else { tf("pill.code.sidebar.nameAuto", &[("auto", &auto)]) };
        Some(
            Dialog::new("new-space")
                .exit(progress)
                .title(crate::i18n::t(if editing { "pill.code.sidebar.editSpace" } else { "pill.code.sidebar.newSpace" }))
                .width(px(460.))
                .on_dismiss(cx.listener(|view, _: &ClickEvent, _, cx| {
                    view.new_space = None;
                    cx.notify();
                }))
                .child(self.space_name_field.clone())
                .child(div().mt(px(-8.)).px(px(4.)).text_size(px(12.)).text_color(t.muted).child(hint))
                .child(div().text_size(px(14.)).font_weight(FontWeight::BOLD).text_color(t.accent).child(crate::i18n::t("pill.code.sidebar.folders")))
                .child(list)
                .when(!offered.is_empty(), |el| {
                    el.child(div().text_size(px(14.)).font_weight(FontWeight::BOLD).text_color(t.accent).child(crate::i18n::t("pill.code.sidebar.fromVscode"))).child(from_vscode)
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            Button::new("new-space-add", crate::i18n::t("pill.code.sidebar.addFolders"))
                                .tonal()
                                .icon("folder-plus")
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.add_new_space_folders(cx))),
                        )
                        .when(!editing, |el| {
                            el.child(
                                Button::new("new-space-vscode", crate::i18n::t(if offered.is_empty() { "pill.code.sidebar.importVscode" } else { "pill.code.sidebar.importVscodeFile" }))
                                    .tonal()
                                    .icon("import")
                                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.import_vscode(window, cx))),
                            )
                        }),
                )
                .action(Button::new("new-space-cancel", crate::i18n::t("pill.code.sidebar.cancel")).text().on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                    view.new_space = None;
                    cx.notify();
                })))
                .action(
                    Button::new("new-space-create", crate::i18n::t(if editing { "pill.code.sidebar.save" } else { "pill.code.sidebar.create" }))
                        .filled()
                        .disabled(folders.is_empty())
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.create_space(cx))),
                )
                .into_any_element(),
        )
    }

    /// Renombrar la conversación visible desde su título (`TopBar` de la referencia).
    pub(super) fn start_header_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.active_chat() else {
            return;
        };
        let Some(session_id) = chat.listed_session().map(str::to_string) else {
            return;
        };
        let target = SessionRef { workspace: chat.workspace, session_id, title: chat.title.clone() };
        self.start_rename(target, window, cx);
        self.rename_in_header = true;
    }

    /// Abre o cierra el menú rápido de Apariencia (`StyleMenu` de la referencia).
    pub(super) fn toggle_style_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.was_dismissed(super::Dismissed::Style) {
            return;
        }
        self.style_menu = if self.style_menu.is_some() { None } else { Some(at) };
        cx.notify();
    }

    /// El menú rápido de Apariencia: estilo, modo y acento en un popover junto
    /// al botón; es el mismo contenido de la pestaña de Configuración.
    pub(super) fn style_menu_layer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.style_menu_last.show("style-menu-presence", self.style_menu, window, cx)?;
        let (at, leaving) = (shown.value, shown.leaving);
        let t = t();
        let content = if super::view::expressive() { self.appearance_tab(cx) } else { self.appearance_tab_flat(cx) };
        let card = gpui_m3::Popover::new("style-menu")
            .origin(Anchor::BottomLeft)
            .width(px(500.))
            .padding(px(18.))
            .radius(px(28.))
            .gap(px(14.))
            .max_h(px(620.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().text_size(px(20.)).font_weight(FontWeight(750.)).text_color(t.text).child(crate::i18n::t("pill.code.sidebar.appearance")))
                    .child(IconButton::new("style-menu-close", "x").size(px(32.)).target(px(40.)).tooltip(crate::i18n::t("pill.code.sidebar.close")).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.style_menu = None;
                        cx.notify();
                    }))),
            )
            .child(content);
        Some(
            deferred(
                div()
                    .absolute()
                    .occlude().inset_0()
                    .when(!leaving, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                view.style_menu = None;
                                view.note_dismiss(super::Dismissed::Style);
                                cx.notify();
                            }),
                        )
                    })
                    .child(
                        anchored()
                            .position(point(at.x - px(16.), at.y + px(18.)))
                            .anchor(Anchor::BottomLeft)
                            .snap_to_window_with_margin(px(8.))
                            .child(
                                div()
                                    .id("style-menu-wrap")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .child(shown.shrink(Anchor::BottomLeft, card)),
                            ),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn start_rename(&mut self, target: SessionRef, window: &mut Window, cx: &mut Context<Self>) {
        let title = target.title.clone();
        self.renaming = Some(target);
        self.rename_in_header = false;
        self.rename_had_focus = false;
        self.rename_field.update(cx, |field, cx| field.set_text(title, cx));
        self.rename_field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    /// Guarda el nombre nuevo (vacío o igual no cambia nada).
    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.renaming.take() else {
            return;
        };
        self.rename_in_header = false;
        let title = self.rename_field.read(cx).text().trim().to_string();
        cx.notify();
        if title.is_empty() || title == target.title {
            return;
        }
        let Some(dir) = self.workspace_dir(target.workspace) else {
            return;
        };
        if let Some(chat) = self.chats.iter_mut().find(|c| c.listed_session() == Some(target.session_id.as_str())) {
            chat.title = title.clone();
        }
        let workspace = target.workspace;
        // Las de un agente ACP no son sesiones de Claude: el nombre lo guarda Atic.
        if let Some(cli) = self.session_agent(&target.session_id) {
            super::acp_sessions::rename(&target.session_id, cli, &dir, &title);
            self.load_history_for(workspace, cx);
            return;
        }
        let config_dir = self
            .chats
            .iter()
            .find(|c| c.listed_session() == Some(target.session_id.as_str()))
            .and_then(|c| self.config_dir_for_key(&c.key))
            .or_else(|| self.configs.account_for_session(&target.session_id).and_then(|id| self.account_dir_for(super::accounts::AccountProvider::Claude, id)));
        self.request("renameSession", json!({ "sessionId": target.session_id, "title": title, "dir": dir, "configDir": config_dir }), cx, move |view, reply, cx| {
            if let Err(error) = reply {
                view.show_toast(error, cx);
            }
            view.load_history_for(workspace, cx);
        });
    }

    pub(super) fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.renaming = None;
        self.rename_in_header = false;
        cx.notify();
    }

    fn delete_session(&mut self, target: SessionRef, cx: &mut Context<Self>) {
        let Some(dir) = self.workspace_dir(target.workspace) else {
            return;
        };
        let keys: Vec<String> = self.chats.iter().filter(|c| c.listed_session() == Some(target.session_id.as_str())).map(|c| c.key.clone()).collect();
        for key in keys {
            self.close_chat(&key, cx);
        }
        self.marks.forget(&target.session_id);
        self.forget_delegations_of(&target.session_id);
        let workspace = target.workspace;
        // Una de OpenCode, Cursor o Grok solo está en la lista de Atic: se borra de ahí.
        if self.session_agent(&target.session_id).is_some_and(|cli| cli != "codex") {
            super::acp_sessions::forget(&target.session_id);
            self.show_toast(crate::i18n::t("pill.code.sidebar.deleted"), cx);
            self.load_history_for(workspace, cx);
            return;
        }
        let agent = self.session_agent(&target.session_id);
        self.request("deleteSession", json!({ "sessionId": target.session_id, "dir": dir, "agent": agent }), cx, move |view, reply, cx| {
            match reply {
                Ok(_) => view.show_toast(crate::i18n::t("pill.code.sidebar.deleted"), cx),
                Err(error) => view.show_toast(error, cx),
            }
            view.load_history_for(workspace, cx);
        });
    }

    /// «Nueva conversación»: en el proyecto activo y fuera del historial. Sin proyecto
    /// activo parte suelta, sin proyecto, lista para escribir: el panel de elegir queda
    /// como opción, no como paso obligatorio.
    pub(super) fn new_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = super::Page::Chat;
        // Parte con el proyecto activo o, sin él, suelta sin proyecto (ver `initial_workspace`).
        let initial = Self::initial_workspace(self.active_workspace(), |id| self.workspaces.get(id).is_some());
        if let Some(id) = initial {
            self.new_pick = false;
            self.new_chat(id, window, cx);
            return;
        }
        // Sin proyecto activo no hay callejón sin salida: directo a un chat sin proyecto.
        self.new_pick = false;
        self.new_loose_chat(window, cx);
    }

    /// Cómo empezar sin proyecto activo: elegir un proyecto, abrir una carpeta
    /// nueva o seguir suelta, sin proyecto (lo mismo que el «+» de Chats).
    fn new_pick_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let mut list = div().flex().flex_col().gap(px(2.));
        let ids = self.sidebar_ids();
        if ids.is_empty() {
            list = list.child(div().px(px(10.)).py(px(2.)).text_size(px(12.)).text_color(t.muted).child(crate::i18n::t("pill.code.project.emptyHint")));
        }
        for id in ids.into_iter().take(6) {
            let Some(name) = self.workspaces.get(id).map(|workspace| workspace.name.clone()) else {
                continue;
            };
            list = list.child(
                Button::new(("new-pick-proj", id as usize), name).text().icon("folder").full_width(true).truncate(true).on_click(cx.listener(
                    move |view, _: &ClickEvent, window, cx| {
                        view.new_pick = false;
                        view.page = super::Page::Chat;
                        view.new_chat(id, window, cx);
                    },
                )),
            );
        }
        list = list.child(
            Button::new("new-pick-open", crate::i18n::t("pill.code.menus.openFolder"))
                .text()
                .icon("folder-plus")
                .full_width(true)
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.new_pick = false;
                    view.open_new_space(window, cx);
                })),
        );
        list = list.child(
            Button::new("new-pick-loose", crate::i18n::t("pill.code.sidebar.newLooseChat"))
                .text()
                .icon("chat")
                .full_width(true)
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.new_pick = false;
                    view.new_loose_chat(window, cx);
                })),
        );
        div()
            .mx(px(8.))
            .mb(px(4.))
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .rounded(px(16.))
            .bg(t.control)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(2.))
                    .child(div().flex_1().min_w(px(0.)).text_size(px(12.)).text_color(t.muted).child(crate::i18n::t("pill.code.sidebar.newChoiceHint")))
                    .child(IconButton::new("new-pick-close", "x").size(px(24.)).tooltip(crate::i18n::t("pill.code.sidebar.close")).on_click(cx.listener(
                        |view, _: &ClickEvent, _, cx| {
                            view.new_pick = false;
                            cx.notify();
                        },
                    ))),
            )
            .child(list)
            .into_any_element()
    }

    /// Sin ningún proveedor listo, el chat nuevo lo dice con un botón a Agentes.
    fn no_provider_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        div()
            .mx(px(8.))
            .mb(px(4.))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(16.))
            .bg(t.control)
            .border_1()
            .border_color(t.warn)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(gpui_m3::Icon::new("alert").size(px(16.)).color(t.warn))
                    .child(div().flex_1().min_w(px(0.)).text_size(px(12.5)).text_color(t.text).child(crate::i18n::t("pill.code.agentMenu.noProviderReady"))),
            )
            .child(
                Button::new("no-provider-connect-side", crate::i18n::t("pill.code.agentMenu.connectAgent"))
                    .tonal()
                    .icon("plug")
                    .full_width(true)
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.open_settings_at("agents", None, cx);
                    })),
            )
            .into_any_element()
    }
}

/// Hasta dos iniciales en mayúscula; «?» si no hay nombre.
pub(super) fn initials(name: &str) -> String {
    let letters: String = name.split_whitespace().take(2).filter_map(|word| word.chars().next()).flat_map(char::to_uppercase).collect();
    if letters.is_empty() || name == "Tu nombre" { "?".into() } else { letters }
}

/// El nombre de `git config user.name`, para el perfil.
pub(super) fn git_user_name() -> Option<String> {
    let mut command = std::process::Command::new("git");
    command.args(["config", "--global", "user.name"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().ok()?;
    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// La fecha de la última actividad de una sesión del sidecar.
pub(super) fn modified_of(session: &Value) -> Option<f64> {
    session.get("lastModified").and_then(Value::as_f64)
}

/// El comienzo de un borrador para el globito de la fila: sin espacios de más, en una
/// línea y con «…» si se corta. `None` si el borrador está en blanco.
fn draft_preview(draft: &str) -> Option<String> {
    const MAX: usize = 140;
    let flat = draft.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    if flat.chars().count() <= MAX {
        return Some(flat);
    }
    let cut: String = flat.chars().take(MAX).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// La fila del menú de una conversación que la sube o la baja un lugar dentro de su grupo.
#[allow(clippy::too_many_arguments)]
fn move_item(cx: &mut Context<CodeView>, id: &'static str, label: &'static str, icon: &'static str, workspace: u64, session: &str, scope: Option<u64>, delta: i32) -> MenuItem {
    let session = session.to_string();
    MenuItem::new(id, label).icon(icon).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
        view.session_menu = None;
        view.move_session(workspace, &session, scope, delta, cx);
    }))
}

/// La fila del menú de una conversación que la manda a «Hechas», o la devuelve a las activas.
fn settle_item(cx: &mut Context<CodeView>, settled: bool, session: &str) -> MenuItem {
    let session = session.to_string();
    let (id, label) = if settled { ("session-unsettle", crate::i18n::t("pill.code.sidebar.unsettle")) } else { ("session-settle", crate::i18n::t("pill.code.sidebar.settle")) };
    MenuItem::new(id, label).icon("check").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
        view.session_menu = None;
        if settled {
            view.unsettle_session(&session, cx);
        } else {
            view.settle_session(&session, cx);
        }
    }))
}

/// Una fila del menú de una conversación para posponerla `secs` segundos, o, con `None`,
/// para dejar de posponerla.
fn snooze_item(cx: &mut Context<CodeView>, id: &'static str, label: &'static str, secs: Option<u64>, session: &str) -> MenuItem {
    let session = session.to_string();
    MenuItem::new(id, label).icon("history").on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
        view.session_menu = None;
        match secs {
            Some(secs) => view.snooze_session(&session, secs, cx),
            None => view.unsnooze_session(&session, cx),
        }
    }))
}

#[cfg(test)]
mod draft_tests {
    use super::draft_preview;

    #[test]
    fn un_borrador_en_blanco_no_se_marca() {
        assert_eq!(draft_preview(""), None);
        assert_eq!(draft_preview("  \n\t "), None);
    }

    #[test]
    fn el_borrador_corto_queda_en_una_linea() {
        assert_eq!(draft_preview("  hola\n\nmundo  "), Some("hola mundo".to_string()));
    }

    #[test]
    fn el_borrador_largo_se_corta_con_puntos() {
        let long = "á".repeat(300);
        let preview = draft_preview(&long).unwrap();
        assert_eq!(preview.chars().count(), 141);
        assert!(preview.ends_with('…'));
    }
}

#[cfg(test)]
mod subagent_tests {
    use super::{hide_subagents, Conv};
    use crate::code::chat::Chat;
    use crate::code::delegate::Delegation;

    fn chat(key: &str, parent: Option<&str>) -> Chat {
        let mut chat = Chat::new(key.into(), 0, std::path::PathBuf::from("."));
        chat.delegation = parent.map(|parent| Delegation {
            parent: parent.into(),
            parent_session: None,
            root: parent.into(),
            depth: 1,
            role: None,
            backend: "codex".into(),
            account: None,
            permission_mode: None,
            external: false,
            started: std::time::Instant::now(),
            wake: false,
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

    fn conv(chat: &Chat) -> Conv<'_> {
        (0, None, Some(chat))
    }

    fn keys(convs: &[Conv<'_>]) -> Vec<String> {
        convs.iter().filter_map(|conv| conv.2.map(|c| c.key.clone())).collect()
    }

    #[test]
    fn los_subagentes_de_un_chat_abierto_no_van_en_la_barra() {
        let (padre, hijo, nieto, otro, huerfano) = (chat("c1", None), chat("c2", Some("c1")), chat("c3", Some("c2")), chat("c4", None), chat("c5", Some("c9")));
        let abiertos = ["c1", "c2", "c3", "c4", "c5"];
        // El hijo trabaja (otro grupo que el padre) y el nieto está en las Hechas.
        let mut groups = [vec![], vec![conv(&hijo)], vec![conv(&padre), conv(&otro), conv(&huerfano)], vec![conv(&nieto)]];
        hide_subagents(&mut groups, |k| abiertos.contains(&k), |_| false);
        assert!(groups[1].is_empty() && groups[3].is_empty());
        // El de un padre que ya no está queda como cualquier conversación, en su lugar.
        assert_eq!(keys(&groups[2]), vec!["c1", "c4", "c5"]);
    }

    #[test]
    fn tras_reiniciar_el_subagente_se_reconoce_por_su_sesion_guardada() {
        // Después de reiniciar la pill el chat ya no tiene `delegation`: solo queda la marca.
        let mut hijo = chat("c2", None);
        hijo.session_id = Some("s-hijo".into());
        let mut suelto = chat("c3", None);
        suelto.session_id = Some("s-otro".into());
        let mut groups = [vec![], vec![], vec![conv(&hijo), conv(&suelto)], vec![]];
        hide_subagents(&mut groups, |_| false, |session| session == "s-hijo");
        assert_eq!(keys(&groups[2]), vec!["c3"]);
    }

    #[test]
    fn el_subagente_se_oculta_aunque_su_padre_no_quepa_en_la_barra() {
        let (padre, hijo) = (chat("c1", None), chat("c2", Some("c1")));
        let mut groups = [vec![conv(&hijo)], vec![], vec![conv(&padre)], vec![]];
        hide_subagents(&mut groups, |k| k == "c1", |_| false);
        assert!(groups[0].is_empty());
    }
}

#[cfg(test)]
mod dedupe_tests {
    use super::{dedupe_sessions, shelf_enter, shelf_rows, RowEnter, SessionInfo, SHELF_ENTERS, SHELF_PAGE};

    #[test]
    fn una_repisa_larga_arma_una_tanda_y_la_elegida() {
        let (rows, hidden) = shelf_rows(126, 1, None);
        assert_eq!((rows.len(), hidden), (SHELF_PAGE, 126 - SHELF_PAGE));
        // La conversación abierta se ve aunque quede más abajo, y no se cuenta como escondida.
        let (rows, hidden) = shelf_rows(126, 1, Some(100));
        assert_eq!((rows.last(), hidden), (Some(&100), 126 - SHELF_PAGE - 1));
        // Si ya está en la tanda, no va dos veces.
        assert_eq!(shelf_rows(126, 1, Some(3)).0.len(), SHELF_PAGE);
        // Con «Ver más» suficientes veces salen todas.
        assert_eq!(shelf_rows(126, 5, Some(100)), ((0..126).collect(), 0));
        assert_eq!(shelf_rows(5, 1, None), ((0..5).collect(), 0));
    }

    #[test]
    fn solo_las_primeras_filas_de_una_repisa_entran_animadas() {
        let at = std::time::Instant::now();
        assert_eq!(shelf_enter(0, Some(at)), RowEnter::Since(at));
        assert_eq!(shelf_enter(SHELF_ENTERS - 1, Some(at)), RowEnter::Since(at));
        assert_eq!(shelf_enter(SHELF_ENTERS, Some(at)), RowEnter::Still);
        assert_eq!(shelf_enter(0, None), RowEnter::Still);
    }

    fn info(id: &str) -> SessionInfo {
        SessionInfo { session_id: id.into(), title: String::new(), modified: None, branch: None, agent: None }
    }

    #[test]
    fn una_sesion_de_dos_proyectos_iguales_va_una_vez() {
        let (a, b) = (info("s1"), info("s2"));
        let all = vec![(1, &a), (2, &a), (1, &b)];
        let out: Vec<(u64, &str)> = dedupe_sessions(all, |_| None).into_iter().map(|(w, i)| (w, i.session_id.as_str())).collect();
        assert_eq!(out, vec![(1, "s1"), (1, "s2")]);
    }

    #[test]
    fn queda_en_el_proyecto_de_su_chat_abierto() {
        let a = info("s1");
        let out = dedupe_sessions(vec![(1, &a), (2, &a)], |_| Some(2));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 2);
    }
}

#[cfg(test)]
mod transfer_sidebar_tests {
    use super::live_superseded;
    use crate::code::chat::{Chat, Item};
    use crate::code::transfer::TransferMark;
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::time::Instant;

    fn mark(prev: Option<&str>) -> TransferMark {
        TransferMark {
            from_provider: "claude".into(),
            from_label: "Claude".into(),
            to_provider: "agy".into(),
            to_label: "Antigravity".into(),
            turns: 1,
            prompt: "ctx".into(),
            at_ms: 10,
            prev_session: prev.map(str::to_string),
            prev_account: None,
            sent: true,
            handoff: false,
            unavailable: false,
            retry_budget: 0,
            retry_tries: 0,
            at: Instant::now(),
        }
    }

    #[test]
    fn chat_recien_traspasado_oculta_la_sesion_previa_de_inmediato() {
        let mut chat = Chat::new("c1".into(), 0, PathBuf::from("."));
        chat.items.push(Item::Transfer(mark(Some("s0"))));
        let hidden = live_superseded(&[chat], |_| true);
        assert_eq!(hidden, HashSet::from(["s0".to_string()]));
    }

    #[test]
    fn traspaso_multisaldo_oculta_las_previas_pero_no_la_actual() {
        let mut chat = Chat::new("c1".into(), 0, PathBuf::from("."));
        chat.acp = Some("agy");
        chat.acp_session = Some("s2".into());
        chat.items.push(Item::Transfer(mark(Some("s0"))));
        chat.items.push(Item::Transfer(mark(Some("s1"))));
        chat.items.push(Item::Transfer(mark(Some("s2"))));
        let hidden = live_superseded(&[chat], |_| true);
        assert_eq!(hidden, HashSet::from(["s0".to_string(), "s1".to_string()]));
    }

    #[test]
    fn chat_no_mostrado_no_oculta_nada() {
        let mut chat = Chat::new("c1".into(), 0, PathBuf::from("."));
        chat.items.push(Item::Transfer(mark(Some("s0"))));
        let hidden = live_superseded(&[chat], |_| false);
        assert!(hidden.is_empty());
    }
}
