//! El vistazo de Reuniones en la pill: lo que se ve al quedarse sobre la
//! herramienta, y cambia con lo que esté pasando.
//!
//! - **Sin grabar**: «Grabar» (o «Llamada en Teams · Grabar» si se detectó
//!   una), el aviso de la última grabación y las últimas reuniones con su
//!   estado. Una reunión transcrita ofrece «Resumir»; una grabada sin
//!   transcribir, «Transcribir».
//! - **Grabando**: el cronómetro, un medidor por pista (así se ve al tiro si
//!   una quedó muda), la última frase de los subtítulos y «Detener».
//!
//! El alto se calcula con las mismas filas que se dibujan (`peek_height`),
//! para que el notch se estire justo lo que mide.

use std::rc::Rc;

use atic_core::{Recording, RecordingStatus};
use gpui::{div, prelude::*, px, rgb, AnyElement, App, Entity, Hsla, MouseButton, SharedString};

use super::pipeline::Job;
use super::recorder::{stopwatch, Stage, Studio};
use crate::hover::HoverExt;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use crate::i18n::{t, tf};

const SIDE: f32 = 14.0;
const ACTION_H: f32 = 40.0;
const HEAD_H: f32 = 30.0;
const METER_ROW_H: f32 = 18.0;
const CAPTION_H: f32 = 22.0;
const NOTICE_H: f32 = 36.0;
const CONFIRM_TEXT_H: f32 = 36.0;
const ROW_H: f32 = 42.0;
const EMPTY_H: f32 = 30.0;
const SEGMENTS: usize = 16;

/// La ayuda junto al título del vistazo.
pub fn meet_tool_hint() -> &'static str {
    t("pill.meetings.pill.toolHint")
}

/// Qué hacer al tocar una reunión de la lista (su id).
pub type OpenMeeting = Rc<dyn Fn(String, &mut App)>;

const RED: u32 = super::RED;
const BLUE: u32 = super::BLUE;
const LILAC: u32 = super::LILAC;

/// El alto del cuerpo del vistazo, con las mismas filas que `peek_body`.
pub fn peek_height(studio: &Studio) -> f32 {
    match studio.stage() {
        Stage::Recording => {
            let caption = studio.captions(1).is_some() || studio.live_note().is_some();
            HEAD_H + METER_ROW_H * 2.0 + 6.0 + if caption { CAPTION_H } else { 0.0 } + ACTION_H
        }
        Stage::Starting | Stage::Stopping => HEAD_H,
        Stage::Confirm => CONFIRM_TEXT_H + ACTION_H,
        Stage::Idle if !studio.can_record() => EMPTY_H,
        Stage::Idle => {
            let notice = if studio.notice().is_some() { NOTICE_H } else { 0.0 };
            let rows = studio.recent().len();
            let list = if rows == 0 { EMPTY_H } else { rows as f32 * ROW_H };
            ACTION_H + notice + list
        }
    }
}

/// Colores del vistazo, los de la pill.
#[derive(Clone, Copy)]
pub struct Ink {
    pub text: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
}

/// El cuerpo del vistazo y del panel del notch. Los botones mandan a la
/// grabadora; tocar una reunión hace `open` (en los dos, su resumen en el
/// notch).
pub fn body_with(studio: &Entity<Studio>, ink: Ink, open: OpenMeeting, cx: &mut App) -> AnyElement {
    let s = studio.read(cx);
    let body = div().flex().flex_col().w_full();
    match s.stage() {
        Stage::Recording => recording(studio, s, ink, body).into_any_element(),
        Stage::Starting | Stage::Stopping => {
            let label = if s.stage() == Stage::Starting { t("pill.meetings.pill.openingAudio") } else { t("pill.meetings.pill.saving") };
            body.child(head_row(label, s.elapsed().map(stopwatch), 1.0, ink)).into_any_element()
        }
        Stage::Confirm => {
            let message = s.confirm_message().unwrap_or_default().to_string();
            let (go, cancel) = (studio.clone(), studio.clone());
            body.child(
                div()
                    .h(px(CONFIRM_TEXT_H))
                    .px(px(SIDE))
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .text_color(ink.muted)
                    .overflow_hidden()
                    .child(SharedString::from(message)),
            )
            .child(
                actions_row()
                    .child(button("meet-bt-go", t("pill.meetings.pill.recordAnyway"), true, ink, move |cx| {
                        go.update(cx, |s, cx| s.start_recording(true, cx))
                    }))
                    .child(button("meet-bt-cancel", t("pill.settings.cancel"), false, ink, move |cx| {
                        cancel.update(cx, |s, cx| s.cancel_confirm(cx))
                    })),
            )
            .into_any_element()
        }
        Stage::Idle if !s.can_record() => body
            .child(empty_row(t("pill.meetings.notch.noDataText"), ink))
            .into_any_element(),
        Stage::Idle => idle(studio, s, ink, body, open).into_any_element(),
    }
}

