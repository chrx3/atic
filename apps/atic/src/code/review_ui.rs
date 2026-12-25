//! Cómo se ve la revisión independiente de la rama de un subagente: su estado en la tarjeta
//! del hijo y en «Por revisar», los hallazgos plegables, «Pedir revisión», «Mandar al autor» y
//! la confirmación al integrar lo que el revisor no aprobó. Solo dibuja: lee lo que está en
//! memoria (`review.rs`) y el git va en segundo plano.

use std::path::{Path, PathBuf};

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, Hsla, SharedString};
use gpui_m3::{Button, ButtonSize};

use super::review::{self, Review, State};
use super::worktree_pending::Pending;
use super::CodeView;
use crate::i18n::{t as tr, tf};

/// Cómo se integra lo revisado, para «Integrar igual».
#[derive(Clone)]
pub(super) enum Merge {
    Child(String),
    Pending(Box<Pending>),
}

/// La rama que se puede revisar.
pub(super) struct Target {
    pub(super) repo_root: PathBuf,
    pub(super) branch: String,
    pub(super) base: String,
    pub(super) path: Option<PathBuf>,
    pub(super) title: String,
}

fn confirm_id(repo: &Path, branch: &str) -> String {
    format!("review-merge:{}|{branch}", repo.display())
}

/// El texto del estado de una revisión y su color.
fn status(record: &Review, alive: bool, stale: bool, scheme: &gpui_m3::Scheme) -> (String, Hsla) {
    let reviewer = super::delegate::agent_label(&record.backend);
    let (mut text, color) = match record.state {
        State::Running if alive => (tf("pill.code.review.running", &[("agent", &reviewer)]), scheme.primary),
        State::Running => (tr("pill.code.review.interrupted").to_string(), scheme.on_surface_variant),
        State::Approved => (tf("pill.code.review.approved", &[("agent", &reviewer)]), scheme.success),
        State::Changes => {
            let text = match record.findings {
                0 => tf("pill.code.review.changes", &[("agent", &reviewer)]),
                1 => tf("pill.code.review.oneChange", &[("agent", &reviewer)]),
                n => tf("pill.code.review.manyChanges", &[("agent", &reviewer), ("n", &n)]),
            };
            (text, scheme.warning)
        }
        State::Inconclusive => (tf("pill.code.review.inconclusive", &[("agent", &reviewer)]), scheme.warning),
        State::Failed => (tr("pill.code.review.failed").to_string(), scheme.error),
    };
    if stale && !matches!(record.state, State::Running | State::Failed) {
        text.push_str(" · ");
        text.push_str(tr("pill.code.review.stale"));
        return (text, scheme.on_surface_variant);
    }
    if record.sent {
        text.push_str(" · ");
        text.push_str(tr("pill.code.review.sent"));
    }
    (text, color)
}

impl CodeView {
    /// La última revisión de la rama, si la hay, y si quedó anterior a sus commits.
    pub(super) fn review_of(&self, repo: &Path, branch: &str, cx: &mut Context<Self>) -> Option<(Review, bool)> {
        let record = review::latest(repo, branch)?;
        let head = self.review_head(repo, branch, cx);
        let stale = review::is_stale(&record, head.as_deref());
        Some((record, stale))
    }

    /// El estado en una línea corta, para la cabecera de la tarjeta.
    pub(super) fn review_chip(&self, repo: &Path, branch: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (record, stale) = self.review_of(repo, branch, cx)?;
        let scheme = *gpui_m3::Theme::of(cx);
        let (text, color) = status(&record, self.review_alive(&record), stale, &scheme);
        Some(div().flex_none().max_w(px(220.)).truncate().text_size(px(12.)).text_color(color).child(text).into_any_element())
    }

    /// Antes de integrar: si el revisor pidió cambios, arma la confirmación y devuelve `true`.
    pub(super) fn review_arms_merge(&mut self, repo: &Path, branch: &str, cx: &mut Context<Self>) -> bool {
        if review::latest(repo, branch).is_none_or(|record| record.state != State::Changes) {
            return false;
        }
        self.expanded.insert(confirm_id(repo, branch));
        cx.notify();
        true
    }

