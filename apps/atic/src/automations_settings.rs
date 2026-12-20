//! La sección Automatizaciones de la ventana de Ajustes: las reglas «cuando pase X, haz Y»
//! con su interruptor y su botón de borrar, y «Agregar» desde tres recetas. Las reglas y el
//! motor viven en `automations.rs`; aquí se mira su versión cada segundo para releer si un
//! agente (`automations.add`) cambió algo con la ventana abierta.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{div, prelude::*, px, App, ClickEvent, Context, Entity, SharedString, Window};

use crate::automations::{self, NewRule, Rule, RunNote};
use crate::i18n::{t, tf};
use crate::meetings::settings::{button, card, field, heading, row};
use crate::settings::{hsla, AMBER, MUTED, TEXT};
use crate::text_input::TextInput;
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

/// Una regla lista para dibujar: sus textos se arman al releer, no en cada cuadro.
struct RuleRow {
    rule: Rule,
    /// «Cuando … → …» con el filtro y, si falló la última vez, el motivo.
    hint: SharedString,
}

pub struct AutomationsPane {
    rows: Vec<RuleRow>,
    seen: u64,
    /// Las recetas a la vista.
    adding: bool,
    /// La palabra de la receta de avisos.
    keyword: Entity<TextInput>,
    error: Option<SharedString>,
}

pub fn automations_pane(cx: &mut App) -> Entity<AutomationsPane> {
    cx.new(|cx| {
        // Un agente puede crear o borrar reglas, y el motor anota cómo le fue a cada una.
        cx.spawn(async move |pane, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let alive = pane.update(cx, |pane: &mut AutomationsPane, cx| {
                if pane.seen != automations::version() {
                    pane.reload();
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        let keyword = cx.new(|cx| TextInput::new(t("pill.automations.keyword"), hsla(TEXT), hsla(MUTED), hsla(TEXT), cx));
        let mut pane = AutomationsPane { rows: Vec::new(), seen: 0, adding: false, keyword, error: None };
        pane.reload();
        pane
    })
}

/// El evento dicho en una frase que sigue a «Cuando».
fn event_label(name: &str) -> String {
    match name {
        "meeting.summarized" => t("pill.automations.event.meetingSummarized").to_string(),
        "capture.saved" => t("pill.automations.event.captureSaved").to_string(),
        "clipboard.copied" => t("pill.automations.event.clipboardCopied").to_string(),
        "phone.notice" => t("pill.automations.event.phoneNotice").to_string(),
        "phone.file_received" => t("pill.automations.event.phoneFileReceived").to_string(),
        other => other.to_string(),
    }
}

/// «Cuando llegue un aviso del celular, y text contiene «urgente» → Agregar una tarea», más el
/// motivo si la última vez falló.
fn rule_hint(rule: &Rule, last_run: Option<&RunNote>) -> String {
    let action = automations::action_title(&rule.then.action).unwrap_or_else(|| rule.then.action.clone());
    let mut when = event_label(&rule.when);
    for (field, text) in &rule.filter {
        when.push_str(&tf("pill.automations.filterPart", &[("field", field), ("text", text)]));
    }
    let mut hint = tf("pill.automations.ruleHint", &[("when", &when), ("then", &action)]);
    if let Some(note) = last_run.filter(|note| !note.ok) {
        hint.push_str(&tf("pill.automations.lastFailed", &[("error", &note.message)]));
    }
    hint
}

/// Un interruptor con id propio (el de `settings::switch` es estático y aquí hay uno por regla).
fn rule_switch(id: SharedString, on: bool, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> gpui::AnyElement {
    gpui_m3::Switch::new(id, on)
        .on_toggle(move |_, window, cx| on_click(&ClickEvent::default(), window, cx))
        .into_any_element()
}

impl AutomationsPane {
    fn reload(&mut self) {
        self.seen = automations::version();
        let runs: HashMap<String, RunNote> = automations::last_runs();
        self.rows = automations::list()
            .into_iter()
            .map(|rule| {
                let hint = rule_hint(&rule, runs.get(&rule.id)).into();
                RuleRow { rule, hint }
            })
            .collect();
        if let Some(error) = automations::load_error() {
            self.error = Some(error.into());
        }
    }

    fn toggle(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        self.error = automations::set_enabled(id, enabled).err().map(Into::into);
        self.reload();
        cx.notify();
    }

    fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        self.error = automations::remove(id).err().map(Into::into);
        self.reload();
        cx.notify();
    }

    fn use_recipe(&mut self, new: NewRule, cx: &mut Context<Self>) {
        match automations::add(new) {
            Ok(_) => {
                self.error = None;
                self.adding = false;
            }
            Err(error) => self.error = Some(error.into()),
        }
        self.reload();
        cx.notify();
    }

    fn use_notice_recipe(&mut self, cx: &mut Context<Self>) {
        let keyword = self.keyword.read(cx).text().trim().to_string();
        if keyword.is_empty() {
            self.error = Some(t("pill.automations.keywordEmpty").into());
            cx.notify();
            return;
        }
        let name = tf("pill.automations.recipe.notice.name", &[("text", &keyword)]);
        self.use_recipe(automations::recipe_notice_to_task(&name, &keyword), cx);
        if !self.adding {
            self.keyword.update(cx, |input, cx| input.clear(cx));
        }
    }

    fn recipes(&self, cx: &mut Context<Self>) -> gpui::Div {
        card()
            .child(row(
                t("pill.automations.recipe.meeting.title"),
                t("pill.automations.recipe.meeting.hint"),
                button(
                    "automation-recipe-meeting".into(),
                    t("pill.automations.use"),
                    cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.use_recipe(automations::recipe_meeting_to_phone(t("pill.automations.recipe.meeting.name")), cx)
                    }),
                ),
            ))
            .child(row(
                t("pill.automations.recipe.capture.title"),
                t("pill.automations.recipe.capture.hint"),
                button(
                    "automation-recipe-capture".into(),
                    t("pill.automations.use"),
                    cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.use_recipe(automations::recipe_capture_to_phone(t("pill.automations.recipe.capture.name")), cx)
                    }),
                ),
            ))
            .child(row(
                t("pill.automations.recipe.notice.title"),
                t("pill.automations.recipe.notice.hint"),
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(field(&self.keyword))
                    .child(button(
                        "automation-recipe-notice".into(),
                        t("pill.automations.use"),
                        cx.listener(|pane, _: &ClickEvent, _, cx| pane.use_notice_recipe(cx)),
                    )),
            ))
    }
}

