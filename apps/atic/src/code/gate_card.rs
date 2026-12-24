//! La comprobación de un subagente en su tarjeta (`gate.rs`): en qué va, cómo quedó y lo que
//! puedes hacer con ella. Aprobar los comandos solo se hace aquí y en Ajustes: ningún agente
//! ni herramienta puede.

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, Div, SharedString};
use gpui_m3::{Button, Icon, ListGroup, SettingRow, Switch};

use super::chat::Chat;
use super::checks::{Progress, Report, Status, Verdict, Why};
use super::gate::{CancelBy, MAX_ROUNDS};
use super::style::t;
use super::CodeView;
use crate::i18n::{t as tr, tf};

fn button(id: String, label: &str, icon: &'static str, on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static) -> AnyElement {
    Button::new(SharedString::from(id), label.to_string()).text().icon(icon).on_click(on_click).into_any_element()
}

/// Por qué no se comprobó, en corto.
fn why_label(why: &Why) -> String {
    match why {
        Why::NotApproved => tr("pill.code.checks.notApproved").to_string(),
        Why::NoChecks => tr("pill.code.checks.noChecks").to_string(),
        Why::NoneApplies => tr("pill.code.checks.noneApplies").to_string(),
        Why::Error(error) => tf("pill.code.checks.error", &[("error", error)]),
        Why::LowDisk(free) => tf("pill.code.checks.lowDisk", &[("gb", free)]),
        Why::GateOff => tr("pill.code.checks.gateOff").to_string(),
        Why::TurnFailed => tr("pill.code.checks.turnFailed").to_string(),
        Why::TurnStopped => tr("pill.code.checks.turnStopped").to_string(),
        Why::Closed => tr("pill.code.checks.closed").to_string(),
        Why::Stopped => tr("pill.code.checks.stopped").to_string(),
        Why::Cancelled => tr("pill.code.checks.cancelled").to_string(),
    }
}

fn names(report: &Report, failed: bool) -> String {
    report
        .results
        .iter()
        .filter(|result| (result.status != Status::Passed) == failed)
        .map(|result| if failed { result.name.clone() } else { format!("{} {} s", result.name, result.secs) })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Una línea con su ícono; el texto se parte, nunca se sale.
fn line(icon: AnyElement, text: String, color: gpui::Hsla) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .text_size(px(12.5))
        .line_height(px(18.))
        .text_color(color)
        .child(div().flex_none().size(px(18.)).flex().items_center().justify_center().child(icon))
        .child(div().flex_1().min_w(px(0.)).child(text))
}

