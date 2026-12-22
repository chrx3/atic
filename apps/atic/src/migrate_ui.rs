//! Cómo se ve el traspaso de datos: lo que dice su tarjeta (puro, ver [`card`]),
//! qué se elige llevar (lo comparte la copia en carpeta, `backup_ui.rs`) y cómo se
//! dibuja en Ajustes → Mis equipos y en el notch.

use atic_core::migrate::{Scope, Selection};
use gpui::{div, prelude::*, px, relative, App, ClickEvent, Context, SharedString, Window};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use crate::computers::{self, PeerRow};
use crate::computers_notch::{ComputersNotch, CARD_MT, SIDE_PAD};
use crate::computers_settings::ComputersPane;
use crate::i18n::{t, tf};
use crate::meetings::settings::{button, row, switch};
use crate::migrate::{self, Preview, Reason, Role, State, Tally, View};
use crate::phone_setup::{chip, Ink};

/// Lo que se puede tocar en la tarjeta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Accept,
    /// Ya está todo: contestar que sí para que el otro termine.
    Acknowledge,
    /// Volver a mirar el espacio y Flip.
    Recheck,
    /// Recibir sin los ajustes.
    DropSettings,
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
            Action::DropSettings => t("pill.migrate.dropSettings"),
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
            Action::DropSettings => "migrate-drop-settings",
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

pub(crate) fn line(text: impl Into<String>) -> Line {
    Line { text: text.into(), warn: false }
}

pub(crate) fn warn(text: impl Into<String>) -> Line {
    Line { text: text.into(), warn: true }
}

#[derive(Debug)]
pub struct Card<A = Action> {
    pub title: String,
    pub lines: Vec<Line>,
    /// La barra, de 0 a 1.
    pub progress: Option<f32>,
    pub actions: Vec<A>,
}

/// «15,4 GB», «38 MB»: lo que pesan los datos.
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

/// «55 reuniones, 120 capturas y tus textos».
pub(crate) fn listed(tally: Tally) -> String {
    let mut parts = Vec::new();
    if tally.meetings > 0 {
        parts.push(counted(tally.meetings, "pill.migrate.countOne", "pill.migrate.count"));
    }
    if tally.captures > 0 {
        parts.push(counted(tally.captures, "pill.migrate.captureOne", "pill.migrate.captureMany"));
    }
    for (on, key) in [
        (tally.texts, "pill.migrate.yourTexts"),
        (tally.board, "pill.migrate.yourBoard"),
        (tally.settings, "pill.migrate.yourSettings"),
    ] {
        if on {
            parts.push(t(key).to_string());
        }
    }
    let Some(last) = parts.pop() else { return String::new() };
    if parts.is_empty() {
        return last;
    }
    format!("{}{}{last}", parts.join(", "), t("pill.migrate.and"))
}

/// Lo que se cuenta (reuniones y capturas): para decir lo que ya estaba.
pub(crate) fn countable(tally: Tally) -> Tally {
    Tally { meetings: tally.meetings, captures: tally.captures, ..Tally::default() }
}

/// «2,9 GB de 15,4 GB · 31,0 MB/s · quedan 7 min»; sin pesos, cuántos van.
pub(crate) fn progress_text(done: usize, total: usize, bytes: u64, total_bytes: u64, bps: u64) -> String {
    let (done, total) = match total_bytes {
        0 => (done.to_string(), total.to_string()),
        _ => (size_text(bytes.min(total_bytes)), size_text(total_bytes)),
    };
    let mut parts = vec![tf("pill.migrate.progress", &[("done", &done), ("total", &total)])];
    if bps > 0 {
        parts.push(computers::speed_text(bps));
        parts.extend(computers::eta_for(bytes, total_bytes, bps));
    }
    parts.join(" · ")
}

pub(crate) fn fraction(done: usize, total: usize, bytes: u64, total_bytes: u64) -> f32 {
    if total_bytes > 0 {
        (bytes.min(total_bytes) as f64 / total_bytes as f64) as f32
    } else if total > 0 {
        done.min(total) as f32 / total as f32
    } else {
        0.
    }
}