fn recording(studio: &Entity<Studio>, s: &Studio, ink: Ink, body: gpui::Div) -> gpui::Div {
    let ((mic, system), tracks) = s.levels().unwrap_or(((0.0, 0.0), super::recorder::Tracks { mic: false, system: false }));
    let caption = s
        .captions(1)
        .and_then(|(lines, partial, _)| partial.or_else(|| lines.last().cloned()))
        .map(|line| (line.me, line.text));
    let line = super::recorder::card_line(s.live_warning(), caption, s.live_note());
    let stop = studio.clone();
    body.child(head_row(t("pill.meetings.pill.recording"), s.elapsed().map(stopwatch), s.pulse(), ink))
        .child(
            div()
                .px(px(SIDE))
                .pb(px(6.))
                .flex()
                .flex_col()
                .child(meter(t("page.meetings.me"), mic, tracks.mic, BLUE, ink))
                .child(meter(t("pill.meetings.pill.others"), system, tracks.system, LILAC, ink)),
        )
        .when_some(line, |el, (who, text)| {
            let who = match who {
                Some(true) => t("page.meetings.me"),
                Some(false) => t("page.meetings.others"),
                None => "",
            };
            el.child(
                div()
                    .h(px(CAPTION_H))
                    .px(px(SIDE))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.5))
                    .when(!who.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(px(10.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hsla(if who == t("page.meetings.me") { BLUE } else { LILAC }))
                                .child(who),
                        )
                    })
                    .child(div().flex_1().min_w_0().truncate().text_color(ink.muted).child(SharedString::from(text))),
            )
        })
        .child(actions_row().child(button("meet-stop", t("pill.meetings.pill.stop"), true, ink, move |cx| {
            stop.update(cx, |s, cx| s.stop_recording(cx))
        })))
}

fn idle(studio: &Entity<Studio>, s: &Studio, ink: Ink, body: gpui::Div, open: OpenMeeting) -> gpui::Div {
    let call = s.call();
    let start = studio.clone();
    let label = match &call {
        Some(call) => tf("pill.meetings.pill.callRecord", &[("provider", &call.provider)]),
        None => t("pill.meetings.pill.record").to_string(),
    };
    let mut body = body.child(
        actions_row().child(button_owned("meet-record", label, true, ink, move |cx| {
            start.update(cx, |s, cx| s.start_recording(false, cx))
        })),
    );
    if let Some((text, error)) = s.notice() {
        let dismiss = studio.clone();
        body = body.child(
            div()
                .id("meet-notice")
                .h(px(NOTICE_H))
                .px(px(SIDE))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    dismiss.update(cx, |s, cx| s.dismiss_notice(cx));
                })
                .child(div().size(px(6.)).flex_none().rounded_full().bg(hsla(if error { RED } else { super::AMBER })))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(ink.muted)
                        .overflow_hidden()
                        .child(SharedString::from(text.to_string())),
                ),
        );
    }
    let recent = s.recent().to_vec();
    if recent.is_empty() {
        return body.child(empty_row(t("pill.meetings.pill.empty"), ink));
    }
    for (i, (rec, line)) in recent.into_iter().enumerate() {
        body = body.child(meeting_row(studio, s, i, rec, line, ink, open.clone()));
    }
    body
}

