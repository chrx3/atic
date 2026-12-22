//! El ahorro de espacio en Reuniones (`storage_saver.rs`): la tarjeta
//! «Ahorraste…» arriba de la lista y, mientras la tanda corre, una línea con
//! cuánto va.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, Window};
use gpui_m3::theme::corner;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use super::MeetingsView;
use crate::i18n::{t, tf};
use crate::migrate_ui::size_text;
use crate::storage_saver::{self, plan, Progress, Snapshot};

/// Lo que tarda el número en subir.
const COUNT: Duration = Duration::from_millis(900);

/// Cuándo empezó a subir el número de esta tarjeta (la distingue lo ya
/// contado): sube una sola vez, aunque la ventana se cierre y se vuelva a abrir.
static REVEALED: Mutex<Option<(u64, Instant)>> = Mutex::new(None);

/// Por dónde va la subida, de 0 a 1.
fn revealed(announced: u64) -> f32 {
    let mut slot = REVEALED.lock().unwrap_or_else(|e| e.into_inner());
    let since = match *slot {
        Some((of, at)) if of == announced => at,
        _ => {
            let now = Instant::now();
            *slot = Some((announced, now));
            now
        }
    };
    (since.elapsed().as_secs_f32() / COUNT.as_secs_f32()).min(1.)
}

/// El número que sube, siempre en la unidad en la que va a quedar.
fn rising_size(total: u64, t: f32) -> String {
    const GB: u64 = 1 << 30;
    let now = plan::count_up(total, t);
    if total >= GB {
        format!("{} GB", crate::computers::decimal_text(now as f64 / GB as f64))
    } else {
        size_text(now)
    }
}

impl MeetingsView {
    /// Mira cada segundo si el ahorro tiene algo nuevo que mostrar.
    pub(super) fn follow_savings(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            let mut seen = storage_saver::version();
            let mut moved = storage_saver::snapshot().moved;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = view.update(cx, |view, cx| {
                    let now = storage_saver::version();
                    if now == seen {
                        return;
                    }
                    seen = now;
                    let snapshot = storage_saver::snapshot();
                    if snapshot.moved != moved {
                        moved = snapshot.moved;
                        view.forget_moved_tracks();
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Lo que va arriba de la lista; `None` si no hay nada que contar.
    pub(super) fn savings_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let snapshot = storage_saver::snapshot();
        let show = plan::show_card(snapshot.saved, snapshot.announced, snapshot.progress.is_some());
        let card = show.then(|| announcement(&snapshot, window, cx));
        let line = snapshot.progress.map(|progress| progress_line(progress, cx));
        if card.is_none() && line.is_none() {
            return None;
        }
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(8.))
                .pt(px(8.))
                .children(card)
                .children(line)
                .into_any_element(),
        )
    }
}

/// La tarjeta: cuánto se ahorró, en grande, y «Listo».
fn announcement(snapshot: &Snapshot, window: &mut Window, cx: &mut Context<MeetingsView>) -> AnyElement {
    let s = *gpui_m3::Theme::of(cx);
    let t_now = if gpui_m3::MotionSettings::get(cx).reduced { 1. } else { revealed(snapshot.announced) };
    if t_now < 1. {
        // Menos de un segundo, y se corta solo.
        gpui_m3::motion::request_animation_frame(window);
    }
    // La tarjeta entra en el primer tercio de la subida.
    let enter = 1. - (1. - (t_now * 3.).min(1.)).powi(3);
    let (line, note) = if snapshot.meetings > 0 {
        let key = if snapshot.meetings == 1 { "pill.storage.meetingsOne" } else { "pill.storage.meetings" };
        let size = size_text(snapshot.meetings_bytes);
        (tf(key, &[("n", &snapshot.meetings), ("size", &size)]), t("pill.storage.sameAudio"))
    } else {
        (t("pill.storage.images").to_string(), t("pill.storage.sameImages"))
    };
    div()
        .relative()
        .top(px((1. - enter) * 8.))
        .opacity(enter)
        .p(px(20.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .rounded(corner::XL)
        .bg(s.primary_container)
        .text_color(s.on_primary_container)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    gpui_m3::Shape::new(gpui_m3::ShapeName::Cookie9)
                        .size(px(40.))
                        .color(s.primary)
                        .child(svg().path("icons/check.svg").size(px(18.)).text_color(s.on_primary)),
                )
                .child(div().type_emphasized(type_scale::TITLE_MEDIUM).child(t("pill.storage.saved"))),
        )
        .child(div().type_emphasized(type_scale::DISPLAY_SMALL).child(rising_size(snapshot.saved, t_now)))
        .child(div().type_style(type_scale::BODY_MEDIUM).child(line))
        .child(div().pt(px(4.)).type_style(type_scale::BODY_SMALL).child(note))
        .child(
            div().pt(px(12.)).flex().justify_end().child(
                gpui_m3::Button::new("storage-saved-done", t("pill.storage.done"))
                    .filled()
                    .size(gpui_m3::ButtonSize::Small)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        storage_saver::dismiss();
                        cx.notify();
                    })),
            ),
        )
        .into_any_element()
}

/// La línea discreta mientras la tanda corre.
fn progress_line(progress: Progress, cx: &mut Context<MeetingsView>) -> AnyElement {
    let s = *gpui_m3::Theme::of(cx);
    let fraction = plan::fraction(progress.done, progress.total);
    let label = if progress.paused {
        t("pill.storage.paused").to_string()
    } else {
        tf("pill.storage.progress", &[("pct", &((fraction * 100.) as u32))])
    };
    div()
        .px(px(8.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().type_style(type_scale::BODY_SMALL).text_color(s.on_surface_variant).child(label))
        .child(gpui_m3::LinearProgress::new("storage-progress", fraction).height(px(4.)))
        .into_any_element()
}
