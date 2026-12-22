//! Cómo se ve el traspaso de reuniones: lo que dice su tarjeta (puro, ver
//! [`card`]) y cómo se dibuja en Ajustes → Mis equipos y en el notch.

use gpui::{div, prelude::*, px, relative, ClickEvent, Context, SharedString, Window};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use crate::computers::{self, PeerRow};
use crate::computers_notch::{ComputersNotch, CARD_MT, SIDE_PAD};
use crate::computers_settings::ComputersPane;
use crate::i18n::{t, tf};
use crate::meetings::settings::{button, row};
use crate::migrate::{self, Preview, Reason, Role, State, View};
use crate::phone_setup::{chip, Ink};

/// Lo que se puede tocar en la tarjeta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Accept,
    /// Ya está todo: contestar que sí para que el otro termine.
    Acknowledge,
    /// Volver a mirar el espacio.
    Recheck,
    Decline,
    Cancel,
    Dismiss,
    /// Desvincular ese equipo (solo en Ajustes, con su confirmación).
    Unlink,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Accept => t("pill.migrate.accept"),
            Action::Acknowledge | Action::Dismiss => t("pill.migrate.ok"),
            Action::Recheck => t("pill.migrate.recheck"),
            Action::Decline => t("pill.migrate.decline"),
            Action::Cancel => t("pill.kvm.cancel"),
            Action::Unlink => t("pill.migrate.unlink"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Action::Accept => "migrate-accept",
            Action::Acknowledge => "migrate-acknowledge",
            Action::Recheck => "migrate-recheck",
            Action::Decline => "migrate-decline",
            Action::Cancel => "migrate-cancel",
            Action::Dismiss => "migrate-dismiss",
            Action::Unlink => "migrate-unlink",
        }
    }

    /// Lo principal va lleno.
    fn primary(self) -> bool {
        matches!(self, Action::Accept | Action::Acknowledge)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub warn: bool,
}

fn line(text: impl Into<String>) -> Line {
    Line { text: text.into(), warn: false }
}

fn warn(text: impl Into<String>) -> Line {
    Line { text: text.into(), warn: true }
}

#[derive(Debug)]
pub struct Card {
    pub title: String,
    pub lines: Vec<Line>,
    /// La barra, de 0 a 1.
    pub progress: Option<f32>,
    pub actions: Vec<Action>,
}

