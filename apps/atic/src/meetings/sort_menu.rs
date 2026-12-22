//! El chip para ordenar la lista, bajo el buscador, y su menú. El orden en sí
//! está en `order`.

use std::time::{Duration, Instant};

use gpui::{
    actions, anchored, deferred, div, point, prelude::*, px, Anchor, AnyElement, App, ClickEvent,
    Context, FocusHandle, KeyBinding, Window,
};

use super::order::SortBy;
use super::{settings, MeetingsView};
use crate::i18n::t;

actions!(meetings_sort, [SortPrev, SortNext, SortPick, SortClose]);

const CONTEXT: &str = "MeetingsSort";
const MENU_W: f32 = 240.0;

pub fn bind_keys(cx: &mut App) {
    let menu = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SortPrev, menu),
        KeyBinding::new("down", SortNext, menu),
        KeyBinding::new("enter", SortPick, menu),
        KeyBinding::new("space", SortPick, menu),
        KeyBinding::new("escape", SortClose, menu),
    ]);
}

#[derive(Default)]
pub(super) struct SortMenu {
    open: bool,
    /// La opción marcada con ↑/↓; `None` mientras manda el mouse.
    cursor: Option<usize>,
    focus: Option<FocusHandle>,
    /// Cuándo se cerró por un clic afuera: el mismo clic sobre el chip no lo reabre.
    closed: Option<Instant>,
}

fn label(by: SortBy) -> &'static str {
    match by {
        SortBy::Added => t("pill.meetings.list.sort.added"),
        SortBy::Date => t("pill.meetings.list.sort.date"),
        SortBy::Name => t("pill.meetings.list.sort.name"),
        SortBy::Duration => t("pill.meetings.list.sort.duration"),
    }
}

impl MeetingsView {
    fn toggle_sort_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let just_closed = self.sort_menu.closed.take().is_some_and(|at| at.elapsed() < Duration::from_millis(250));
        if self.sort_menu.open || just_closed {
            self.close_sort_menu(window, cx);
            return;
        }
        self.sort_menu.open = true;
        self.sort_menu.cursor = None;
        let focus = self.sort_menu.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Cierra el menú; el teclado vuelve a la lista si lo tenía él.
    pub(super) fn close_sort_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sort_menu.open = false;
        if self.sort_menu.focus.as_ref().is_some_and(|f| f.is_focused(window)) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn sort_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = SortBy::ALL.len() as isize;
        let current = SortBy::ALL.iter().position(|by| *by == self.search.sort).unwrap_or(0);
        let from = self.sort_menu.cursor.unwrap_or(current) as isize;
        self.sort_menu.cursor = Some((from + delta).rem_euclid(count) as usize);
        cx.notify();
    }

    fn pick_sort(&mut self, by: SortBy, window: &mut Window, cx: &mut Context<Self>) {
        self.close_sort_menu(window, cx);
        self.set_sort(by, window, cx);
    }

    /// Cambia el orden y lo guarda; la elegida se conserva y queda a la vista.
    fn set_sort(&mut self, by: SortBy, window: &mut Window, cx: &mut Context<Self>) {
        if by == self.search.sort {
            return;
        }
        self.search.sort = by;
        if let Some(paths) = self.source.as_ref().and_then(|s| s.paths()) {
            // Releyendo antes de escribir: los demás ajustes no se pisan.
            settings::save_config(&paths.config_path(), |c| c.meetings_sort = by.as_config().into());
        }
        self.search.scroll.set_offset(point(px(0.), px(0.)));
        self.apply_search(false, cx);
        if let Some(ix) = self.selected {
            self.reveal_row(ix, false);
        }
        // El scroll se aplica al medir: un cuadro más para que el encabezado fijo
        // lo vea (con movimiento reducido nada más pide dibujar).
        cx.on_next_frame(window, |_, window, cx| {
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        });
    }

    /// La fila del chip con la opción de ahora.
    pub(super) fn sort_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.sort_menu.open;
        let chip = gpui_m3::Chip::new("meetings-sort", label(self.search.sort))
            .open(open)
            .on_click(cx.listener(|v, _: &ClickEvent, window, cx| v.toggle_sort_menu(window, cx)));
        let anchor = div()
            .relative()
            .child(
                div()
                    .id("meetings-sort-tip")
                    .when(!open, |el| el.tooltip(crate::hover::tip(t("pill.meetings.list.sort.tooltip"))))
                    .child(chip),
            )
            .when(open, |el| el.child(self.sort_panel(cx)));
        div().flex_none().flex().px(px(8.)).pt(px(8.)).child(anchor).into_any_element()
    }

    fn sort_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut menu = gpui_m3::Menu::new("meetings-sort-menu")
            .origin(Anchor::TopLeft)
            .width(MENU_W)
            .section(t("pill.meetings.list.sort.title"));
        for (n, by) in SortBy::ALL.into_iter().enumerate() {
            let item = gpui_m3::MenuItem::new(("meetings-sort-option", n), label(by))
                .radio(by == self.search.sort)
                .highlighted(self.sort_menu.cursor == Some(n))
                .on_click(cx.listener(move |v, _: &ClickEvent, window, cx| v.pick_sort(by, window, cx)));
            menu = menu.item(
                div()
                    .id(("meetings-sort-over", n))
                    // Con el mouse encima, lo del teclado se apaga: una sola encendida.
                    .on_hover(cx.listener(|v, hovered: &bool, _, cx| {
                        if *hovered && v.sort_menu.cursor.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .child(item),
            );
        }
        let panel = div()
            .id("meetings-sort-panel")
            .key_context(CONTEXT)
            .when_some(self.sort_menu.focus.as_ref(), |el, focus| el.track_focus(focus))
            .on_action(cx.listener(|v, _: &SortPrev, _, cx| v.sort_step(-1, cx)))
            .on_action(cx.listener(|v, _: &SortNext, _, cx| v.sort_step(1, cx)))
            .on_action(cx.listener(|v, _: &SortPick, window, cx| {
                let by = v.sort_menu.cursor.map_or(v.search.sort, |n| SortBy::ALL[n]);
                v.pick_sort(by, window, cx);
            }))
            .on_action(cx.listener(|v, _: &SortClose, window, cx| v.close_sort_menu(window, cx)))
            .occlude()
            .on_mouse_down_out(cx.listener(|v, _, window, cx| {
                v.sort_menu.closed = Some(Instant::now());
                v.close_sort_menu(window, cx);
            }))
            .child(menu);
        div()
            .absolute()
            .top(px(36.))
            .left_0()
            .child(deferred(anchored().anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2))
            .into_any_element()
    }
}