/// Lo que pasó, lo que ya estaba y lo que falló, un renglón cada uno.
fn summary_lines(role: Role, passed: Tally, already: Tally, failed: Tally) -> Vec<Line> {
    let (passed_key, failed_key) = match role {
        Role::Sending => ("pill.migrate.sent", "pill.migrate.notSent"),
        Role::Receiving => ("pill.migrate.arrived", "pill.migrate.notArrived"),
    };
    let mut lines = Vec::new();
    if !passed.is_empty() {
        lines.push(line(tf(passed_key, &[("list", &listed(passed))])));
    }
    let already = countable(already);
    if !already.is_empty() {
        lines.push(line(tf("pill.migrate.wereThere", &[("list", &listed(already))])));
    }
    if !failed.is_empty() {
        lines.push(warn(tf(failed_key, &[("list", &listed(failed))])));
    }
    if lines.is_empty() {
        lines.push(line(t("pill.migrate.nothing")));
    }
    lines
}

/// Los avisos de antes de recibir: lo que impide hacerlo y lo que va a cambiar.
pub(crate) fn ask_warnings(ask: &migrate::Ask, accept: &str) -> Vec<Line> {
    let checks = ask.checks;
    let mut lines = Vec::new();
    if ask.arriving.settings {
        lines.push(warn(t("pill.migrate.askSettings")));
    }
    if checks.missing > 0 {
        lines.push(warn(tf("pill.migrate.noSpace", &[("size", &size_text(checks.missing))])));
    }
    if checks.expiring > 0 {
        let key = if checks.expiring == 1 { "pill.migrate.expiringOne" } else { "pill.migrate.expiring" };
        lines.push(warn(tf(key, &[("n", &checks.expiring), ("accept", &accept)])));
    }
    if checks.expiring_captures {
        lines.push(warn(tf("pill.migrate.expiringCaptures", &[("accept", &accept)])));
    }
    if checks.board_open && ask.arriving.board {
        lines.push(warn(t("pill.migrate.boardOpen")));
    }
    lines
}

/// «Llega: … · 14,2 GB» y «Ya tienes …».
pub(crate) fn ask_lines(ask: &migrate::Ask) -> Vec<Line> {
    let mut lines = Vec::new();
    lines.push(line(tf("pill.migrate.arriving", &[("list", &listed(ask.arriving)), ("size", &size_text(ask.bytes))])));
    let already = countable(ask.already);
    if !already.is_empty() {
        lines.push(line(tf("pill.migrate.already", &[("list", &listed(already))])));
    }
    lines
}

/// Si algo impide recibir por ahora.
pub(crate) fn blocked(ask: &migrate::Ask) -> bool {
    ask.checks.missing > 0 || (ask.checks.board_open && ask.arriving.board)
}

