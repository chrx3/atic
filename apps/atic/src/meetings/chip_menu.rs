//! Un chip que abre un menú donde hay una opción elegida: con teclado y se
//! cierra al apretar fuera. Lo usa el reproductor para elegir qué pista suena;
//! `sort_menu` hace lo mismo para el orden de la lista.

use std::time::{Duration, Instant};

use gpui::{
    actions, anchored, deferred, div, prelude::*, px, Anchor, AnyElement, App, ClickEvent, Context,
    ElementId, FocusHandle, KeyBinding, SharedString, Window,
};

use super::MeetingsView;

actions!(meetings_chip_menu, [ChipPrev, ChipNext, ChipPick, ChipClose]);

const CONTEXT: &str = "MeetingsChipMenu";
const MENU_W: f32 = 240.0;

pub fn bind_keys(cx: &mut App) {
    let menu = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", ChipPrev, menu),
        KeyBinding::new("down", ChipNext, menu),
        KeyBinding::new("enter", ChipPick, menu),
        KeyBinding::new("space", ChipPick, menu),
        KeyBinding::new("escape", ChipClose, menu),
        KeyBinding::new("tab", ChipClose, menu),
        KeyBinding::new("shift-tab", ChipClose, menu),
    ]);
}

/// Lo que recuerda un menú entre cuadros.
#[derive(Default)]
pub(super) struct ChipMenu {
    open: bool,
    /// La opción marcada con ↑/↓; `None` mientras manda el mouse.
    cursor: Option<usize>,
    focus: Option<FocusHandle>,
    /// Cuándo se cerró por un clic afuera: el mismo clic sobre el chip no lo reabre.
    closed: Option<Instant>,
}

impl ChipMenu {
    /// Lo cierra quien se lleva el chip de la pantalla (otra reunión).
    pub(super) fn dismiss(&mut self) {
        self.open = false;
    }
}

/// Dónde guarda la vista el estado del menú.
pub(super) type State = fn(&mut MeetingsView) -> &mut ChipMenu;
/// Qué hacer al elegir la opción n.
pub(super) type Pick = fn(&mut MeetingsView, usize, &mut Context<MeetingsView>);

pub(super) struct Spec {
    /// Único en la ventana.
    pub id: &'static str,
    pub tooltip: &'static str,
    pub title: &'static str,
    pub options: Vec<SharedString>,
    pub current: usize,
    pub state: State,
    pub pick: Pick,
}

fn close(view: &mut MeetingsView, state: State, window: &mut Window, cx: &mut Context<MeetingsView>) {
    let menu = state(view);
    menu.open = false;
    // El teclado vuelve a la lista si lo tenía el menú.
    if menu.focus.as_ref().is_some_and(|f| f.is_focused(window)) {
        window.focus(&view.focus, cx);
    }
    cx.notify();
}

fn toggle(view: &mut MeetingsView, state: State, window: &mut Window, cx: &mut Context<MeetingsView>) {
    let menu = state(view);
    let just_closed = menu.closed.take().is_some_and(|at| at.elapsed() < Duration::from_millis(250));
    if menu.open || just_closed {
        close(view, state, window, cx);
        return;
    }
    menu.open = true;
    menu.cursor = None;
    let focus = menu.focus.get_or_insert_with(|| cx.focus_handle()).clone();
    window.focus(&focus, cx);
    cx.notify();
}

fn pick(view: &mut MeetingsView, state: State, choose: Pick, n: usize, window: &mut Window, cx: &mut Context<MeetingsView>) {
    close(view, state, window, cx);
    choose(view, n, cx);
}

/// El chip con la opción de ahora y, abierto, su menú hacia arriba (el que lo
/// usa está al pie de la ventana). `menu` es el mismo estado que da `spec.state`.
pub(super) fn chip_menu(menu: &ChipMenu, spec: Spec, cx: &mut Context<MeetingsView>) -> AnyElement {
    let Spec { id, tooltip, title, options, current, state, pick: choose } = spec;
    let open = menu.open;
    let count = options.len();
    let label = options.get(current).cloned().unwrap_or_default();
    let chip = gpui_m3::Chip::new(id, label)
        .open(open)
        .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| toggle(v, state, window, cx)));
    let anchor = div().relative().flex_none().child(
        div()
            .id(ElementId::Name(format!("{id}-tip").into()))
            .when(!open, |el| el.tooltip(crate::hover::tip(tooltip)))
            .child(chip),
    );
    if !open {
        return anchor.into_any_element();
    }
    let mut list = gpui_m3::Menu::new(ElementId::Name(format!("{id}-menu").into()))
        .origin(Anchor::BottomRight)
        .width(MENU_W)
        .section(title);
    for (n, option) in options.into_iter().enumerate() {
        let item = gpui_m3::MenuItem::new(ElementId::NamedInteger(format!("{id}-option").into(), n as u64), option)
            .radio(n == current)
            .highlighted(menu.cursor == Some(n))
            .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| pick(v, state, choose, n, window, cx)));
        list = list.item(
            div()
                .id(ElementId::NamedInteger(format!("{id}-over").into(), n as u64))
                // Con el mouse encima, lo del teclado se apaga: una sola encendida.
                .on_hover(cx.listener(move |v, hovered: &bool, _, cx| {
                    if *hovered && state(v).cursor.take().is_some() {
                        cx.notify();
                    }
                }))
                .child(item),
        );
    }
    let step = move |v: &mut MeetingsView, delta: isize, cx: &mut Context<MeetingsView>| {
        let menu = state(v);
        let from = menu.cursor.unwrap_or(current) as isize;
        menu.cursor = Some((from + delta).rem_euclid(count.max(1) as isize) as usize);
        cx.notify();
    };
    let panel = div()
        .id(ElementId::Name(format!("{id}-panel").into()))
        .key_context(CONTEXT)
        .when_some(menu.focus.as_ref(), |el, focus| el.track_focus(focus))
        .on_action(cx.listener(move |v, _: &ChipPrev, _, cx| step(v, -1, cx)))
        .on_action(cx.listener(move |v, _: &ChipNext, _, cx| step(v, 1, cx)))
        .on_action(cx.listener(move |v, _: &ChipPick, window, cx| {
            let n = state(v).cursor.unwrap_or(current);
            pick(v, state, choose, n, window, cx);
        }))
        .on_action(cx.listener(move |v, _: &ChipClose, window, cx| close(v, state, window, cx)))
        .occlude()
        .on_mouse_down_out(cx.listener(move |v, _, window, cx| {
            state(v).closed = Some(Instant::now());
            close(v, state, window, cx);
        }))
        .child(list);
    anchor
        .child(
            div()
                .absolute()
                .bottom(px(40.))
                .right_0()
                .child(deferred(anchored().anchor(Anchor::BottomRight).snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2)),
        )
        .into_any_element()
}