/// Una reunión reciente: título, estado (o la primera línea del resumen) y
/// lo que se puede hacer con ella.
fn meeting_row(
    studio: &Entity<Studio>,
    s: &Studio,
    i: usize,
    rec: Recording,
    line: Option<String>,
    ink: Ink,
    open: OpenMeeting,
) -> impl IntoElement {
    let (detail, action) = row_status(s, &rec, line);
    let id = rec.id.clone();
    let run = studio.clone();
    let action_id = rec.id.clone();
    div()
        .id(("meet-row", i))
        .h(px(ROW_H))
        .mx(px(6.))
        .px(px(SIDE - 6.0))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(10.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            open(id.clone(), cx);
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(ink.text)
                        .child(SharedString::from(rec.title.clone())),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(10.5))
                        .text_color(ink.faint)
                        .child(SharedString::from(detail)),
                ),
        )
        .children(action.map(|(label, job)| {
            button(
                SharedString::from(format!("meet-act-{i}")),
                label,
                false,
                ink,
                move |cx| {
                    let id = action_id.clone();
                    run.update(cx, |s, cx| match job {
                        Job::Transcribe => s.transcribe(id, cx),
                        Job::Summarize => s.summarize(id, cx),
                    })
                },
            )
        }))
        .hover_bg(("meet-row-fx", i), ink.text.opacity(0.0), ink.text.opacity(0.06))
}

/// Lo que dice una reunión bajo su título y la acción que ofrece (si hay una).
pub(super) fn row_status(s: &Studio, rec: &Recording, line: Option<String>) -> (String, Option<(&'static str, Job)>) {
    match (s.job(&rec.id), rec.status) {
        (Some((Job::Transcribe, _)), _) if super::pipeline::queued(&rec.id) => (t("pill.meetings.queue.waiting").into(), None),
        (Some((Job::Transcribe, p)), _) => (tf("pill.meetings.pill.transcribingPct", &[("pct", &(p * 100.0).round())]), None),
        (Some((Job::Summarize, _)), _) => (t("pill.meetings.pill.summarizing").into(), None),
        (None, RecordingStatus::Transcribing) => (t("pill.meetings.pill.transcribing").into(), None),
        (None, RecordingStatus::Summarizing) => (t("pill.meetings.pill.summarizing").into(), None),
        (None, RecordingStatus::Recorded) => (duration(rec.duration_secs), Some((t("page.meetings.transcribe"), Job::Transcribe))),
        (None, RecordingStatus::Transcribed) => (t("page.meetings.status.transcribed").into(), Some((t("page.meetings.summarize"), Job::Summarize))),
        (None, RecordingStatus::Summarized) => (line.unwrap_or_else(|| t("page.meetings.status.summarized").into()), None),
        (None, RecordingStatus::Error) => (t("pill.meetings.pill.transcribeFailed").into(), Some((t("pill.meetingsSettings.retry"), Job::Transcribe))),
    }
}

pub(crate) fn head_row(label: &'static str, clock: Option<String>, pulse: f32, ink: Ink) -> impl IntoElement {
    div()
        .h(px(HEAD_H))
        .px(px(SIDE))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(div().size(px(8.)).flex_none().rounded_full().bg(hsla(RED).opacity(pulse)))
        .child(div().flex_1().text_size(px(12.)).text_color(ink.text).child(label))
        .children(clock.map(|clock| {
            div()
                .font_family(crate::fonts::MONO)
                .text_size(px(15.))
                .text_color(ink.text)
                .child(clock)
        }))
}

/// Un medidor plano por segmentos; sin pista, «No se graba».
fn meter(label: &'static str, level: f32, on: bool, color: u32, ink: Ink) -> impl IntoElement {
    let lit = if on { (level * SEGMENTS as f32).round() as usize } else { 0 };
    let row = div()
        .h(px(METER_ROW_H))
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .w(px(62.))
                .flex_none()
                .text_size(px(11.))
                .text_color(if on { ink.muted } else { ink.faint })
                .child(label),
        );
    if !on {
        return row.child(div().flex_1().text_size(px(11.)).text_color(ink.faint).child(t("pill.meetings.pill.notRecorded")));
    }
    row.child(div().flex_1().flex().items_center().gap(px(2.)).children((0..SEGMENTS).map(|n| {
        div()
            .flex_1()
            .h(px(5.))
            .rounded(px(2.5))
            .bg(if n < lit { hsla(color) } else { ink.text.opacity(0.08) })
    })))
}

pub(crate) fn actions_row() -> gpui::Div {
    div().h(px(ACTION_H)).px(px(SIDE)).flex().items_center().gap(px(8.))
}