impl CodeView {
    /// «Comprobaciones» en Ajustes: el interruptor y lo que espera tu aprobación (lo que un
    /// agente pidió correr y todavía no apruebas).
    pub(super) fn checks_section(&self, cx: &mut Context<Self>) -> ListGroup {
        let view = cx.weak_entity();
        let gate = Switch::new("checks-gate-switch", !self.configs.checks_gate_off).on_toggle(move |on, _, cx| {
            let _ = view.update(cx, |view, cx| view.set_checks_gate(on, cx));
        });
        let mut group = ListGroup::new()
            .title(tr("pill.code.checks.settingsTitle"))
            .custom_row(SettingRow::new("checks-gate-row", tr("pill.code.checks.gateTitle")).description(tr("pill.code.checks.gateDesc")).control(gate));
        let tokens = t();
        let waiting = super::checks::pending().clone();
        for (index, approval) in waiting.into_iter().enumerate() {
            let commands = approval.commands();
            // La carpeta del repo, sin el `.git` del final.
            let repo = std::path::Path::new(&approval.repo);
            let name = repo.parent().unwrap_or(repo).display().to_string();
            let approve = cx.listener(move |view, _: &ClickEvent, _, cx| view.approve_checks(approval.clone(), cx));
            let body = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(6.))
                .py(px(4.))
                .min_w(px(0.))
                .child(div().text_size(px(12.5)).child(tr("pill.code.checks.pendingTitle")))
                .child(div().text_size(px(12.)).text_color(tokens.muted).child(name))
                .child(div().flex().flex_col().min_w(px(0.)).font_family(tokens.mono).text_size(px(11.5)).text_color(tokens.muted).children(commands))
                .child(div().text_size(px(12.)).line_height(px(17.)).text_color(tokens.muted).child(tr("pill.code.checks.approveHint")))
                .child(div().flex().justify_end().child(button(format!("checks-pending-{index}"), tr("pill.code.checks.pendingApprove"), "check", approve)));
            group = group.custom_row(body);
        }
        group
    }

    /// Los comandos que faltan aprobar para comprobar a un subagente de `key` (o a ella misma),
    /// sobre la caja de texto: en la tarjeta sola, más arriba en la conversación, no se veían.
    /// Una lista pedida por varios sale una vez.
    pub(super) fn checks_banners(&self, key: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut shown: Vec<(&super::checks::Approval, &Chat)> = Vec::new();
        for chat in self.chats.iter().filter(|c| !c.busy) {
            let Some(delegation) = chat.delegation.as_ref().filter(|d| (d.parent == key || chat.key == key) && d.hold.is_none() && d.worktree.is_some() && !d.gate.hushed) else {
                continue;
            };
            if let Some(approval) = delegation.gate.awaiting().filter(|approval| shown.iter().all(|(known, _)| known != approval)) {
                shown.push((approval, chat));
            }
        }
        shown
            .into_iter()
            .map(|(approval, chat)| {
                let id = format!("checks-ask-{}", chat.key);
                let (approve, skip) = (approval.clone(), approval.clone());
                let approve = cx.listener(move |view, _: &ClickEvent, _, cx| view.approve_checks(approve.clone(), cx));
                let skip = cx.listener(move |view, _: &ClickEvent, _, cx| {
                    for delegation in view.chats.iter_mut().filter_map(|c| c.delegation.as_mut()) {
                        if delegation.gate.awaiting() == Some(&skip) {
                            delegation.gate.hushed = true;
                        }
                    }
                    cx.notify();
                });
                let buttons = div()
                    .child(Button::new(SharedString::from(format!("{id}-yes")), tr("pill.code.checks.approve")).filled().on_click(approve))
                    .child(Button::new(SharedString::from(format!("{id}-no")), tr("pill.code.appView.notNow")).text().on_click(skip));
                let title = tf("pill.code.checks.askTitle", &[("chat", &chat.title)]);
                super::app_view::approval_banner(&id, title, tr("pill.code.checks.approveHint").to_string(), approval.commands(), buttons)
            })
            .collect()
    }

    /// La fila de comprobación de un hijo, o `None` si no hay nada que decir.
    pub(super) fn gate_row(&self, id: &str, child: &Chat, cx: &mut Context<Self>) -> Option<Div> {
        let tokens = t();
        let delegation = child.delegation.as_ref()?;
        let gate = &delegation.gate;
        let key = child.key.clone();
        let icon = |name: &'static str, color| Icon::new(name).size(px(14.)).color(color).into_any_element();
        let row = || div().flex().flex_col().gap(px(4.)).mt(px(4.)).px(px(10.)).py(px(6.)).rounded(px(12.)).bg(tokens.hover).min_w(px(0.));
        let actions = || div().flex().flex_wrap().items_center().justify_end().gap(px(4.));
        let round = (gate.rounds > 0).then(|| tf("pill.code.checks.round", &[("n", &gate.rounds.to_string()), ("max", &MAX_ROUNDS.to_string())]));
        let round = |text: String| match &round {
            Some(round) => format!("{text} \u{b7} {round}"),
            None => text,
        };

        if gate.checking {
            let text = match &gate.current {
                Some(Progress::Running(name)) => tf("pill.code.checks.running", &[("name", name)]),
                Some(Progress::Queued(name)) => tf("pill.code.checks.queued", &[("name", name)]),
                None => tr("pill.code.checks.checking").to_string(),
            };
            let stop = {
                let key = key.clone();
                cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.gate_cancel(&key, CancelBy::Person);
                    cx.notify();
                })
            };
            let marker = super::spinners::slot(14.).into_any_element();
            return Some(row().child(line(marker, round(text), tokens.muted)).child(actions().child(button(format!("{id}-gate-stop"), tr("pill.code.checks.stop"), "x", stop))));
        }
        if child.busy && gate.rounds > 0 {
            return Some(row().child(line(icon("refresh", tokens.warn), round(tr("pill.code.checks.fixing").to_string()), tokens.muted)));
        }

        // Mientras hace un turno nuevo, lo de antes ya no dice nada.
        let report = gate.report.as_ref().filter(|_| !child.busy)?;
        let mut shown = match &report.verdict {
            Verdict::Passed => row().child(line(icon("check", tokens.ok), tf("pill.code.checks.passed", &[("checks", &names(report, false))]), tokens.muted)),
            Verdict::Failed => row().child(line(icon("x", tokens.bad), tf("pill.code.checks.failed", &[("checks", &names(report, true))]), tokens.bad)),
            Verdict::Unchecked(Why::GateOff) => return None,
            Verdict::Unchecked(Why::NoChecks) if report.suggestion.is_empty() => return None,
            Verdict::Unchecked(Why::NotApproved) => row().child(line(icon("shield", tokens.accent), why_label(&Why::NotApproved), tokens.muted)),
            Verdict::Unchecked(why) => row().child(line(icon("shield", tokens.muted), why_label(why), tokens.muted)),
        };
        let note = |text: String| div().pl(px(26.)).text_size(px(12.)).line_height(px(17.)).text_color(tokens.muted).child(text);
        let commands = match &report.verdict {
            Verdict::Unchecked(Why::NotApproved) => report.approval.as_ref().map(super::checks::Approval::commands).unwrap_or_default(),
            Verdict::Unchecked(Why::NoChecks) => report.suggestion.clone(),
            _ => Vec::new(),
        };
        if !commands.is_empty() {
            shown = shown.child(div().pl(px(26.)).flex().flex_col().min_w(px(0.)).font_family(tokens.mono).text_size(px(11.5)).text_color(tokens.muted).children(commands));
        }
        if report.definition_changed {
            shown = shown.child(note(tr("pill.code.checks.definitionChanged").to_string()));
        }
        if report.restored > 0 {
            shown = shown.child(note(tf("pill.code.checks.restored", &[("n", &report.restored.to_string())])));
        }

        let mut buttons = actions();
        if let Some(log) = report.log.clone() {
            let open = cx.listener(move |view, _: &ClickEvent, _, cx| view.open_file(log.clone(), cx));
            buttons = buttons.child(button(format!("{id}-gate-log"), tr("pill.code.checks.viewLog"), "file", open));
        }
        match (&report.verdict, report.approval.clone()) {
            (Verdict::Unchecked(Why::NotApproved), Some(approval)) => {
                shown = shown.child(note(tr("pill.code.checks.approveHint").to_string()));
                let approve = cx.listener(move |view, _: &ClickEvent, _, cx| view.approve_checks(approval.clone(), cx));
                buttons = buttons.child(button(format!("{id}-gate-approve"), tr("pill.code.checks.approve"), "check", approve));
            }
            (Verdict::Unchecked(Why::NoChecks), _) => {
                let key = key.clone();
                let create = cx.listener(move |view, _: &ClickEvent, _, cx| view.gate_write_suggestion(&key, cx));
                buttons = buttons.child(button(format!("{id}-gate-create"), tr("pill.code.checks.create"), "plus", create));
            }
            _ => {
                let key = key.clone();
                let retry = cx.listener(move |view, _: &ClickEvent, _, cx| view.gate_retry(&key, None, cx));
                buttons = buttons.child(button(format!("{id}-gate-retry"), tr("pill.code.checks.retry"), "refresh", retry));
            }
        }
        Some(shown.child(buttons))
    }
}