impl Render for AutomationsPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_col();

        if self.rows.is_empty() {
            body = body.child(
                div().py(px(24.)).flex().justify_center().child(
                    gpui_m3::EmptyState::new("automations-empty")
                        .shape(gpui_m3::ShapeName::Cookie9)
                        .size(px(56.))
                        .icon("hook")
                        .title(t("pill.automations.emptyTitle"))
                        .text(t("pill.automations.emptyText")),
                ),
            );
        } else {
            let mut rules = card();
            for (index, entry) in self.rows.iter().enumerate() {
                let (switch_id, delete_id) = (entry.rule.id.clone(), entry.rule.id.clone());
                let enabled = entry.rule.enabled;
                rules = rules.child(row(
                    entry.rule.name.clone(),
                    entry.hint.clone(),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(rule_switch(
                            SharedString::from(format!("automation-switch-{index}")),
                            enabled,
                            cx.listener(move |pane, _: &ClickEvent, _, cx| pane.toggle(&switch_id, !enabled, cx)),
                        ))
                        .child(button(
                            SharedString::from(format!("automation-delete-{index}")),
                            t("pill.automations.remove"),
                            cx.listener(move |pane, _: &ClickEvent, _, cx| pane.delete(&delete_id, cx)),
                        )),
                ));
            }
            body = body.child(heading(t("pill.automations.rules"))).child(rules);
        }

        body = body.child(div().pt(px(if self.rows.is_empty() { 0. } else { 16. })).child(card().child(row(
            t("pill.automations.add"),
            t("pill.automations.addHint"),
            button(
                "automation-add".into(),
                if self.adding { t("pill.automations.cancel") } else { t("pill.automations.addButton") },
                cx.listener(|pane, _: &ClickEvent, _, cx| {
                    pane.adding = !pane.adding;
                    pane.error = None;
                    cx.notify();
                }),
            ),
        ))));
        if self.adding {
            body = body.child(heading(t("pill.automations.recipes"))).child(self.recipes(cx));
        }

        body.children(self.error.clone().map(|error| {
            // Un error va en el color de error del esquema, no en el de aviso.
            let color = crate::theme::expressive().map_or_else(|| hsla(AMBER), |t| t.bad);
            div().pt(px(8.)).px(px(4.)).type_style(type_scale::BODY_MEDIUM).text_color(color).child(error)
        }))
    }
}