fn empty_row(text: &'static str, ink: Ink) -> impl IntoElement {
    div()
        .h(px(EMPTY_H))
        .px(px(SIDE))
        .flex()
        .items_center()
        .text_size(px(11.5))
        .text_color(ink.faint)
        .child(text)
}

pub(crate) fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    primary: bool,
    ink: Ink,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    button_owned(id, label.to_string(), primary, ink, on_click)
}

/// Un botón de píldora; el principal lleva el punto rojo de grabar.
fn button_owned(
    id: impl Into<gpui::ElementId>,
    label: String,
    primary: bool,
    ink: Ink,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    let id = id.into();
    let red = hsla(RED);
    let (rest, over) = if primary {
        (red.opacity(0.18), red.opacity(0.28))
    } else {
        (ink.text.opacity(0.08), ink.text.opacity(0.14))
    };
    div()
        .id(id.clone())
        .h(px(28.))
        .px(px(13.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .rounded(px(14.))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(ink.text)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            on_click(cx);
        })
        .when(primary, |el| el.child(div().size(px(7.)).rounded_full().bg(red)))
        .child(SharedString::from(label))
        .hover_bg(gpui::ElementId::Name(format!("{id}-fx").into()), rest, over)
}

/// «12 min» o «1 h 05 min».
pub(super) fn duration(secs: i64) -> String {
    let minutes = (secs.max(0) + 30) / 60;
    if minutes < 60 {
        format!("{} min", minutes.max(1))
    } else {
        format!("{} h {:02} min", minutes / 60, minutes % 60)
    }
}

fn hsla(color: u32) -> Hsla {
    rgb(color).into()
}

// --- M3 Expressive ------------------------------------------------------------

/// En M3 Expressive, sin grabar, la última reunión va en una tarjeta destacada.
const FEATURED_H: f32 = 64.0;
const FEATURED_GAP: f32 = 6.0;

/// El alto del vistazo en M3 Expressive (`body_m3`): como `peek_height`, con la
/// tarjeta destacada en vez de la primera fila.
pub fn peek_height_m3(studio: &Studio) -> f32 {
    match studio.stage() {
        Stage::Idle if studio.can_record() => {
            let notice = if studio.notice().is_some() { NOTICE_H } else { 0.0 };
            let rows = studio.recent().len();
            let list = if rows == 0 { EMPTY_H } else { FEATURED_H + FEATURED_GAP + (rows - 1) as f32 * ROW_H };
            ACTION_H + notice + list
        }
        _ => peek_height(studio),
    }
}

/// El cuerpo del vistazo en M3 Expressive. Sin grabar: «Grabar» como botón
/// lleno, la última reunión en una tarjeta destacada (su forma en el contenedor
/// primario si ya tiene resumen) y las demás en filas. Grabando, confirmando o
/// guardando, el de siempre con los colores del esquema. El panel del notch
/// sigue con `body_with`.
pub fn body_m3(studio: &Entity<Studio>, scheme: gpui_m3::Scheme, open: OpenMeeting, cx: &mut App) -> AnyElement {
    let ink = Ink { text: scheme.on_surface, muted: scheme.on_surface_variant, faint: scheme.on_surface_variant };
    let idle = {
        let s = studio.read(cx);
        s.stage() == Stage::Idle && s.can_record()
    };
    if !idle {
        return body_with(studio, ink, open, cx);
    }
    let s = studio.read(cx);
    let label = match &s.call() {
        Some(call) => tf("pill.meetings.pill.callRecord", &[("provider", &call.provider)]),
        None => t("pill.meetings.pill.record").to_string(),
    };
    let start = studio.clone();
    let record = crate::hover::hover_fx_cx("meet-record-m3", move |h, window, cx| {
        let radius = crate::hover::m3_press_radius(h, 18.0, 10.0, window, cx);
        div()
            .id("meet-record")
            .h(px(36.))
            .pl(px(14.))
            .pr(px(18.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .rounded(px(radius))
            .bg(crate::hover::m3_layer(scheme.primary, scheme.on_primary, h))
            .text_color(scheme.on_primary)
            .type_style(type_scale::LABEL_LARGE)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                start.update(cx, |s, cx| s.start_recording(false, cx));
            })
            .child(div().size(px(10.)).flex_none().rounded_full().bg(hsla(RED)))
            .child(SharedString::from(label))
            .into_any_element()
    });
    let mut body = div().flex().flex_col().w_full().child(actions_row().child(record));
    if let Some((text, error)) = s.notice() {
        let dismiss = studio.clone();
        body = body.child(
            div()
                .id("meet-notice")
                .h(px(NOTICE_H))
                .px(px(SIDE))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    dismiss.update(cx, |s, cx| s.dismiss_notice(cx));
                })
                .child(div().size(px(6.)).flex_none().rounded_full().bg(if error { scheme.error } else { scheme.warning }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .type_style(type_scale::BODY_SMALL)
                        .text_color(scheme.on_surface_variant)
                        .overflow_hidden()
                        .child(SharedString::from(text.to_string())),
                ),
        );
    }
    let recent = s.recent().to_vec();
    if recent.is_empty() {
        return body.child(empty_row(t("pill.meetings.pill.empty"), ink)).into_any_element();
    }
    for (i, (rec, line)) in recent.into_iter().enumerate() {
        body = if i == 0 {
            body.child(featured_row(studio, s, rec, line, scheme, open.clone()))
        } else {
            body.child(meeting_row(studio, s, i, rec, line, ink, open.clone()))
        };
    }
    body.into_any_element()
}