/// «15,4 GB», «38 MB»: lo que pesan las reuniones.
pub fn size_text(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{} GB", computers::decimal_text(bytes as f64 / GB as f64))
    } else if bytes >= MB {
        format!("{} MB", bytes / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// El texto en singular o en plural.
fn counted(n: usize, one: &'static str, many: &'static str) -> String {
    tf(if n == 1 { one } else { many }, &[("n", &n)])
}

/// «12 de 67 · 31,0 MB/s · quedan 7 min».
fn progress_text(done: usize, total: usize, bytes: u64, total_bytes: u64, bps: u64) -> String {
    let mut parts = vec![tf("pill.migrate.progress", &[("done", &done), ("total", &total)])];
    if bps > 0 {
        parts.push(computers::speed_text(bps));
        parts.extend(computers::eta_for(bytes, total_bytes, bps));
    }
    parts.join(" · ")
}

fn fraction(done: usize, total: usize, bytes: u64, total_bytes: u64) -> f32 {
    if total_bytes > 0 {
        (bytes.min(total_bytes) as f64 / total_bytes as f64) as f32
    } else if total > 0 {
        done.min(total) as f32 / total as f32
    } else {
        0.
    }
}

/// «62 pasadas · 5 ya estaban · 1 falló».
fn summary_text(role: Role, passed: usize, already: usize, failed: usize) -> String {
    let mut parts = Vec::new();
    if passed > 0 {
        parts.push(match role {
            Role::Sending => counted(passed, "pill.migrate.passedOne", "pill.migrate.passed"),
            Role::Receiving => counted(passed, "pill.migrate.receivedOne", "pill.migrate.received"),
        });
    }
    if already > 0 {
        parts.push(counted(already, "pill.migrate.wereThereOne", "pill.migrate.wereThere"));
    }
    if failed > 0 {
        parts.push(counted(failed, "pill.migrate.failedOne", "pill.migrate.failed"));
    }
    if parts.is_empty() {
        return t("pill.migrate.nothing").to_string();
    }
    parts.join(" · ")
}

fn ask_card(view: &View) -> Card {
    let ask = view.ask;
    let mut lines = Vec::new();
    let mut actions = Vec::new();
    if ask.arriving == 0 {
        lines.push(line(t("pill.migrate.nothingNew")));
        if view.online {
            actions.push(Action::Acknowledge);
        } else {
            actions.push(Action::Decline);
        }
    } else {
        let size = size_text(ask.bytes);
        let one = ask.arriving == 1;
        let key = if one { "pill.migrate.arrivingOne" } else { "pill.migrate.arriving" };
        lines.push(line(tf(key, &[("n", &ask.arriving), ("size", &size)])));
        if ask.already > 0 {
            lines.push(line(counted(ask.already, "pill.migrate.alreadyOne", "pill.migrate.already")));
        }
        if ask.missing > 0 {
            lines.push(warn(tf("pill.migrate.noSpace", &[("size", &size_text(ask.missing))])));
        }
        if ask.expiring > 0 {
            lines.push(warn(counted(ask.expiring, "pill.migrate.expiringOne", "pill.migrate.expiring")));
        }
        actions.push(Action::Decline);
        // Sin espacio no se puede aceptar.
        if ask.missing > 0 {
            actions.push(Action::Recheck);
        } else if view.online {
            actions.push(Action::Accept);
        }
    }
    if !view.online {
        lines.push(warn(tf("pill.migrate.askOffline", &[("name", &view.name)])));
    }
    Card { title: tf("pill.migrate.askTitle", &[("name", &view.name)]), lines, progress: None, actions }
}

/// Lo que dice la tarjeta del traspaso en cada momento.
pub fn card(view: &View) -> Card {
    if view.role == Role::Receiving && view.state == State::Waiting {
        return ask_card(view);
    }
    let going = || match view.role {
        Role::Sending => tf("pill.migrate.sendingTitle", &[("name", &view.name)]),
        Role::Receiving => tf("pill.migrate.receivingTitle", &[("name", &view.name)]),
    };
    let mut card = Card { title: String::new(), lines: Vec::new(), progress: None, actions: Vec::new() };
    match view.state {
        State::Preparing => {
            card.title = going();
            card.lines.push(line(t("pill.migrate.preparing")));
            card.actions.push(Action::Cancel);
        }
        State::Waiting => {
            card.title = going();
            card.lines.push(line(tf("pill.migrate.waiting", &[("name", &view.name)])));
            card.actions.push(Action::Cancel);
        }
        State::Running { done, total, bytes, total_bytes, bps } => {
            card.title = going();
            card.lines.push(line(progress_text(done, total, bytes, total_bytes, bps)));
            card.progress = Some(fraction(done, total, bytes, total_bytes));
            card.actions.push(Action::Cancel);
        }
        State::Paused { done, total, bytes, total_bytes } => {
            card.title = going();
            card.lines.push(line(t("pill.migrate.paused")));
            // Sin nada pedido todavía, no hay avance que mostrar.
            if total > 0 {
                card.lines.push(line(progress_text(done, total, bytes, total_bytes, 0)));
                card.progress = Some(fraction(done, total, bytes, total_bytes));
            }
            card.actions.push(Action::Cancel);
        }
        State::Done { passed, already, failed } => {
            card.title = t(match view.role {
                Role::Sending => "pill.migrate.sentTitle",
                Role::Receiving => "pill.migrate.receivedTitle",
            })
            .to_string();
            card.lines.push(line(summary_text(view.role, passed, already, failed)));
            if failed > 0 {
                card.lines.push(warn(t(match view.role {
                    Role::Sending => "pill.migrate.retrySender",
                    Role::Receiving => "pill.migrate.retryReceiver",
                })));
            }
            card.actions.push(Action::Dismiss);
            // Ya está todo allá: se ofrece desvincular, sin hacerlo solo.
            if view.role == Role::Sending && failed == 0 && passed + already > 0 {
                card.actions.push(Action::Unlink);
            }
        }
        State::Rejected => {
            card.title = t("pill.migrate.rejectedTitle").to_string();
            card.lines.push(line(tf("pill.migrate.rejected", &[("name", &view.name)])));
            card.actions.push(Action::Dismiss);
        }
        State::Cancelled => {
            card.title = t("pill.migrate.cancelledTitle").to_string();
            card.lines.push(line(t("pill.migrate.again")));
            card.actions.push(Action::Dismiss);
        }
        State::Failed(reason) => {
            card.title = t("pill.migrate.failedTitle").to_string();
            card.lines.push(warn(t(match reason {
                Reason::Read => "pill.migrate.reasonRead",
                Reason::Check => "pill.migrate.reasonCheck",
                Reason::Stopped => "pill.migrate.reasonStopped",
            })));
            card.lines.push(line(t("pill.migrate.again")));
            card.actions.push(Action::Dismiss);
        }
    }
    card
}

/// Si el traspaso a la vista todavía no termina.
pub fn going(view: Option<&View>) -> bool {
    view.is_some_and(|view| matches!(view.state, State::Preparing | State::Waiting | State::Running { .. } | State::Paused { .. }))
}

// --- El dibujo ----------------------------------------------------------------------

/// Antes de empezar: cuántas son, cuánto pesan y con o sin audio.
pub(crate) struct Dialog {
    pub peer: String,
    pub name: String,
    /// `None` mientras se cuentan.
    pub preview: Option<Result<Preview, ()>>,
    pub text_only: bool,
}

fn act(action: Action) {
    match action {
        Action::Accept | Action::Acknowledge => migrate::accept(),
        Action::Recheck => migrate::recheck(),
        Action::Decline | Action::Cancel => migrate::cancel(),
        Action::Dismiss | Action::Unlink => migrate::dismiss(),
    }
}

/// La tarjeta con la ropa de Ajustes, sin fondo: quien la usa la pone en una.
pub(crate) fn pane_block(view: &View, cx: &mut Context<ComputersPane>) -> gpui::AnyElement {
    let scheme = *gpui_m3::Theme::of(cx);
    let card = card(view);
    let peer = view.peer.clone();
    let actions: Vec<gpui::AnyElement> = card
        .actions
        .iter()
        .map(|&action| {
            let peer = peer.clone();
            let click = cx.listener(move |pane: &mut ComputersPane, _: &ClickEvent, _: &mut Window, cx| {
                if action == Action::Unlink {
                    pane.arm_forget(&peer, cx);
                }
                act(action);
                pane.refresh(cx);
            });
            if action.primary() {
                gpui_m3::Button::new(action.id(), action.label())
                    .filled()
                    .size(gpui_m3::ButtonSize::Small)
                    .on_click(click)
                    .into_any_element()
            } else {
                button(action.id().into(), action.label(), click)
            }
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .py(px(12.))
        .child(div().type_emphasized(type_scale::BODY_LARGE).child(card.title))
        .children(card.lines.into_iter().map(|line| {
            div()
                .type_style(type_scale::BODY_MEDIUM)
                .text_color(if line.warn { scheme.error } else { scheme.on_surface_variant })
                .child(line.text)
        }))
        .children(card.progress.map(|value| gpui_m3::LinearProgress::new("migrate-progress", value)))
        .child(div().flex().flex_wrap().items_center().gap(px(8.)).pt(px(2.)).children(actions))
        .into_any_element()
}

/// Lo del traspaso en el acordeón de un equipo: la acción, el diálogo o cómo va.
pub(crate) fn peer_section(
    peer: &PeerRow,
    view: Option<&View>,
    dialog: Option<&Dialog>,
    cx: &mut Context<ComputersPane>,
) -> Option<gpui::AnyElement> {
    if let Some(view) = view.filter(|view| view.role == Role::Sending && view.peer == peer.id) {
        return Some(pane_block(view, cx));
    }
    if !peer.connected {
        return None;
    }
    let title = t("pill.migrate.action");
    if !peer.migrate {
        return Some(row(title, tf("pill.migrate.update", &[("name", &peer.name)]), div()).into_any_element());
    }
    if going(view) {
        return Some(row(title, t("pill.migrate.busy"), div()).into_any_element());
    }
    if let Some(dialog) = dialog.filter(|dialog| dialog.peer == peer.id) {
        return Some(dialog_block(dialog, cx));
    }
    let (id, name) = (peer.id.clone(), peer.name.clone());
    Some(
        row(
            title,
            t("pill.migrate.actionHint"),
            button(
                SharedString::from(format!("migrate-open-{}", peer.id)),
                t("pill.migrate.choose"),
                cx.listener(move |pane: &mut ComputersPane, _: &ClickEvent, _, cx| pane.open_migrate(id.clone(), name.clone(), cx)),
            ),
        )
        .into_any_element(),
    )
}

fn dialog_block(dialog: &Dialog, cx: &mut Context<ComputersPane>) -> gpui::AnyElement {
    let scheme = *gpui_m3::Theme::of(cx);
    let note = |text: String| div().type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface_variant).child(text);
    let mut block = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .py(px(12.))
        .child(div().type_emphasized(type_scale::BODY_LARGE).child(t("pill.migrate.action")));
    let close = button(
        "migrate-close".into(),
        t("pill.kvm.cancel"),
        cx.listener(|pane: &mut ComputersPane, _: &ClickEvent, _, cx| pane.close_migrate(cx)),
    );
    let mut send = None;
    match &dialog.preview {
        None => block = block.child(note(t("pill.migrate.counting").to_string())),
        Some(Err(())) => block = block.child(note(t("pill.migrate.reasonRead").to_string())),
        Some(Ok(preview)) if preview.count == 0 => block = block.child(note(t("pill.migrate.none").to_string())),
        Some(Ok(preview)) => {
            let count = counted(preview.count, "pill.migrate.countOne", "pill.migrate.count");
            let pane = cx.entity().downgrade();
            block = block
                .child(note(format!("{count}. {}", t("pill.migrate.actionHint"))))
                .child(
                    gpui_m3::SegmentedButtons::new(
                        "migrate-scope",
                        [
                            gpui_m3::Segment::label(tf("pill.migrate.withAudio", &[("size", &size_text(preview.full))])),
                            gpui_m3::Segment::label(tf("pill.migrate.textOnly", &[("size", &size_text(preview.text))])),
                        ],
                        usize::from(dialog.text_only),
                    )
                    .sliding(crate::theme::sliding_segments())
                    .on_change(move |ix, _, cx| {
                        let _ = pane.update(cx, |pane, cx| pane.set_migrate_text_only(ix == 1, cx));
                    }),
                )
                .child(note(t("pill.migrate.textOnlyHint").to_string()));
            send = Some(
                gpui_m3::Button::new("migrate-send", t("pill.migrate.send"))
                    .filled()
                    .size(gpui_m3::ButtonSize::Small)
                    .on_click(cx.listener(|pane: &mut ComputersPane, _: &ClickEvent, _, cx| pane.send_migrate(cx))),
            );
        }
    }
    block
        .child(div().flex().flex_wrap().items_center().gap(px(8.)).pt(px(2.)).child(close).children(send))
        .into_any_element()
}

/// Las medidas de la tarjeta en el notch: altos fijos, para que el panel sepa
/// cuánto crecer.
const NOTCH_PAD: f32 = 8.0;
const NOTCH_GAP: f32 = 6.0;
const NOTCH_TITLE_H: f32 = 16.0;
const NOTCH_ROW_H: f32 = 15.0;
const NOTCH_BAR_H: f32 = 4.0;
const NOTCH_CHIPS_H: f32 = 24.0;
/// Las letras que caben en un renglón del notch, con holgura.
const NOTCH_ROW_CHARS: usize = 56;

fn rows(text: &str) -> usize {
    text.chars().count().div_ceil(NOTCH_ROW_CHARS).max(1)
}

/// En el notch no se desvincula: la confirmación está en Ajustes.
fn notch_model(view: &View) -> Card {
    let mut card = card(view);
    card.actions.retain(|action| *action != Action::Unlink);
    card
}

fn inner_height(card: &Card) -> f32 {
    let lines: f32 = card.lines.iter().map(|line| NOTCH_GAP + rows(&line.text) as f32 * NOTCH_ROW_H).sum();
    let bar = if card.progress.is_some() { NOTCH_GAP + NOTCH_BAR_H } else { 0. };
    2. * NOTCH_PAD + NOTCH_TITLE_H + lines + bar + NOTCH_GAP + NOTCH_CHIPS_H
}

/// Lo que aporta la tarjeta al alto del notch (con su margen de arriba).
pub(crate) fn notch_height(view: &View) -> f32 {
    inner_height(&notch_model(view)) + CARD_MT
}

pub(crate) fn notch_card(view: &View, c: Ink, cx: &mut Context<ComputersNotch>) -> gpui::AnyElement {
    let card = notch_model(view);
    let height = inner_height(&card);
    let (track, fill) = crate::pill_look::content_scheme()
        .map_or((c.text.opacity(0.14), c.text), |s| (s.secondary_container, s.primary));
    let actions = card.actions.iter().map(|&action| {
        chip(
            action.id(),
            None,
            action.label(),
            action.primary(),
            false,
            c,
            cx.listener(move |view: &mut ComputersNotch, _: &ClickEvent, _: &mut Window, cx| {
                act(action);
                view.refresh(cx);
            }),
        )
        .into_any_element()
    });
    let actions: Vec<gpui::AnyElement> = actions.collect();
    div()
        .h(px(height))
        .flex_none()
        .overflow_hidden()
        .mx(px(SIDE_PAD))
        .mt(px(CARD_MT))
        .px(px(10.))
        .py(px(NOTCH_PAD))
        .flex()
        .flex_col()
        .gap(px(NOTCH_GAP))
        .rounded(px(14.))
        .bg(c.text.opacity(0.08))
        .child(
            div()
                .h(px(NOTCH_TITLE_H))
                .flex_none()
                .truncate()
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(card.title),
        )
        .children(card.lines.into_iter().map(|line| {
            div()
                .h(px(rows(&line.text) as f32 * NOTCH_ROW_H))
                .flex_none()
                .overflow_hidden()
                .text_size(px(11.))
                .line_height(px(NOTCH_ROW_H))
                .text_color(if line.warn { c.danger } else { c.muted })
                .child(line.text)
        }))
        .children(card.progress.map(|value| {
            div()
                .h(px(NOTCH_BAR_H))
                .flex_none()
                .rounded_full()
                .overflow_hidden()
                .bg(track)
                .child(div().h_full().w(relative(value.clamp(0., 1.))).rounded_full().bg(fill))
        }))
        .child(div().h(px(NOTCH_CHIPS_H)).flex_none().flex().items_center().gap(px(6.)).children(actions))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::Ask;

    fn view(role: Role, state: State, ask: Ask) -> View {
        View { role, peer: "pc".into(), name: "LENOVO".into(), state, ask, online: true }
    }

    fn asking(ask: Ask) -> View {
        view(Role::Receiving, State::Waiting, ask)
    }

    fn all(card: &Card) -> String {
        card.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn el_peso_se_dice_en_la_unidad_que_se_entiende() {
        assert!(size_text(15 * 1024 * 1024 * 1024).ends_with(" GB"));
        assert!(size_text(15 * 1024 * 1024 * 1024).starts_with("15"));
        assert_eq!(size_text(38 * 1024 * 1024), "38 MB");
        assert_eq!(size_text(1500), "2 KB");
        assert_eq!(size_text(0), "0 KB");
    }

    #[test]
    fn la_oferta_dice_cuantas_llegan_cuantas_estan_y_cuanto_pesan() {
        let card = card(&asking(Ask { arriving: 55, already: 12, bytes: 3 << 30, ..Ask::default() }));
        assert!(card.title.contains("LENOVO"));
        let text = all(&card);
        assert!(text.contains("55") && text.contains("12") && text.contains("GB"), "{text}");
        assert_eq!(card.actions, [Action::Decline, Action::Accept]);
    }

    #[test]
    fn sin_espacio_no_se_puede_recibir() {
        let card = card(&asking(Ask { arriving: 1, bytes: 10, missing: 2 << 30, ..Ask::default() }));
        assert!(card.lines.iter().any(|l| l.warn && l.text.contains("GB")));
        assert_eq!(card.actions, [Action::Decline, Action::Recheck]);
    }

    #[test]
    fn la_limpieza_automatica_se_avisa_antes_de_recibir() {
        let card = card(&asking(Ask { arriving: 20, expiring: 9, ..Ask::default() }));
        let warning = card.lines.iter().find(|l| l.warn).expect("aviso");
        assert!(warning.text.contains('9') && warning.text.contains(Action::Accept.label()), "{}", warning.text);
    }

    #[test]
    fn con_todo_ya_aqui_solo_queda_decir_listo() {
        let card = card(&asking(Ask { already: 67, ..Ask::default() }));
        assert_eq!(card.actions, [Action::Acknowledge]);
    }

    #[test]
    fn sin_conexion_no_se_ofrece_recibir() {
        let mut view = asking(Ask { arriving: 2, ..Ask::default() });
        view.online = false;
        assert_eq!(card(&view).actions, [Action::Decline]);
    }

    #[test]
    fn el_avance_dice_cuantas_van_y_la_barra_sigue_a_los_bytes() {
        let state = State::Running { done: 12, total: 67, bytes: 50, total_bytes: 200, bps: 10 };
        let card = card(&view(Role::Sending, state, Ask::default()));
        assert!(all(&card).contains("12") && all(&card).contains("67"));
        assert_eq!(card.progress, Some(0.25));
        assert_eq!(card.actions, [Action::Cancel]);
    }

    #[test]
    fn al_terminar_se_ofrece_desvincular_solo_si_paso_todo() {
        let done = |role, failed| card(&view(role, State::Done { passed: 62, already: 5, failed }, Ask::default()));
        assert_eq!(done(Role::Sending, 0).actions, [Action::Dismiss, Action::Unlink]);
        assert_eq!(done(Role::Sending, 1).actions, [Action::Dismiss]);
        assert_eq!(done(Role::Receiving, 0).actions, [Action::Dismiss]);
        let text = all(&done(Role::Sending, 1));
        assert!(text.contains("62") && text.contains('5') && text.contains('1'), "{text}");
    }

    #[test]
    fn cortado_o_fallido_se_dice_que_solo_pasa_lo_que_falta() {
        let again = t("pill.migrate.again");
        for state in [State::Cancelled, State::Failed(Reason::Stopped), State::Failed(Reason::Read)] {
            assert!(all(&card(&view(Role::Sending, state, Ask::default()))).contains(again), "{state:?}");
        }
    }

    #[test]
    fn el_alto_del_notch_crece_con_los_renglones() {
        let short = asking(Ask { arriving: 2, ..Ask::default() });
        let long = asking(Ask { arriving: 2, expiring: 2, missing: 5, ..Ask::default() });
        assert!(notch_height(&long) > notch_height(&short));
    }
}