fn ask_card(view: &View) -> Card {
    let ask = view.ask;
    let mut lines = Vec::new();
    let mut actions = Vec::new();
    if ask.arriving.is_empty() {
        lines.push(line(t("pill.migrate.nothingNew")));
        if view.online {
            actions.push(Action::Acknowledge);
        } else {
            actions.push(Action::Decline);
        }
    } else {
        lines = ask_lines(&ask);
        lines.extend(ask_warnings(&ask, Action::Accept.label()));
        actions.push(Action::Decline);
        if ask.arriving.settings {
            actions.push(Action::DropSettings);
        }
        // Sin espacio o con Flip abierto no se puede aceptar.
        if blocked(&ask) {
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
            card.lines = summary_lines(view.role, passed, already, failed);
            if !failed.is_empty() {
                card.lines.push(warn(t(match view.role {
                    Role::Sending => "pill.migrate.retrySender",
                    Role::Receiving => "pill.migrate.retryReceiver",
                })));
            }
            if view.role == Role::Receiving && failed.board {
                card.lines.push(warn(t("pill.migrate.boardRetry")));
            }
            if view.role == Role::Receiving && passed.settings {
                card.lines.push(line(t("pill.migrate.restart")));
            }
            card.actions.push(Action::Dismiss);
            // Ya está todo allá: se ofrece desvincular, sin hacerlo solo.
            if view.role == Role::Sending && failed.is_empty() && !(passed.is_empty() && already.is_empty()) {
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

/// Antes de empezar: qué hay, cuánto pesa y qué se lleva.
pub(crate) struct Dialog {
    pub peer: String,
    pub name: String,
    /// `None` mientras se cuenta.
    pub preview: Option<Result<Preview, ()>>,
    pub selection: Selection,
}

fn act(action: Action) {
    match action {
        Action::Accept | Action::Acknowledge => migrate::accept(),
        Action::Recheck => migrate::recheck(),
        Action::DropSettings => migrate::drop_settings(),
        Action::Decline | Action::Cancel => migrate::cancel(),
        Action::Dismiss | Action::Unlink => migrate::dismiss(),
    }
}

/// Un botón de estas tarjetas: lo principal va lleno.
pub(crate) fn action_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    if primary {
        gpui_m3::Button::new(id, label).filled().size(gpui_m3::ButtonSize::Small).on_click(on_click).into_any_element()
    } else {
        button(id.into(), label, on_click)
    }
}

/// Una tarjeta con la ropa de Ajustes, sin fondo: quien la usa la pone en una.
pub(crate) fn card_body(
    title: String,
    lines: Vec<Line>,
    progress: Option<(&'static str, f32)>,
    actions: Vec<gpui::AnyElement>,
    cx: &App,
) -> gpui::AnyElement {
    let scheme = *gpui_m3::Theme::of(cx);
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .py(px(12.))
        .child(div().type_emphasized(type_scale::BODY_LARGE).child(title))
        .children(lines.into_iter().map(|line| {
            div()
                .type_style(type_scale::BODY_MEDIUM)
                .text_color(if line.warn { scheme.error } else { scheme.on_surface_variant })
                .child(line.text)
        }))
        .children(progress.map(|(id, value)| gpui_m3::LinearProgress::new(id, value)))
        .when(!actions.is_empty(), |el| el.child(action_row(actions)))
        .into_any_element()
}

pub(crate) fn action_row(actions: Vec<gpui::AnyElement>) -> gpui::Div {
    div().flex().flex_wrap().items_center().gap(px(8.)).pt(px(2.)).children(actions)
}

/// La tarjeta del traspaso en Ajustes.
pub(crate) fn pane_block(view: &View, cx: &mut Context<ComputersPane>) -> gpui::AnyElement {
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
            action_button(action.id(), action.label(), action.primary(), click)
        })
        .collect();
    card_body(card.title, card.lines, card.progress.map(|value| ("migrate-progress", value)), actions, cx)
}

/// Los ids de los controles de un selector (los de `switch` son estáticos).
pub(crate) struct PickIds {
    pub meetings: &'static str,
    pub captures: &'static str,
    pub texts: &'static str,
    pub board: &'static str,
    pub settings: &'static str,
}

const SEND_IDS: PickIds = PickIds {
    meetings: "migrate-meetings",
    captures: "migrate-captures",
    texts: "migrate-texts",
    board: "migrate-board",
    settings: "migrate-settings",
};

fn toggle<V: 'static>(
    id: &'static str,
    on: bool,
    next: Selection,
    set: fn(&mut V, Selection, &mut Context<V>),
    cx: &mut Context<V>,
) -> gpui::AnyElement {
    switch(id, on, cx.listener(move |view: &mut V, _: &ClickEvent, _, cx| set(view, next, cx))).into_any_element()
}

/// Una fila por clase de datos que haya, con lo que pesa. `scope_choice`: las
/// reuniones se pueden llevar sin audio.
pub(crate) fn picker<V: 'static>(
    ids: &PickIds,
    preview: &Preview,
    selection: Selection,
    scope_choice: bool,
    settings_hint: &'static str,
    set: fn(&mut V, Selection, &mut Context<V>),
    cx: &mut Context<V>,
) -> Vec<gpui::AnyElement> {
    let mut rows = Vec::new();
    if preview.meetings > 0 {
        let title = tf("pill.migrate.meetings", &[("n", &preview.meetings)]);
        if scope_choice {
            let view = cx.entity().downgrade();
            let selected = match selection.meetings {
                Some(Scope::Full) => 0,
                Some(Scope::TextOnly) => 1,
                None => 2,
            };
            let choice = gpui_m3::SegmentedButtons::new(
                ids.meetings,
                [
                    gpui_m3::Segment::label(tf("pill.migrate.withAudio", &[("size", &size_text(preview.full))])),
                    gpui_m3::Segment::label(tf("pill.migrate.textOnly", &[("size", &size_text(preview.text))])),
                    gpui_m3::Segment::label(t("pill.migrate.noMeetings")),
                ],
                selected,
            )
            .sliding(crate::theme::sliding_segments())
            .on_change(move |ix, _, cx| {
                let meetings = match ix {
                    0 => Some(Scope::Full),
                    1 => Some(Scope::TextOnly),
                    _ => None,
                };
                let _ = view.update(cx, |view, cx| set(view, Selection { meetings, ..selection }, cx));
            });
            let scheme = *gpui_m3::Theme::of(cx);
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(16.))
                    .py(px(8.))
                    .child(div().type_style(type_scale::BODY_LARGE).child(title))
                    .child(div().type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface_variant).child(t("pill.migrate.textOnlyHint")))
                    .child(div().child(choice))
                    .into_any_element(),
            );
        } else {
            let on = selection.meetings.is_some();
            let next = Selection { meetings: (!on).then_some(Scope::Full), ..selection };
            rows.push(row(title, size_text(preview.full), toggle(ids.meetings, on, next, set, cx)).into_any_element());
        }
    }
    if preview.captures > 0 {
        let on = selection.captures;
        let next = Selection { captures: !on, ..selection };
        let title = tf("pill.migrate.captures", &[("n", &preview.captures)]);
        rows.push(row(title, size_text(preview.captures_bytes), toggle(ids.captures, on, next, set, cx)).into_any_element());
    }
    if let Some(bytes) = preview.texts {
        let on = selection.texts;
        let next = Selection { texts: !on, ..selection };
        let hint = tf("pill.migrate.textsHint", &[("size", &size_text(bytes))]);
        rows.push(row(t("pill.migrate.texts"), hint, toggle(ids.texts, on, next, set, cx)).into_any_element());
    }
    if let Some(bytes) = preview.board {
        let on = selection.board;
        let next = Selection { board: !on, ..selection };
        rows.push(row(t("pill.migrate.board"), size_text(bytes), toggle(ids.board, on, next, set, cx)).into_any_element());
    }
    if preview.settings.is_some() {
        let on = selection.settings;
        let next = Selection { settings: !on, ..selection };
        rows.push(row(t("pill.migrate.settings"), settings_hint, toggle(ids.settings, on, next, set, cx)).into_any_element());
    }
    rows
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
    if going(view) || crate::backup::working() {
        return Some(row(title, t("pill.migrate.busy"), div()).into_any_element());
    }
    if let Some(dialog) = dialog.filter(|dialog| dialog.peer == peer.id) {
        // En la demo de «mandar» va arriba de todo, no aquí.
        if migrate::demo() == Some(migrate::Demo::Send) {
            return None;
        }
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

pub(crate) fn dialog_block(dialog: &Dialog, cx: &mut Context<ComputersPane>) -> gpui::AnyElement {
    let close = button(
        "migrate-close".into(),
        t("pill.kvm.cancel"),
        cx.listener(|pane: &mut ComputersPane, _: &ClickEvent, _, cx| pane.close_migrate(cx)),
    );
    let mut actions = vec![close];
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    match &dialog.preview {
        None => lines.push(line(t("pill.migrate.counting"))),
        Some(Err(())) => lines.push(line(t("pill.migrate.reasonRead"))),
        Some(Ok(preview)) if preview.is_empty() => lines.push(line(t("pill.migrate.none"))),
        Some(Ok(preview)) => {
            lines.push(line(t("pill.migrate.copied")));
            rows = picker(
                &SEND_IDS,
                preview,
                dialog.selection,
                true,
                t("pill.migrate.settingsHint"),
                ComputersPane::set_migrate_selection,
                cx,
            );
            actions.push(
                gpui_m3::Button::new("migrate-send", t("pill.migrate.send"))
                    .filled()
                    .size(gpui_m3::ButtonSize::Small)
                    .disabled(!preview.picks_something(&dialog.selection))
                    .on_click(cx.listener(|pane: &mut ComputersPane, _: &ClickEvent, _, cx| pane.send_migrate(cx)))
                    .into_any_element(),
            );
        }
    }
    div()
        .flex()
        .flex_col()
        .child(card_body(t("pill.migrate.action").to_string(), lines, None, Vec::new(), cx))
        .children(rows)
        .child(div().px(px(16.)).pb(px(12.)).child(action_row(actions)))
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
    use crate::migrate::{Ask, Checks};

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

    fn meetings(n: usize) -> Tally {
        Tally { meetings: n, ..Tally::default() }
    }

    #[test]
    fn la_oferta_dice_que_llega_que_esta_y_cuanto_pesa() {
        let arriving = Tally { meetings: 55, captures: 120, texts: true, ..Tally::default() };
        let card = card(&asking(Ask { arriving, already: meetings(12), bytes: 3 << 30, ..Ask::default() }));
        assert!(card.title.contains("LENOVO"));
        let text = all(&card);
        assert!(text.contains("55") && text.contains("120") && text.contains("12") && text.contains("GB"), "{text}");
        assert!(text.contains(t("pill.migrate.yourTexts")), "{text}");
        assert_eq!(card.actions, [Action::Decline, Action::Accept]);
    }

    #[test]
    fn los_ajustes_se_avisan_y_se_pueden_sacar() {
        let arriving = Tally { meetings: 1, settings: true, ..Tally::default() };
        let card = card(&asking(Ask { arriving, ..Ask::default() }));
        assert!(card.lines.iter().any(|l| l.warn && l.text == t("pill.migrate.askSettings")));
        assert_eq!(card.actions, [Action::Decline, Action::DropSettings, Action::Accept]);
    }

    #[test]
    fn sin_espacio_o_con_flip_abierto_no_se_puede_recibir() {
        let missing = Checks { missing: 2 << 30, ..Checks::default() };
        let full = card(&asking(Ask { arriving: meetings(1), bytes: 10, checks: missing, ..Ask::default() }));
        assert!(full.lines.iter().any(|l| l.warn && l.text.contains("GB")));
        assert_eq!(full.actions, [Action::Decline, Action::Recheck]);

        let flip = Checks { board_open: true, ..Checks::default() };
        let open = card(&asking(Ask { arriving: Tally { board: true, ..Tally::default() }, checks: flip, ..Ask::default() }));
        assert_eq!(open.actions, [Action::Decline, Action::Recheck]);
    }

    #[test]
    fn la_limpieza_automatica_se_avisa_antes_de_recibir() {
        let checks = Checks { expiring: 9, expiring_captures: true, ..Checks::default() };
        let card = card(&asking(Ask { arriving: meetings(20), checks, ..Ask::default() }));
        let warnings: Vec<&Line> = card.lines.iter().filter(|l| l.warn).collect();
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].text.contains('9'));
        assert!(warnings.iter().all(|w| w.text.contains(Action::Accept.label())), "{warnings:?}");
    }

    #[test]
    fn con_todo_ya_aqui_solo_queda_decir_listo() {
        let card = card(&asking(Ask { already: meetings(67), ..Ask::default() }));
        assert_eq!(card.actions, [Action::Acknowledge]);
    }

    #[test]
    fn la_lista_se_dice_como_se_habla() {
        let and = t("pill.migrate.and");
        let text = listed(Tally { meetings: 2, captures: 1, board: true, ..Tally::default() });
        assert!(text.contains(", ") && text.contains(and) && text.ends_with(t("pill.migrate.yourBoard")), "{text}");
        assert!(!listed(meetings(1)).contains(and));
        assert_eq!(listed(Tally::default()), "");
    }

    #[test]
    fn sin_conexion_no_se_ofrece_recibir() {
        let mut view = asking(Ask { arriving: meetings(2), ..Ask::default() });
        view.online = false;
        assert_eq!(card(&view).actions, [Action::Decline]);
    }

    #[test]
    fn el_avance_dice_cuanto_va_y_la_barra_sigue_a_los_bytes() {
        let state = State::Running { done: 12, total: 67, bytes: 50 << 20, total_bytes: 200 << 20, bps: 10 };
        let card = card(&view(Role::Sending, state, Ask::default()));
        assert!(all(&card).contains("50 MB") && all(&card).contains("200 MB"));
        assert_eq!(card.progress, Some(0.25));
        assert_eq!(card.actions, [Action::Cancel]);
    }

    #[test]
    fn al_terminar_se_ofrece_desvincular_solo_si_paso_todo() {
        let done = |role, failed| {
            let state = State::Done { passed: meetings(62), already: meetings(5), failed: meetings(failed) };
            card(&view(role, state, Ask::default()))
        };
        assert_eq!(done(Role::Sending, 0).actions, [Action::Dismiss, Action::Unlink]);
        assert_eq!(done(Role::Sending, 1).actions, [Action::Dismiss]);
        assert_eq!(done(Role::Receiving, 0).actions, [Action::Dismiss]);
        let text = all(&done(Role::Sending, 1));
        assert!(text.contains("62") && text.contains('5') && text.contains('1'), "{text}");
    }

    #[test]
    fn lo_que_no_son_reuniones_no_se_llama_reunion() {
        let passed = Tally { captures: 3, texts: true, ..Tally::default() };
        let state = State::Done { passed, already: Tally::default(), failed: Tally { board: true, ..Tally::default() } };
        let card = card(&view(Role::Receiving, state, Ask::default()));
        let text = all(&card).to_lowercase();
        assert!(!text.contains("reuni") && !text.contains("meeting"), "{text}");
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
        let short = asking(Ask { arriving: meetings(2), ..Ask::default() });
        let checks = Checks { expiring: 2, missing: 5, ..Checks::default() };
        let long = asking(Ask { arriving: meetings(2), checks, ..Ask::default() });
        assert!(notch_height(&long) > notch_height(&short));
    }
}