/// La última reunión, destacada: su forma (galleta si ya tiene resumen), el
/// título y su estado, y la acción que ofrece como botón tonal. Un clic abre su
/// resumen, como las filas.
fn featured_row(
    studio: &Entity<Studio>,
    s: &Studio,
    rec: Recording,
    line: Option<String>,
    scheme: gpui_m3::Scheme,
    open: OpenMeeting,
) -> impl IntoElement {
    let (detail, action) = row_status(s, &rec, line);
    let done = rec.status == RecordingStatus::Summarized;
    let id = rec.id.clone();
    let title = SharedString::from(rec.title.clone());
    let action = action.map(|(label, job)| (label, job, studio.clone(), rec.id.clone()));
    div().px(px(SIDE)).pb(px(FEATURED_GAP)).child(crate::hover::hover_fx_cx("meet-featured", move |h, window, cx| {
        let radius = crate::hover::m3_press_radius(h, 20.0, 12.0, window, cx);
        let (shape_bg, shape_fg) = if done {
            (scheme.primary_container, scheme.on_primary_container)
        } else {
            (scheme.tertiary_container, scheme.on_tertiary_container)
        };
        div()
            .id("meet-featured-card")
            .h(px(FEATURED_H))
            .pl(px(12.))
            .pr(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(radius))
            .bg(crate::hover::m3_layer(scheme.surface_container_highest, scheme.on_surface, h))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                open(id.clone(), cx);
            })
            .child(
                gpui_m3::Shape::new(if done { gpui_m3::ShapeName::Cookie9 } else { gpui_m3::ShapeName::Circle })
                    .size(px(40.))
                    .color(shape_bg)
                    .child(gpui::svg().path("icons/audio-lines.svg").size(px(18.)).text_color(shape_fg)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().type_emphasized(type_scale::TITLE_SMALL).text_color(scheme.on_surface).child(title))
                    .child(div().truncate().type_style(type_scale::BODY_SMALL).text_color(scheme.on_surface_variant).child(SharedString::from(detail))),
            )
            .children(action.map(|(label, job, run, action_id)| {
                crate::hover::hover_fx_cx("meet-featured-act", move |h, window, cx| {
                    let radius = crate::hover::m3_press_radius(h, 16.0, 8.0, window, cx);
                    div()
                        .id("meet-featured-act-btn")
                        .h(px(32.))
                        .px(px(14.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded(px(radius))
                        .bg(crate::hover::m3_layer(scheme.secondary_container, scheme.on_secondary_container, h))
                        .text_color(scheme.on_secondary_container)
                        .type_style(type_scale::LABEL_LARGE)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let id = action_id.clone();
                            run.update(cx, |s, cx| match job {
                                Job::Transcribe => s.transcribe(id, cx),
                                Job::Summarize => s.summarize(id, cx),
                            })
                        })
                        .child(label)
                        .into_any_element()
                })
            }))
            .into_any_element()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_duracion_se_redondea_al_minuto() {
        assert_eq!(duration(0), "1 min");
        assert_eq!(duration(12 * 60 + 20), "12 min");
        assert_eq!(duration(65 * 60), "1 h 05 min");
    }
}