    /// El estado de la revisión con sus hallazgos y acciones. `busy`: el autor trabaja.
    pub(super) fn review_block(&self, prefix: &str, target: Target, busy: bool, merge: Option<Merge>, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let found = self.review_of(&target.repo_root, &target.branch, cx);
        let mut block = div().flex().flex_col().gap(px(4.)).min_w(px(0.));
        let mut running = false;
        let report_id = format!("{prefix}-review-report");
        if let Some((record, stale)) = &found {
            let alive = self.review_alive(record);
            running = record.state == State::Running && alive;
            let (text, color) = status(record, alive, *stale, &scheme);
            block = block.child(div().w_full().min_w(px(0.)).text_size(px(12.)).line_height(px(16.)).text_color(color).child(text));
            if !record.note.is_empty() {
                block = block.child(div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.on_surface_variant).child(record.note.clone()));
            }
            if !record.report.is_empty() && self.expanded.contains(&report_id) {
                block = block.child(
                    div()
                        .min_w(px(0.))
                        .rounded(px(12.))
                        .bg(scheme.surface_container_high)
                        .px(px(10.))
                        .py(px(8.))
                        .text_size(px(12.5))
                        .child(super::view::markdown(&report_id, &record.report, self.path_lookup(false), cx)),
                );
            }
        }
        let mut buttons = div().flex().flex_wrap().items_center().gap(px(4.));
        let button = |id: String, label: &str| Button::new(SharedString::from(id), SharedString::from(label.to_string())).text().size(ButtonSize::Small);
        if let Some((record, stale)) = &found {
            if !record.report.is_empty() {
                let open = self.expanded.contains(&report_id);
                let id = report_id.clone();
                let label = if open { tr("pill.code.review.hideFindings") } else { tr("pill.code.review.showFindings") };
                buttons = buttons.child(button(format!("{prefix}-review-toggle"), label).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if !view.expanded.remove(&id) {
                        view.expanded.insert(id.clone());
                    }
                    cx.notify();
                })));
            }
            if record.state == State::Changes && !record.sent && !stale && self.review_author(&target.repo_root, &target.branch).is_some() {
                let id = record.id.clone();
                buttons = buttons.child(button(format!("{prefix}-review-send"), tr("pill.code.review.sendToAuthor")).disabled(busy).on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.send_review_to_author(&id, cx);
                    },
                )));
            }
        }
        let ask = if found.is_some() { tr("pill.code.review.again") } else { tr("pill.code.review.ask") };
        let confirm = confirm_id(&target.repo_root, &target.branch);
        if !running {
            buttons = buttons.child(button(format!("{prefix}-review-ask"), ask).disabled(busy).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                view.request_review(target.repo_root.clone(), target.branch.clone(), target.base.clone(), target.path.clone(), target.title.clone(), cx);
            })));
        }
        block = block.child(buttons);
        let asked_changes = found.as_ref().is_some_and(|(record, _)| record.state == State::Changes);
        if let Some(merge) = merge.filter(|_| asked_changes && self.expanded.contains(&confirm)) {
            let (yes_id, no_id) = (confirm.clone(), confirm);
            let stale = found.as_ref().is_some_and(|(_, stale)| *stale);
            let question = if stale { tr("pill.code.review.mergeAnywayStale") } else { tr("pill.code.review.mergeAnyway") };
            block = block.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .rounded(px(12.))
                    .bg(scheme.surface_container_high)
                    .px(px(10.))
                    .py(px(8.))
                    .text_size(px(12.5))
                    .text_color(scheme.on_surface)
                    .child(question)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .child(button(format!("{prefix}-review-merge-yes"), tr("pill.code.review.mergeYes")).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                view.expanded.remove(&yes_id);
                                match merge.clone() {
                                    Merge::Child(key) => view.integrate_child(&key, false, cx),
                                    Merge::Pending(item) => view.integrate_pending(*item, cx),
                                }
                            })))
                            .child(button(format!("{prefix}-review-merge-no"), tr("pill.code.review.mergeNo")).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                view.expanded.remove(&no_id);
                                cx.notify();
                            }))),
                    ),
            );
        }
        block.into_any_element()
    }
}
