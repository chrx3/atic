//! Configuración en Expressive: un diálogo con las pestañas «General» (conversaciones,
//! avisos, chat y barra lateral), «Claude» (versión, cuenta y los valores por defecto
//! del proyecto), «Apariencia», «Atajos», «Agentes» y «Teléfono» (el mismo panel de los
//! Ajustes de la pill). Lo que antes estaba suelto en el menú `/` y la paleta también
//! está aquí, sin dejar de estar allá.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, FontWeight, SharedString, Window};
use gpui_m3::{
    Button, ButtonSize, ColorSwatches, Dialog, HsvPicker, IconButton, ListGroup, LoadingIndicator, NavItem, Segment, SegmentedButtons, SelectCard, Shape,
    ShapeName, Tone,
};
use serde_json::{json, Value};

use super::enter::Enter;
use super::style::{t, Mode, Style};
use crate::i18n::{t as tr, tf};
use super::CodeView;

/// Icono y clave del título de cada pestaña (se traduce al dibujarla).
/// El orden es el de `settings_search` (`GENERAL_TAB`, `CLAUDE_TAB`…).
const TABS: [(&str, &str); 6] = [
    ("gear", "pill.code.settingsM3.tabGeneral"),
    ("spark", "pill.code.settingsM3.tabClaude"),
    ("palette", "pill.code.settingsM3.tabAppearance"),
    ("command", "pill.code.settingsM3.tabShortcuts"),
    ("plug", "pill.code.settingsM3.tabAgents"),
    ("smartphone", "pill.code.settingsM3.tabPhone"),
];

/// Lo que dice `claudeInfo`: versión instalada, la última publicada y dónde está.
#[derive(Clone, Default, Debug)]
pub struct ClaudeInfo {
    pub checking: bool,
    pub version: Option<String>,
    pub latest: Option<String>,
    pub path: Option<String>,
    pub target: Option<String>,
    pub error: Option<String>,
}

/// Cómo está la instalación de Claude Code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Health {
    Checking,
    Failed,
    Missing,
    Unchecked,
    Outdated,
    Current,
}

impl Health {
    pub(super) fn color(self, t: &super::style::Tokens) -> gpui::Hsla {
        match self {
            Health::Checking | Health::Unchecked => t.faint,
            Health::Failed | Health::Missing => t.bad,
            Health::Outdated => t.warn,
            Health::Current => t.ok,
        }
    }
}

/// La publicada es más nueva que la instalada. Puede ser más vieja: `claude`
/// se actualiza desde su canal (`next` va antes que `latest` en npm).
pub(super) fn is_outdated(info: &ClaudeInfo) -> bool {
    let (Some(v), Some(l)) = (&info.version, &info.latest) else {
        return false;
    };
    match (version_parts(v), version_parts(l)) {
        (Some(v), Some(l)) => l > v,
        _ => v != l,
    }
}

/// «2.1.319 (Claude Code)» → [2, 1, 319].
fn version_parts(text: &str) -> Option<Vec<u64>> {
    let core = text.split_whitespace().next()?.split(['-', '+']).next()?;
    core.split('.').map(|part| part.parse().ok()).collect()
}

/// El estado de la instalación y su texto (el mismo en los tres estilos).
pub(super) fn claude_health(info: &ClaudeInfo) -> (Health, String) {
    if info.checking {
        (Health::Checking, tr("pill.code.settingsM3.checking").into())
    } else if let Some(error) = &info.error {
        (Health::Failed, error.clone())
    } else if info.version.is_none() {
        (Health::Missing, tr("pill.code.settingsM3.notFound").into())
    } else if info.latest.is_none() {
        (Health::Unchecked, tr("pill.code.settingsM3.cannotCheck").into())
    } else if is_outdated(info) {
        (Health::Outdated, tf("pill.code.settingsM3.newVersion", &[("version", &info.latest.clone().unwrap_or_default())]))
    } else {
        (Health::Current, tr("pill.code.settingsM3.upToDate").into())
    }
}

pub(super) fn plan_label(plan: &str) -> String {
    match plan {
        "max" => "Max".into(),
        "pro" => "Pro".into(),
        "team" => "Team".into(),
        "enterprise" => "Enterprise".into(),
        "free" => tr("pill.code.settingsM3.planFree").into(),
        other => other.to_string(),
    }
}

/// `C:\Users\x\…` → `~\…`.
pub(super) fn short_home(path: &str) -> String {
    match crate::paths::home().map(|h| h.to_string_lossy().into_owned()).ok_or(std::env::VarError::NotPresent) {
        Ok(home) if path.starts_with(&home) => format!("~{}", &path[home.len()..]),
        _ => path.to_string(),
    }
}

/// Un ajuste con el control debajo del texto, en la misma tarjeta: para controles anchos
/// (3 o más segmentos, chips con wrap, descripciones largas). Lo estrecho va a la derecha.
fn stacked(row: gpui_m3::SettingRow, control: impl IntoElement) -> gpui::Div {
    div().flex().flex_col().gap(px(10.)).child(row).child(div().flex().child(control))
}

impl CodeView {
    /// Pide la versión de Claude Code (al abrir Configuración o al volver a comprobar).
    pub(super) fn check_claude(&mut self, cx: &mut Context<Self>) {
        self.claude_info = Some(ClaudeInfo { checking: true, ..Default::default() });
        self.request("claudeInfo", json!({}), cx, |view, reply, _| {
            let text = |value: &Value, name: &str| value.get(name).and_then(Value::as_str).map(str::to_string);
            view.claude_info = Some(match reply {
                Ok(info) => ClaudeInfo {
                    checking: false,
                    version: text(&info, "version"),
                    latest: text(&info, "latest"),
                    path: text(&info, "path"),
                    target: text(&info, "target"),
                    error: None,
                },
                Err(error) => ClaudeInfo { error: Some(error), ..Default::default() },
            });
        });
    }

    pub(super) fn update_claude(&mut self, cx: &mut Context<Self>) {
        self.updating_claude = true;
        self.update_log.clear();
        self.update_result = None;
        self.request("claudeUpdate", json!({}), cx, |view, reply, cx| {
            view.updating_claude = false;
            view.update_result = Some(match reply {
                Ok(result) if result.get("ok").and_then(Value::as_bool).unwrap_or(false) => {
                    let version = result.get("version").and_then(Value::as_str).unwrap_or("?");
                    (true, tf("pill.code.settingsM3.updated", &[("version", &version)]))
                }
                Ok(result) => {
                    let message = result.get("message").and_then(Value::as_str).map(str::to_string);
                    let code = result.get("code").map(|c| c.to_string()).unwrap_or_else(|| "?".into());
                    (false, message.unwrap_or_else(|| tf("pill.code.settingsM3.updateFailed", &[("code", &code)])))
                }
                Err(error) => (false, error),
            });
            view.check_claude(cx);
            // La conversación vacía visible usa la versión nueva (y su lista de modelos).
            if view.update_result.as_ref().is_some_and(|(ok, _)| *ok) {
                view.restart_idle_chat(cx);
            }
        });
    }

    pub(super) fn settings_m3(&self, progress: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let mut nav = div()
            .w(px(232.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(12.))
            .py(px(22.))
            // GPUI recorta a los hijos con un rectángulo, no con las esquinas de la tarjeta:
            // sin estas esquinas, el fondo de la columna asomaba cuadrado a la izquierda.
            .rounded_tl(px(28.))
            .rounded_bl(px(28.))
            .bg(scheme.surface_container_low)
            .child(div().px(px(16.)).pb(px(16.)).text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(t.text).child(tr("pill.code.settingsM3.title")));
        for (index, (icon, label)) in TABS.iter().enumerate() {
            nav = nav.child(
                NavItem::new(("settings-tab", index), tr(*label)).icon(*icon).large(true).tone(Tone::Primary).selected(self.settings_tab == index).on_click(
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.settings_tab = index;
                        view.settings_scroll.set_offset(gpui::point(px(0.), px(0.)));
                        view.clear_settings_search(cx);
                        if index == super::settings_search::AGENTS_TAB {
                            view.load_agent_versions(cx);
                        }
                        cx.notify();
                    }),
                ),
            );
        }
        // Con algo escrito en el buscador, los resultados de todas las pestañas reemplazan la pestaña.
        let query = self.settings_query(cx);
        let searching = !query.is_empty();
        let content = if searching {
            self.settings_results(&query, true, cx)
        } else {
            use super::settings_search::{AGENTS_TAB, APPEARANCE_TAB, CLAUDE_TAB, GENERAL_TAB, PHONE_TAB};
            match self.settings_tab {
                GENERAL_TAB => self.general_tab(cx),
                CLAUDE_TAB => self.claude_tab(cx),
                APPEARANCE_TAB => self.appearance_tab(cx),
                AGENTS_TAB => self.agents_tab(cx),
                PHONE_TAB => self.phone_tab(cx),
                _ => self.shortcuts_tab(cx),
            }
        };
        // La entrada animada corre solo al abrir el diálogo: el id es estable y el estado de
        // `Enter` vive mientras el elemento se dibuja (se descarta al cerrar el diálogo), así
        // que cambiar de pestaña o buscar no la repite.
        let content = Enter::new("settings-in").from(0., 12.).delay(0.04).apply(div(), window, cx).child(content);
        let body = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .pl(px(26.))
                    .pr(px(14.))
                    .pt(px(18.))
                    .pb(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(26.)).font_weight(FontWeight::BOLD).text_color(t.text).child(if searching { tr("pill.code.settingsM3.results") } else { tr(TABS[self.settings_tab.min(TABS.len() - 1)].1) }))
                    .child(IconButton::new("settings-close", "x").size(px(32.)).target(px(40.)).tooltip(tr("pill.code.settingsM3.closeTooltip")).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.settings_open = false;
                        cx.notify();
                    }))),
            )
            .child(div().pl(px(26.)).pr(px(22.)).pt(px(4.)).pb(px(10.)).child(div().rounded_full().bg(scheme.surface_container_highest).child(self.settings_search.clone())))
            .child(div().h(px(1.)).mx(px(26.)).bg(scheme.outline_variant))
            .child(
                div()
                    .id("settings-content")
                    .track_scroll(&self.settings_scroll)
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .pl(px(26.))
                    .pr(px(22.))
                    .pt(px(14.))
                    .pb(px(24.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(content),
            );
        Dialog::new("settings")
            .exit(progress)
            // Más grande que antes (820×600): casi todo quedaba bajo el scroll.
            .sized(px(960.), px(700.))
            .padding(px(0.))
            .radius(px(28.))
            .on_dismiss(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.settings_open = false;
                view.model_pref_filter.update(cx, |field, cx| field.set_text("", cx));
                cx.notify();
            }))
            .child(div().size_full().flex().child(nav).child(body))
            .into_any_element()
    }

    fn claude_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let info = self.claude_info.clone().unwrap_or_default();
        let outdated = is_outdated(&info);
        let (bg, fg, mark) =
            if outdated { (scheme.tertiary_container, scheme.on_tertiary_container, scheme.tertiary) } else { (scheme.primary_container, scheme.on_primary_container, scheme.primary) };
        let (health, status) = claude_health(&info);
        let status_color = health.color(&t);
        // Compacta: lo que más se mira en esta pestaña no es la versión.
        let mut shape = Shape::new(ShapeName::Sunny).size(px(40.)).color(mark).child(gpui_m3::Icon::new("spark").size(px(17.)).color(scheme.on_primary));
        if self.updating_claude {
            shape = shape.breathe(ShapeName::Cookie9, 1.6);
        }
        let action: AnyElement = if self.updating_claude {
            div().h(px(48.)).flex().items_center().gap(px(8.)).font_weight(FontWeight::BOLD).child(LoadingIndicator::new().size(px(28.))).child(tr("pill.code.settingsM3.updating")).into_any_element()
        } else if outdated {
            Button::new("claude-update", tf("pill.code.settingsM3.updateTo", &[("version", &info.latest.clone().unwrap_or_default())]))
                .filled()
                .icon("up")
                .size(ButtonSize::Medium)
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.update_claude(cx)))
                .into_any_element()
        } else {
            Button::new("claude-check", tr("pill.code.settingsM3.checkUpdate"))
                .tonal()
                .icon("refresh")
                .size(ButtonSize::Medium)
                .disabled(info.version.is_none())
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.check_claude(cx)))
                .into_any_element()
        };
        let hero = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .pl(px(14.))
            .pr(px(16.))
            .py(px(12.))
            .rounded(px(28.))
            .bg(bg)
            .text_color(fg)
            .child(shape)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).opacity(0.8).child("Claude Code"))
                    .child(div().text_size(px(22.)).font_weight(FontWeight::EXTRA_BOLD).line_height(px(26.)).child(info.version.clone().unwrap_or_else(|| "—".into())))
                    .child(
                        div().flex().min_w(px(0.)).child(
                            div()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .mt(px(4.))
                                .pl(px(9.))
                                .pr(px(12.))
                                .py(px(4.))
                                .rounded_full()
                                .bg(status_color.opacity(0.12))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(status_color)
                                .child(div().size(px(7.)).flex_none().rounded_full().bg(status_color))
                                .child(div().min_w(px(0.)).truncate().child(status)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.))
                    .child(action)
                    .child(
                        Button::new("claude-recheck", if info.checking { tr("pill.code.settingsM3.checking") } else { tr("pill.code.settingsM3.recheck") })
                            .text()
                            .size(ButtonSize::Small)
                            .disabled(info.checking || self.updating_claude)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.check_claude(cx))),
                    ),
            );
        let mono = |text: String| div().font_family(gpui_m3::theme::MONO_FONT_FAMILY).text_size(px(12.)).font_weight(FontWeight::BOLD).child(text);
        let path = info.path.clone().map(|p| short_home(&p)).unwrap_or_else(|| "—".into());
        let install = ListGroup::new()
            .title(tr("pill.code.settingsM3.install"))
            .row(tr("pill.code.settingsM3.installedVersion"), mono(info.version.clone().unwrap_or_else(|| "—".into())))
            .row(tr("pill.code.settingsM3.latestVersion"), mono(info.latest.clone().unwrap_or_else(|| "—".into())))
            .row(tr("pill.code.settingsM3.executable"), div().id("claude-path").max_w(px(280.)).truncate().tooltip(crate::hover::tip_text(SharedString::from(info.target.clone().or(info.path.clone()).unwrap_or_default()))).child(mono(path)));
        let mut column = div().flex().flex_col().gap(px(16.)).child(hero);
        if !self.update_log.is_empty() || self.update_result.is_some() {
            let mut group = div().flex().flex_col().gap(px(8.));
            if let Some((ok, text)) = &self.update_result {
                group = group.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .text_color(if *ok { t.ok } else { t.bad })
                        .child(gpui_m3::Icon::new(if *ok { "check" } else { "x" }).size(px(15.)).color(if *ok { t.ok } else { t.bad }))
                        .child(div().flex_1().min_w(px(0.)).child(text.clone())),
                );
            }
            if !self.update_log.is_empty() {
                group = group.child(
                    div()
                        .id("update-log")
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .p(px(10.))
                        .rounded(px(12.))
                        .bg(t.editor)
                        .font_family(gpui_m3::theme::MONO_FONT_FAMILY)
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .child(self.update_log.clone()),
                );
            }
            column = column.child(group);
        }
        column = column.child(install);
        if let Some((email, plan, organization)) = &self.account {
            let mut account = ListGroup::new().title(tr("pill.code.settingsM3.account"));
            if let Some(email) = email {
                account = account.row(tr("pill.code.settingsM3.signedIn"), div().max_w(px(280.)).truncate().font_weight(FontWeight::BOLD).child(email.clone()));
            }
            if let Some(plan) = plan {
                account = account.row(tr("pill.code.settingsM3.plan"), div().font_weight(FontWeight::BOLD).child(plan_label(plan)));
            }
            if let Some(organization) = organization {
                account = account.row(tr("pill.code.settingsM3.organization"), div().max_w(px(280.)).truncate().font_weight(FontWeight::BOLD).child(organization.clone()));
            }
            column = column.child(account);
        }
        // Lo que de verdad se configura de Claude: los valores del proyecto abierto.
        column = column.child(self.project_defaults_m3(cx));
        column
            .child(div().px(px(6.)).text_size(px(12.5)).line_height(px(19.)).text_color(t.muted).child(
                tr("pill.code.settingsM3.sameClaude"),
            ))
            .into_any_element()
    }

    /// «Permisos sin preguntar por defecto»: las conversaciones nuevas parten sin pedir permisos.
    pub(super) fn set_bypass_by_default(&mut self, on: bool, cx: &mut Context<Self>) {
        self.configs.bypass_by_default = on;
        self.configs.save();
        if let Some(workspace) = self.config_workspace() {
            self.apply_bypass_default(workspace);
        }
        cx.notify();
    }

    /// «El orquestador decide por sus subagentes»: lo cambian el interruptor y el aviso de
    /// las tarjetas de permiso de subagentes (`permissions.rs`).
    pub(super) fn set_orchestrator_decides(&mut self, on: bool, cx: &mut Context<Self>) {
        self.configs.orchestrator_decides = on;
        self.configs.save();
        // Los permisos que ya esperaban en subagentes ACP se contestan ahora.
        if on {
            let waiting: Vec<String> = self.chats.iter().filter(|c| !c.permissions.is_empty() && c.delegation.as_ref().is_some_and(|d| !d.external)).map(|c| c.key.clone()).collect();
            for key in waiting {
                self.allow_pending_acp(&key, cx);
                self.deny_plan_for_orchestrator(&key, cx);
            }
            // Un subagente Claude parado en una pregunta o un plan: se le avisa al padre.
            let stuck: Vec<String> = self.chats.iter().filter(|c| c.acp.is_none() && !c.permissions.is_empty() && c.delegation.as_ref().is_some_and(|d| !d.external)).map(|c| c.key.clone()).collect();
            for key in stuck {
                self.delegate_permission(&key, cx);
            }
        }
        cx.notify();
    }

    /// El tope de subagentes trabajando a la vez: lo cambian el control de Ajustes y el botón
    /// de la tarjeta de un subagente rechazado por el tope.
    pub(super) fn set_subagent_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        self.configs.subagent_limit = limit.clamp(1, super::config::MAX_SUBAGENT_LIMIT);
        self.configs.save();
        // Con más cupo, los que esperaban en la cola arrancan.
        self.start_queued(cx);
        cx.notify();
    }

    /// El modo de modelos de los subagentes (Ajustes → General): a `model_prefs` y a disco.
    pub(super) fn set_model_mode(&mut self, mode: super::config::ModelMode, cx: &mut Context<Self>) {
        self.configs.model_prefs.mode = mode;
        self.configs.save();
        cx.notify();
    }

    /// El predeterminado de un rol (`backend` y `model` vacíos lo quitan): a `by_role` y a disco.
    pub(super) fn set_role_model(&mut self, role: &str, backend: &str, model: &str, cx: &mut Context<Self>) {
        if backend.is_empty() && model.is_empty() {
            self.configs.model_prefs.by_role.remove(role);
        } else {
            self.configs.model_prefs.by_role.insert(role.to_string(), super::config::ModelRef { backend: backend.to_string(), model: model.to_string(), effort: String::new() });
        }
        self.configs.save();
        cx.notify();
    }

    /// El modelo único para toda delegación (vacío lo quita): a `single` y a disco.
    pub(super) fn set_single_model(&mut self, backend: &str, model: &str, cx: &mut Context<Self>) {
        self.configs.model_prefs.single = super::config::ModelRef { backend: backend.to_string(), model: model.to_string(), effort: String::new() };
        self.configs.save();
        cx.notify();
    }

    /// «General»: conversaciones, avisos, chat y barra lateral (los ajustes de Atic Code que
    /// no son de un proyecto).
    fn general_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        use super::config::NotifyMode;
        let view = cx.weak_entity();
        let follow = {
            let view = view.clone();
            SegmentedButtons::new(
                "follow-up-mode",
                vec![Segment::label(tr("pill.code.settingsSearch.followUpSteer")), Segment::label(tr("pill.code.settingsSearch.followUpQueue"))],
                if self.config().follow_up_steer { 0 } else { 1 },
            )
            .on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_defaults(|c| c.follow_up_steer = index == 0, cx));
            })
        };
        let compact = {
            let view = view.clone();
            gpui_m3::Switch::new("compact-idle-switch", self.config().compact_idle).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_defaults(|c| c.compact_idle = on, cx));
            })
        };
        let auto_compact = {
            let view = view.clone();
            // Un umbral puesto a mano que no está entre las opciones se muestra como una más, no como «No».
            let mut choices = super::config::AUTO_COMPACT_CHOICES.to_vec();
            let saved = self.config().auto_compact_tokens;
            if !choices.contains(&saved) {
                choices.push(saved);
                choices.sort_unstable();
            }
            let current = choices.iter().position(|n| *n == saved).unwrap_or(0);
            let labels: Vec<Segment> = choices.iter().map(|n| if *n == 0 { Segment::label(tr("pill.code.settingsSearch.autoCompactOff")) } else { Segment::label(format!("{}k", n / 1000)) }).collect();
            SegmentedButtons::new("auto-compact-at", labels, current).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_defaults(|c| c.auto_compact_tokens = choices[index], cx));
            })
        };
        // ¿Para quién valen? Para todos los proyectos o solo para el de ahora (que sobrescribe lo global).
        let workspace = self.config_workspace();
        let own = workspace.is_some_and(|id| self.configs.conv_overridden(id));
        let project_name = match workspace {
            Some(super::LOOSE) | None => tr("pill.code.settingsSearch.scopeLoose").to_string(),
            Some(id) => self.workspaces.get(id).map(|w| w.name.clone()).unwrap_or_default(),
        };
        let scope = {
            let view = view.clone();
            SegmentedButtons::new(
                "conv-scope",
                vec![Segment::label(tr("pill.code.settingsSearch.scopeAll")), Segment::label(tr("pill.code.settingsSearch.scopeProject"))],
                if own { 1 } else { 0 },
            )
            .on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    if let Some(id) = view.config_workspace() {
                        view.configs.set_conv_overridden(id, index == 1);
                        cx.notify();
                    }
                });
            })
        };
        // Los proyectos con sus propios valores no siguen estos: se nombran para que un «No»
        // global no esconda que otro proyecto igual compacta sus conversaciones.
        let scope_desc = if own {
            tf("pill.code.settingsSearch.scopeProjectDesc", &[("project", &project_name)])
        } else {
            let base = tr("pill.code.settingsSearch.scopeAllDesc").to_string();
            let others: Vec<String> = self
                .configs
                .conv_overrides()
                .into_iter()
                .filter(|id| Some(*id) != workspace)
                .filter_map(|id| self.workspaces.get(id).map(|w| w.name.clone()))
                .collect();
            if others.is_empty() {
                base
            } else {
                format!("{base} {}", tf("pill.code.settingsSearch.scopeAllDescOthers", &[("projects", &others.join(", "))]))
            }
        };
        let mut scope_row = div().flex().flex_col().gap(px(8.)).child(scope);
        if own {
            scope_row = scope_row.child(
                Button::new("conv-apply-all", tr("pill.code.settingsSearch.applyAll")).text().size(ButtonSize::Small).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                    if let Some(id) = view.config_workspace() {
                        view.configs.apply_conv_to_all(id);
                        cx.notify();
                    }
                })),
            );
        }
        let conversations = ListGroup::new()
            .title(tr("pill.code.settingsSearch.conversations"))
            .custom_row(stacked(gpui_m3::SettingRow::new("conv-scope-row", tr("pill.code.settingsSearch.scope")).description(scope_desc), scope_row))
            .custom_row(gpui_m3::SettingRow::new("follow-up-row", tr("pill.code.settingsSearch.followUp")).description(tr("pill.code.settingsSearch.followUpDesc")).control(follow))
            .custom_row(gpui_m3::SettingRow::new("compact-idle-row", tr("pill.code.settingsSearch.compactIdle")).description(tr("pill.code.settingsSearch.compactIdleDesc")).control(compact))
            .custom_row(stacked(gpui_m3::SettingRow::new("auto-compact-row", tr("pill.code.settingsSearch.autoCompact")).description(tr("pill.code.settingsSearch.autoCompactDesc")), auto_compact));
        let notify_labels = [tr("pill.code.settingsM3.notifySystem"), tr("pill.code.settingsM3.notifySound"), tr("pill.code.settingsM3.notifyBoth"), tr("pill.code.settingsM3.notifyOff")];
        let current_notify = NotifyMode::ALL.iter().position(|m| *m == self.configs.notify).unwrap_or(0);
        let notify = {
            let view = view.clone();
            SegmentedButtons::new("notify-mode", notify_labels.iter().map(|l| Segment::label(*l)).collect::<Vec<_>>(), current_notify).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.configs.notify = NotifyMode::ALL[index];
                    view.configs.save();
                    cx.notify();
                });
            })
        };
        let alerts = ListGroup::new().title(tr("pill.code.settingsM3.notifyTitle")).custom_row(stacked(
            gpui_m3::SettingRow::new("notify-row", tr("pill.code.settingsM3.notifyRow")).description(tr("pill.code.settingsM3.notifyRowDesc")),
            notify,
        ));
        let ctrl_send = self.configs.shortcuts.get("send").is_some_and(|k| k == "ctrl-enter");
        let send = {
            let view = view.clone();
            SegmentedButtons::new("send-key", vec![Segment::label("Enter"), Segment::label("Ctrl+Enter")], if ctrl_send { 1 } else { 0 }).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    let mut next = view.configs.shortcuts.clone();
                    if index == 1 {
                        next.insert("send".into(), "ctrl-enter".into());
                        next.insert("newline".into(), "enter".into());
                    } else {
                        next.remove("send");
                        next.remove("newline");
                    }
                    view.set_shortcuts(next, cx);
                    cx.notify();
                });
            })
        };
        let hide_ok = {
            let view = view.clone();
            gpui_m3::Switch::new("hide-ok-switch", self.configs.hide_ok_tools).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.configs.hide_ok_tools = on;
                    view.configs.save();
                    cx.notify();
                });
            })
        };
        let chat = ListGroup::new()
            .title(tr("pill.code.settingsM3.chatTitle"))
            .custom_row(gpui_m3::SettingRow::new("send-key-row", tr("pill.code.settingsM3.sendWith")).description(tr("pill.code.settingsM3.sendWithDesc")).control(send))
            .custom_row(gpui_m3::SettingRow::new("hide-ok-row", tr("pill.code.settingsM3.hideOkTools")).description(tr("pill.code.settingsM3.hideOkToolsDesc")).control(hide_ok));
        let sidebar_list = {
            let view = view.clone();
            gpui_m3::Switch::new("sidebar-list-switch", self.configs.sidebar_list).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.configs.sidebar_list = on;
                    view.configs.save();
                    cx.notify();
                });
            })
        };
        let split_pick = {
            use super::config::SplitPick;
            let view = view.clone();
            let current = SplitPick::ALL.iter().position(|p| *p == self.configs.split_pick).unwrap_or(0);
            SegmentedButtons::new("split-pick", vec![Segment::label(tr("pill.code.settingsM3.splitAlone")), Segment::label(tr("pill.code.settingsM3.splitReplace"))], current).on_change(
                move |index, _, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.configs.split_pick = SplitPick::ALL[index];
                        view.configs.save();
                        cx.notify();
                    });
                },
            )
        };
        let status_line = {
            let view = view.clone();
            gpui_m3::Switch::new("status-line-switch", self.configs.status_line).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.configs.status_line = on;
                    view.configs.save();
                    cx.notify();
                });
            })
        };
        let window = ListGroup::new()
            .title(tr("pill.code.settingsM3.windowTitle"))
            .custom_row(gpui_m3::SettingRow::new("sidebar-list-row", tr("pill.code.settingsM3.sidebarList")).description(tr("pill.code.settingsM3.sidebarListDesc")).control(sidebar_list))
            .custom_row(gpui_m3::SettingRow::new("status-line-row", tr("pill.code.settingsM3.statusLine")).description(tr("pill.code.settingsM3.statusLineDesc")).control(status_line))
            .custom_row(stacked(
                gpui_m3::SettingRow::new("split-pick-row", tr("pill.code.settingsM3.splitPick")).description(tr("pill.code.settingsM3.splitPickDesc")),
                split_pick,
            ));
        div().flex().flex_col().gap(px(16.)).child(conversations).child(alerts).child(chat).child(window).into_any_element()
    }

    /// «Cómo delegan los subagentes» y «Modelos de los subagentes»: lo que antes
    /// vivía en General, junto a los agentes que esos modelos listan.
    pub(super) fn delegation_sections(&self, cx: &mut Context<Self>) -> gpui::Div {
        let view = cx.weak_entity();
        let decides = {
            let view = view.clone();
            gpui_m3::Switch::new("orchestrator-decides-switch", self.configs.orchestrator_decides).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_orchestrator_decides(on, cx));
            })
        };
        let limit_options = {
            let mut options = vec![2, 4, 6, 8, 12, 16];
            let current = self.configs.subagent_limit();
            if !options.contains(&current) {
                options.push(current);
                options.sort_unstable();
            }
            options
        };
        let subagent_limit = {
            let view = view.clone();
            let current = limit_options.iter().position(|n| *n == self.configs.subagent_limit()).unwrap_or(0);
            let options = limit_options.clone();
            SegmentedButtons::new("subagent-limit", limit_options.iter().map(|n| Segment::label(n.to_string())).collect::<Vec<_>>(), current).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_subagent_limit(options[index], cx));
            })
        };
        let model_modes = [super::config::ModelMode::Orchestrator, super::config::ModelMode::Configured, super::config::ModelMode::Single];
        let current_mode = model_modes.iter().position(|m| *m == self.configs.model_prefs.mode).unwrap_or(0);
        let model_labels =
            [tr("pill.code.settingsM3.modelPrefs.orchestrator"), tr("pill.code.settingsM3.modelPrefs.configured"), tr("pill.code.settingsM3.modelPrefs.single")];
        let model_mode = {
            let view = view.clone();
            SegmentedButtons::new("model-mode", model_labels.iter().map(|l| Segment::label(*l)).collect::<Vec<_>>(), current_mode).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_model_mode(model_modes[index], cx));
            })
        };
        let delegation = ListGroup::new()
            .title(tr("pill.code.settingsM3.delegationTitle"))
            .custom_row(gpui_m3::SettingRow::new("orchestrator-decides-row", tr("pill.code.settingsM3.orchestratorDecides")).description(tr("pill.code.settingsM3.orchestratorDecidesDesc")).control(decides))
            .custom_row(stacked(gpui_m3::SettingRow::new("subagent-limit-row", tr("pill.code.settingsM3.subagentLimit")).description(tr("pill.code.settingsM3.subagentLimitDesc")), subagent_limit))
            .custom_row(stacked(
                gpui_m3::SettingRow::new("model-mode-row", tr("pill.code.settingsM3.modelPrefs.mode")).description(tr("pill.code.settingsM3.modelPrefs.modeDesc")),
                model_mode,
            ));
        div().flex().flex_col().gap(px(16.)).child(delegation).child(self.model_prefs_section(cx))
    }

    /// «Modelos de los subagentes»: lo que el modo elegido muestra. Con el orquestador, una
    /// nota (él decide); con predeterminados, una fila por rol; con modelo único, una sola
    /// fila. Cada fila lista solo lo disponible ahora y deja quitarlo («Sin predeterminado»);
    /// lo guardado que ya no está se muestra atenuado, sin borrarse.
    fn model_prefs_section(&self, cx: &mut Context<Self>) -> ListGroup {
        use super::config::ModelMode;
        let t = t();
        let mut group = ListGroup::new().title(tr("pill.code.settingsM3.modelPrefs.title"));
        if self.configs.model_prefs.mode == ModelMode::Orchestrator {
            return group.custom_row(div().pb(px(4.)).text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.settingsM3.modelPrefs.offNote")));
        }
        let (options, unread, probing) = self.model_pref_options();
        if options.is_empty() {
            if probing {
                group = group.custom_row(div().pb(px(4.)).text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.settingsM3.modelPrefs.reading")));
            } else if unread.is_empty() {
                group = group.custom_row(div().pb(px(4.)).text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.settingsM3.modelPrefs.noAgents")));
            } else {
                group = group.custom_row(self.model_prefs_refresh(cx));
            }
            return group;
        }
        // Un solo buscador para toda la sección: filtra todas las filas en vivo.
        let query = self.model_pref_filter.read(cx).text().to_string();
        let searching = !query.trim().is_empty();
        group = group.custom_row(div().pb(px(4.)).child(self.model_pref_filter.clone()));
        if self.configs.model_prefs.mode == ModelMode::Single {
            group = group.custom_row(stacked(
                gpui_m3::SettingRow::new("model-pref-single", tr("pill.code.settingsM3.modelPrefs.singleRow")).description(tr("pill.code.settingsM3.modelPrefs.singleDesc")),
                self.model_pref_chips(None, &self.configs.model_prefs.single.clone(), &options, &query, cx),
            ));
        } else {
            for role in MODEL_ROLES.iter() {
                let saved = self.configs.model_prefs.by_role.get(*role).cloned().unwrap_or_default();
                // Cada rol colapsado: la cabecera muestra lo elegido y el chevron; abierta,
                // los chips van debajo, en la misma tarjeta.
                let open = role_open(&self.model_roles_open, &query, role);
                let chosen = options.iter().find(|option| option.matches(&saved)).map(|option| option.short_label().to_string()).unwrap_or_else(|| tr("pill.code.settingsM3.modelPrefs.none").to_string());
                let role_key = (*role).to_string();
                let header = gpui_m3::SettingRow::new(SharedString::from(format!("model-pref-role-{role}")), model_pref_role_name(role))
                    .description(model_pref_role_desc(role))
                    .control(
                        div().flex().items_center().gap(px(6.)).child(div().text_size(px(12.)).text_color(t.muted).child(chosen)).child(
                            gpui_m3::Icon::new(if open { "chevron-up" } else { "chevron-down" }).size(px(16.)).color(t.muted),
                        ),
                    )
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if !view.model_roles_open.remove(&role_key) {
                            view.model_roles_open.insert(role_key.clone());
                        }
                        cx.notify();
                    }));
                group = group.custom_row(if open {
                    stacked(header, self.model_pref_chips(Some(*role), &saved, &options, &query, cx)).into_any_element()
                } else {
                    header.into_any_element()
                });
            }
        }
        if searching && !options.iter().any(|option| model_pref_matches(option, &query)) {
            group = group.custom_row(div().pb(px(4.)).text_size(px(12.5)).text_color(t.muted).child(tf("pill.code.settingsM3.modelPrefs.noMatch", &[("query", &query.trim())])));
        }
        if probing {
            group = group.custom_row(div().pb(px(4.)).text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.settingsM3.modelPrefs.reading")));
        } else if !unread.is_empty() {
            group = group.custom_row(self.model_prefs_refresh(cx));
        }
        group
    }

    /// El botón que vuelve a leer los modelos de los agentes instalados (los que aún no se
    /// leyeron): como el «revisar» de la lista de arriba, sin salir de la pestaña.
    fn model_prefs_refresh(&self, cx: &mut Context<Self>) -> gpui::Div {
        div().pb(px(4.)).child(
            Button::new("model-prefs-refresh", tr("pill.code.settingsM3.modelPrefs.refresh"))
                .text()
                .size(ButtonSize::Small)
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                    for cli in view.acp_installed.clone() {
                        view.probe_agent(cli, cx);
                    }
                })),
        )
    }

    /// Lo disponible ahora para los predeterminados: los modelos de Claude (si está
    /// instalado) y los leídos de cada agente ACP instalado; además, qué agentes siguen
    /// sin leerse y si se están leyendo.
    fn model_pref_options(&self) -> (Vec<ModelOption>, Vec<&'static str>, bool) {
        let mut agents: Vec<(&str, &str, Vec<(String, String)>)> = Vec::new();
        let mut unread = Vec::new();
        for agent in &super::acp::AGENTS {
            if !self.acp_installed.contains(&agent.cli) {
                continue;
            }
            match self.acp_drafts.get(agent.cli) {
                Some(draft) => {
                    let mut models = Vec::new();
                    for option in draft.options.iter().filter(|o| o.category == "model") {
                        models.extend(option.choices.iter().map(|c| (c.value.clone(), c.name.clone())));
                    }
                    agents.push((super::delegate::backend_of(Some(agent.cli)), agent.name, models));
                }
                None => unread.push(agent.cli),
            }
        }
        let probing = unread.iter().any(|cli| self.acp_probing.contains(cli));
        let claude = if self.setup.as_ref().is_none_or(|s| s.node && s.claude) { self.models.clone() } else { Vec::new() };
        (available_model_options(&claude, &agents), unread, probing)
    }

    /// Los chips de una fila (un rol o el modelo único): «Sin predeterminado» y
    /// los disponibles agrupados por proveedor, cada grupo con su icono, su nombre y
    /// cuántos trae; OpenCode se sub-agrupa por fabricante y sus duplicados
    /// (`opencode-go/` y `opencode/` del mismo modelo) salen una sola vez, con
    /// insignia «gratis» o «Zen». El nombre corto va en cada chip (el proveedor ya
    /// va en el título del grupo). Con el buscador de la sección vale para todas
    /// las filas y lo elegido sigue aunque no coincida; sin filtro se ve todo, sin
    /// recorte. Lo guardado que ya no está sale atenuado con una nota, sin borrarse.
    fn model_pref_chips(&self, role: Option<&str>, saved: &super::config::ModelRef, options: &[ModelOption], query: &str, cx: &mut Context<Self>) -> gpui::Div {
        let t = t();
        let filtered = filter_model_options(options, saved, query);
        // El filtro va antes: con búsqueda se deduplica igual y lo elegido sigue.
        let deduped = dedupe_model_options(&filtered, saved);
        let groups = group_model_options(&deduped);
        let role_name = role.unwrap_or("single").to_string();
        let mut column = div().flex().flex_col().gap(px(8.));
        let none_on = saved.backend.is_empty() && saved.model.is_empty();
        column = column.child(
            div().flex().flex_wrap().items_center().gap(px(6.)).child(
                // El id lleva el rol: dos filas nunca comparten un resorte aunque se
                // filtren o se reordenen los chips.
                gpui_m3::Chip::new(SharedString::from(format!("model-pref-{role_name}-none")), tr("pill.code.settingsM3.modelPrefs.none")).filter(none_on).on_click({
                    let role_name = role_name.clone();
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if role_name == "single" {
                            view.set_single_model("", "", cx);
                        } else {
                            view.set_role_model(&role_name, "", "", cx);
                        }
                    })
                }),
            ),
        );
        for (agent, models) in &groups {
            // `agent` y `models` viven prestados de `groups`: lo que entra a un
            // cierre o a un chip se copia antes (`agent_name`, `backend`…).
            let agent_name = agent.to_string();
            let mut header = div().flex().items_center().gap(px(6.));
            if let Some(logo) = agent_logo(&agent_name) {
                header = header.child(svg().path(logo).size(px(14.)).flex_none().text_color(t.muted));
            }
            header = header
                .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.muted).child(agent_name.clone()))
                .child(div().text_size(px(11.)).text_color(t.faint).child(format!("· {}", models.len())));
            if agent_name == "OpenCode" {
                let mut section = div().flex().flex_col().gap(px(4.)).child(header);
                for (vendor, items) in group_opencode_vendors(models) {
                    let mut row = div().flex().flex_wrap().items_center().gap(px(6.)).child(div().text_size(px(11.)).text_color(t.muted).child(vendor));
                    for option in items {
                        row = row.child(self.model_pref_chip(&role_name, option, saved, cx));
                    }
                    section = section.child(row);
                }
                column = column.child(section);
            } else {
                // Claude conserva el orden de llegada (los más capaces primero);
                // los demás, en alfabético natural («Kimi K3» antes de «Kimi K3.1 Pro»).
                let mut ordered: Vec<&ModelOption> = models.iter().copied().collect();
                if agent_name != "Claude" {
                    ordered.sort_by(|a, b| natural_cmp(a.short_label(), b.short_label()));
                }
                let mut chips = div().flex().flex_wrap().items_center().gap(px(6.));
                for option in ordered {
                    chips = chips.child(self.model_pref_chip(&role_name, option, saved, cx));
                }
                column = column.child(div().flex().flex_col().gap(px(4.)).child(header).child(chips));
            }
        }
        if !model_pref_known(options, saved) {
            let stale = if saved.backend.is_empty() {
                saved.model.clone()
            } else if saved.model.is_empty() {
                saved.backend.clone()
            } else {
                format!("{} · {}", saved.backend, saved.model)
            };
            column = column.child(div().text_size(px(12.)).text_color(t.muted).child(tf("pill.code.settingsM3.modelPrefs.staleNote", &[("model", &stale)])));
        }
        column
    }

    /// Un chip de modelo: el nombre corto, la insignia («gratis»/«Zen») y su clic.
    /// El id es el modelo (con su rol y su fuente): estable aunque se filtre,
    /// se reordene o crezca la lista. Con ids por posición, dos chips distintos
    /// se peleaban el mismo resorte y la ventana no paraba de dibujarse.
    /// Lo guardado nunca se descartó en el dedupe, así que `on` es el `matches` de siempre.
    fn model_pref_chip(&self, role_name: &str, option: &ModelOption, saved: &super::config::ModelRef, cx: &mut Context<Self>) -> gpui_m3::Chip {
        let (backend, model) = (option.backend.clone(), option.model.clone());
        let on = option.matches(saved);
        let label = option.short_label().to_string();
        let role_name = role_name.to_string();
        let mut chip = gpui_m3::Chip::new(SharedString::from(format!("model-pref-{role_name}-{backend}-{model}")), label);
        chip = match model_badge(option) {
            Some(ModelBadge::Free) => chip.sublabel(tr("pill.code.settingsM3.modelPrefs.badgeFree")),
            Some(ModelBadge::Zen) => chip.sublabel(tr("pill.code.settingsM3.modelPrefs.badgeZen")),
            None => chip,
        };
        chip.filter(on).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
            if role_name == "single" {
                view.set_single_model(&backend, &model, cx);
            } else {
                view.set_role_model(&role_name, &backend, &model, cx);
            }
        }))
    }

    /// Los valores de Claude del proyecto abierto (los de las conversaciones nuevas y de las
    /// que no eligieron otros): modelo, permisos, esfuerzo, razonamiento, modo rápido,
    /// cambiar de modelo al marcar y Remote Control.
    fn project_defaults_m3(&self, cx: &mut Context<Self>) -> ListGroup {
        use super::config;
        let Some(name) = self.workspaces.active().map(|w| w.name.clone()) else {
            return ListGroup::new()
                .title(tr("pill.code.settingsSearch.projectDefaults"))
                .custom_row(gpui_m3::SettingRow::new("defaults-empty", tr("pill.code.settingsFlat.createProject")));
        };
        let config = self.config();
        let view = cx.weak_entity();
        // Modelo: los principales como chips y «Más modelos» para el resto.
        let (shown, more) = config::split_models(&self.models, &config.model);
        let visible: Vec<usize> = if self.more_models { (0..self.models.len()).collect() } else { shown };
        let mut models = div().flex().flex_wrap().items_center().gap(px(6.));
        for index in visible {
            let (id, label) = &self.models[index];
            let id = id.clone();
            models = models.child(gpui_m3::Chip::new(("default-model", index), label.clone()).filter(config.model == id).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                let id = id.clone();
                view.set_defaults(|c| c.model = id, cx)
            })));
        }
        if !more.is_empty() {
            let label = if self.more_models { tr("pill.code.settingsFlat.fewerModels").to_string() } else { tf("pill.code.settingsFlat.moreModels", &[("count", &more.len())]) };
            models = models.child(Button::new("default-more-models", label).text().size(ButtonSize::Small).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.more_models = !view.more_models;
                cx.notify();
            })));
        }
        let modes = {
            let view = view.clone();
            let current = config::MODES.iter().position(|(id, _)| *id == config.permission_mode).unwrap_or(0);
            SegmentedButtons::new("default-mode", config::MODES.iter().map(|(id, _)| Segment::label(config::mode_name(id))).collect::<Vec<_>>(), current).on_change(move |index, _, cx| {
                let id = config::MODES[index].0;
                let _ = view.update(cx, |view, cx| view.set_config(|c| c.permission_mode = id.into(), cx));
            })
        };
        let efforts = {
            let view = view.clone();
            let mut labels = vec![Segment::label(tr("pill.code.settingsFlat.default"))];
            labels.extend(config::EFFORTS.iter().map(|(id, _)| Segment::label(config::effort_name(id))));
            let current = config::EFFORTS.iter().position(|(id, _)| *id == config.effort).map_or(0, |at| at + 1);
            SegmentedButtons::new("default-effort", labels, current).on_change(move |index, _, cx| {
                let effort = if index == 0 { String::new() } else { config::EFFORTS[index - 1].0.to_string() };
                let _ = view.update(cx, |view, cx| view.set_defaults(|c| c.effort = effort.clone(), cx));
            })
        };
        let toggle = |id: &'static str, on: bool, set: fn(&mut config::ClaudeConfig, bool)| {
            let view = view.clone();
            gpui_m3::Switch::new(id, on).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_config(|c| set(c, on), cx));
            })
        };
        let bypass_default = {
            let view = view.clone();
            gpui_m3::Switch::new("bypass-by-default-switch", self.configs.bypass_by_default).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_bypass_by_default(on, cx));
            })
        };
        let group = ListGroup::new()
            .title(tf("pill.code.settingsM3.projectDefaultsFor", &[("name", &name)]))
            .custom_row(stacked(gpui_m3::SettingRow::new("default-model-row", tr("pill.code.settingsM3.model")).description(tr("pill.code.settingsSearch.modelDesc")), models))
            .custom_row(stacked(
                gpui_m3::SettingRow::new("default-mode-row", tr("pill.code.settingsFlat.permissions")).description(tr("pill.code.settingsSearch.permissionsDesc")),
                modes,
            ))
            .custom_row(gpui_m3::SettingRow::new("bypass-by-default-row", tr("pill.code.settingsM3.bypassByDefault")).description(tr("pill.code.settingsM3.bypassByDefaultDesc")).control(bypass_default))
            .custom_row(stacked(
                gpui_m3::SettingRow::new("default-effort-row", tr("pill.code.settingsSearch.effort")).description(tr("pill.code.settingsSearch.effortDesc")),
                efforts,
            ))
            .custom_row(gpui_m3::SettingRow::new("default-thinking-row", tr("pill.code.settingsSearch.reasoning")).description(tr("pill.code.settingsSearch.reasoningDesc")).control(toggle("default-thinking", config.thinking, |c, on| c.thinking = on)))
            .custom_row(gpui_m3::SettingRow::new("default-fast-row", tr("pill.code.agentMenu.fastMode")).control(toggle("default-fast", config.fast_mode, |c, on| c.fast_mode = on)))
            .custom_row(gpui_m3::SettingRow::new("default-flag-row", tr("pill.code.agentMenu.switchOnFlag")).control(toggle("default-flag", config.switch_model_on_flag, |c, on| c.switch_model_on_flag = on)))
            .custom_row(gpui_m3::SettingRow::new("default-remote-row", "Remote Control").description(tr("pill.code.usage.rcOffTip")).control(toggle("default-remote", config.remote_control, |c, on| c.remote_control = on)));
        // Autónomo, sin preguntar: advertencia corta (el predeterminado de fábrica sigue
        // siendo preguntar; nadie llega aquí sin elegirlo a propósito).
        if config::AutonomyLevel::of_mode(&config.permission_mode).is_autonomous() {
            group.custom_row(
                div()
                    .px(px(6.))
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(gpui_m3::Theme::of(cx).warning)
                    .child(tr("pill.code.settingsM3.autonomyWarn")),
            )
        } else {
            group
        }
    }

    /// «Teléfono»: el mismo panel de los Ajustes de la pill (vincular, dispositivos y
    /// permisos), creado la primera vez que se abre la pestaña.
    fn phone_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let existing = self.phone_pane.borrow().clone();
        let pane = match existing {
            Some(pane) => pane,
            None => {
                let pane = crate::phone_settings::phone_pane(cx);
                *self.phone_pane.borrow_mut() = Some(pane.clone());
                pane
            }
        };
        pane.into_any_element()
    }

    pub(super) fn appearance_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let hints = [tr("pill.code.settingsM3.hintFormal"), tr("pill.code.settingsM3.hintExpressive"), tr("pill.code.settingsM3.hintGlass")];
        let mut cards = div().flex().gap(px(8.));
        for (index, (style, label)) in Style::ALL.iter().enumerate() {
            let style = *style;
            cards = cards.child(
                // `min_w_0`: sin él la tarjeta no baja de su contenido y se sale del grupo.
                div().flex_1().min_w_0().child(
                    SelectCard::new(("style-card", index), *label)
                        .preview(style_swatch(style))
                        .hint(hints[index])
                        .selected(self.configs.style == style)
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            let mode = view.configs.mode;
                            view.set_appearance(style, mode, window, cx);
                        })),
                ),
            );
        }
        let modes = [Mode::Light, Mode::Dark, Mode::System];
        let current = modes.iter().position(|m| *m == self.configs.mode).unwrap_or(2);
        let set_mode = cx.listener(move |view, index: &usize, window, cx| {
            let style = view.configs.style;
            view.set_appearance(style, modes[*index], window, cx);
        });
        let segmented = SegmentedButtons::new("color-mode", vec![Segment::label(tr("pill.code.settingsM3.light")), Segment::label(tr("pill.code.settingsM3.dark")), Segment::label(tr("pill.code.settingsM3.system"))], current)
            .on_change(move |index, window, cx| set_mode(&index, window, cx));
        let fonts = super::config::CodeFont::ALL;
        let current_font = fonts.iter().position(|f| *f == self.configs.font).unwrap_or(0);
        let set_font = cx.listener(move |view, index: &usize, window, cx| view.set_code_font(fonts[*index], window, cx));
        let font_buttons = SegmentedButtons::new("code-font", fonts.iter().map(|f| Segment::label(f.label())), current_font).on_change(move |index, window, cx| set_font(&index, window, cx));
        let mut column = div().flex().flex_col().gap(px(16.));
        // Con un solo estilo (`appearance::ONLY_EXPRESSIVE`) no hay nada que elegir.
        if !crate::appearance::ONLY_EXPRESSIVE {
            column = column.child(ListGroup::new().title(tr("pill.code.settingsM3.style")).custom_row(cards));
        }
        column
            .child(ListGroup::new().title(tr("pill.code.settingsM3.colorMode")).custom_row(div().flex().child(segmented)))
            .child(ListGroup::new().title(tr("pill.code.config.font")).custom_row(div().flex().child(font_buttons)))
            .child(ListGroup::new().title(tr("pill.code.settingsM3.chatWidth")).custom_row(self.chat_width_cards(cx)))
            .child(ListGroup::new().title(tr("pill.code.settingsM3.accent")).custom_row(self.accent_picker_ui(cx)))
            .child(self.status_chip_switches(cx))
            .into_any_element()
    }

    /// Un switch por cada chip de la fila bajo la caja (el modo siempre se ve).
    fn status_chip_switches(&self, cx: &mut Context<Self>) -> ListGroup {
        let view = cx.weak_entity();
        let mut list = ListGroup::new().title(tr("pill.code.settingsM3.statusChips"));
        for (id, label) in super::config::STATUS_CHIPS {
            let view = view.clone();
            let switch = gpui_m3::Switch::new(SharedString::from(format!("status-chip-{id}")), self.configs.status_shown(id)).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.configs.set_status_shown(id, on);
                    view.configs.save();
                    cx.notify();
                });
            });
            list = list.custom_row(gpui_m3::SettingRow::new(SharedString::from(format!("status-chip-row-{id}")), tr(label)).control(switch));
        }
        list
    }

    /// Las tarjetas del ajuste «Ancho del chat»: el adelanto de la columna y su nombre.
    /// (Estrecho, Medio, Amplio y Muy amplio son anchos de lectura; Completo, todo el ancho.)
    pub(super) fn chat_width_cards(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let labels = [tr("pill.code.settingsM3.widthFull"), tr("pill.code.settingsM3.widthNarrow"), tr("pill.code.settingsM3.widthMedium"), tr("pill.code.settingsM3.widthWide"), tr("pill.code.settingsM3.widthXWide")];
        let current = super::config::chat_width_index(self.configs.chat_width);
        let mut row = div().flex().gap(px(8.));
        for (index, label) in labels.iter().enumerate() {
            let on = index == current;
            let width = super::config::CHAT_WIDTHS[index];
            let tip: gpui::SharedString = if width <= 0. {
                tr("pill.code.settingsM3.widthFullTip").into()
            } else {
                tf("pill.code.settingsM3.widthTip", &[("width", &format!("{width:.0}"))]).into()
            };
            row = row.child(
                div()
                    .id(("chat-width", index))
                    .flex_1()
                    .min_w(px(0.))
                    .p(px(6.))
                    .rounded(px(16.))
                    .border_2()
                    .border_color(if on { t.accent } else { t.border })
                    .when(on, |el| el.bg(t.accent_soft))
                    .when(!on, |el| el.hover(|el| el.bg(t.hover)))
                    .cursor_pointer()
                    .tooltip(crate::hover::tip_text(tip))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.set_chat_width(width, cx)))
                    .child(chat_width_swatch(width))
                    .child(
                        div()
                            .pt(px(5.))
                            .text_center()
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if on { t.on_accent_soft } else { t.text })
                            .child(*label),
                    ),
            );
        }
        row.into_any_element()
    }

    /// El acento del espacio: los nueve sugeridos de la referencia, uno propio con el
    /// selector HSV y «Restablecer». Vale para el estilo de ahora.
    pub(super) fn accent_picker_ui(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let Some(workspace) = self.config_workspace() else {
            return div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.settingsM3.openSpace")).into_any_element();
        };
        let style = self.configs.style;
        let presets = style.accent_presets();
        let custom = self.configs.accent(workspace, style);
        let current = custom.unwrap_or(presets[0]);
        let place = if workspace == super::LOOSE {
            tr("pill.code.settingsM3.looseChats").to_string()
        } else {
            self.workspaces.get(workspace).map(|w| format!("«{}»", w.name)).unwrap_or_default()
        };
        let set = cx.listener(|view, color: &gpui::Hsla, _, cx| view.set_accent_color(Some(super::style::rgb_of(*color)), cx));
        let pick = cx.listener(|view, color: &gpui::Hsla, _, cx| view.set_accent_color(Some(super::style::rgb_of(*color)), cx));
        let swatches = ColorSwatches::new("accent-swatches", presets.iter().map(|rgb| super::style::hsla_of(*rgb)))
            .current(super::style::hsla_of(current))
            .custom(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.accent_picker = !view.accent_picker;
                cx.notify();
            }))
            .on_change(move |color, window, cx| set(&color, window, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(12.5)).text_color(t.muted).child(tf("pill.code.settingsM3.onlyFor", &[("place", &place)])))
            .child(swatches)
            .when(self.accent_picker, |el| {
                el.child(HsvPicker::new("accent-hsv", super::style::hsla_of(current)).width(px(280.)).on_change(move |color, window, cx| pick(&color, window, cx)))
            })
            .child(
                div().flex().child(
                    Button::new("accent-reset", tr("pill.code.settingsM3.reset"))
                        .text()
                        .icon("refresh")
                        .size(ButtonSize::Small)
                        .disabled(custom.is_none())
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.accent_picker = false;
                            view.set_accent_color(None, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

/// Los roles con predeterminado por tarea, en el orden en que se muestran.
pub(super) const MODEL_ROLES: [&str; 6] = ["implementation", "research", "review", "design", "test", "general"];

/// Una opción disponible ahora para los predeterminados: qué se guarda y cómo se ve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModelOption {
    pub backend: String,
    pub model: String,
    /// Quién la ofrece («Claude», «Codex»…).
    pub agent: String,
    /// El modelo legible («Opus 4.5», «GPT-5»).
    pub label: String,
}

impl ModelOption {
    /// Cómo se ve en su chip («Codex · GPT-5»).
    pub fn choice_label(&self) -> String {
        format!("{} · {}", self.agent, self.label)
    }

    /// Cómo se ve en su chip dentro de su grupo («GPT-5»): el proveedor ya va
    /// en el título del grupo. `choice_label` no cambia (los menús la usan).
    pub fn short_label(&self) -> &str {
        &self.label
    }

    /// Es lo guardado (backend y modelo exactos).
    pub fn matches(&self, saved: &super::config::ModelRef) -> bool {
        self.backend == saved.backend && self.model == saved.model
    }
}

/// Las opciones con lo disponible ahora: los modelos de Claude y los leídos de cada
/// agente instalado (`agents`: backend, nombre y sus pares valor/nombre). Claude
/// primero y sin duplicados. Pura, sin I/O.
pub(super) fn available_model_options(claude: &[(String, String)], agents: &[(&str, &str, Vec<(String, String)>)]) -> Vec<ModelOption> {
    let mut out: Vec<ModelOption> = Vec::new();
    let mut push = |backend: &str, agent: &str, value: &str, label: String| {
        if !out.iter().any(|o| o.backend == backend && o.model == value) {
            out.push(ModelOption { backend: backend.to_string(), model: value.to_string(), agent: agent.to_string(), label });
        }
    };
    for (id, _) in claude {
        if id.is_empty() {
            continue;
        }
        push("claude", "Claude", id, super::config::model_name(claude, id));
    }
    for (backend, agent, models) in agents {
        for (value, name) in models {
            let (label, _, _) = super::acp::model_entry(value, name);
            push(backend, agent, value, label);
        }
    }
    out
}

/// El orden de cada proveedor en las filas: Claude primero y luego los agentes
/// en el orden de `acp::AGENTS`; lo desconocido, al final por nombre. Pura.
pub(super) fn model_provider_order(agent: &str) -> (usize, String) {
    if agent == "Claude" {
        return (0, String::new());
    }
    match super::acp::AGENTS.iter().position(|known| known.name == agent) {
        Some(index) => (index + 1, String::new()),
        None => (usize::MAX, agent.to_lowercase()),
    }
}

/// Las opciones agrupadas por proveedor para las filas: cada proveedor una vez,
/// en `model_provider_order`, y dentro cada modelo en el orden en que llegó
/// (Claude trae los más capaces primero). Pura, sin UI.
pub(super) fn group_model_options<'a>(options: &[&'a ModelOption]) -> Vec<(&'a str, Vec<&'a ModelOption>)> {
    let mut groups: Vec<(&'a str, Vec<&'a ModelOption>)> = Vec::new();
    for option in options {
        match groups.iter_mut().find(|(name, _)| *name == option.agent) {
            Some((_, list)) => list.push(*option),
            None => groups.push((option.agent.as_str(), vec![*option])),
        }
    }
    groups.sort_by_key(|(name, _)| model_provider_order(name));
    groups
}

/// El logo del agente para el encabezado de su grupo (`agents.rs`): `None` si no
/// hay (el encabezado va solo con el nombre). «Claude» no está en `AGENTS` con ese
/// nombre (ahí es «Claude Code»): se resuelve aparte. Pura.
pub(super) fn agent_logo(agent_name: &str) -> Option<&'static str> {
    if agent_name == "Claude" {
        return Some("icons/agents/claude.svg");
    }
    crate::agents::AGENTS.iter().find(|agent| agent.name == agent_name).map(|agent| agent.logo)
}

/// El fabricante de un modelo de OpenCode para su sub-grupo, del id sin la fuente
/// (`opencode-go/` u `opencode/`): el tramo hasta el primer `-` o dígito
/// (`deepseek-v4.1-flash` → DeepSeek, `kimi-k3.1-pro` → Kimi). Lo que no tiene
/// fabricante claro (Beam, Big Pickle, Flint…) va junto en «Otros». Pura.
pub(super) fn model_vendor(model_id: &str) -> String {
    let bare = model_id.split('/').next_back().unwrap_or(model_id);
    let end = bare.char_indices().find(|(_, c)| *c == '-' || *c == '_' || c.is_ascii_digit()).map(|(index, _)| index).unwrap_or(bare.len());
    match bare[..end].to_ascii_lowercase().as_str() {
        "deepseek" => "DeepSeek".into(),
        "qwen" => "Qwen".into(),
        "kimi" => "Kimi".into(),
        "glm" => "GLM".into(),
        "minimax" => "MiniMax".into(),
        "mimo" => "MiMo".into(),
        "hy" => "Hy".into(),
        "muse" => "Muse".into(),
        "step" => "Step".into(),
        "longcat" => "LongCat".into(),
        "gemini" => "Gemini".into(),
        "claude" => "Claude".into(),
        "gpt" => "GPT".into(),
        "grok" => "Grok".into(),
        "nemotron" => "Nemotron".into(),
        "beam" | "big" | "flint" | "iceman" | "seaglass" | "tidepool" | "hungerg" | "" => "Otros".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|first| first.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
        }
    }
}

/// Alfabético natural para ordenar chips: sin distinguir mayúsculas y con los
/// números como números («Kimi K3» antes de «Kimi K3.1 Pro», «Qwen3.8 Max» antes
/// de «Qwen4 Max»). Pura.
pub(super) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek(), b.peek()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(&x), Some(&y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let mut num_a = String::new();
                    let mut num_b = String::new();
                    while let Some(&c) = a.peek() {
                        if !c.is_ascii_digit() {
                            break;
                        }
                        num_a.push(c);
                        a.next();
                    }
                    while let Some(&c) = b.peek() {
                        if !c.is_ascii_digit() {
                            break;
                        }
                        num_b.push(c);
                        b.next();
                    }
                    let (trim_a, trim_b) = (num_a.trim_start_matches('0'), num_b.trim_start_matches('0'));
                    match trim_a.len().cmp(&trim_b.len()).then(trim_a.cmp(trim_b)) {
                        Ordering::Equal => {}
                        other => return other,
                    }
                } else {
                    match x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()) {
                        Ordering::Equal => {
                            a.next();
                            b.next();
                        }
                        other => return other,
                    }
                }
            }
        }
    }
}

/// La fuente de un modelo de OpenCode: la suscripción (`opencode-go/…`, sin costo
/// extra) antes que Zen (`opencode/…`, del saldo). Pura.
fn opencode_source_rank(model_id: &str) -> u8 {
    if model_id.starts_with("opencode-go/") {
        0
    } else if model_id.starts_with("opencode/") {
        1
    } else {
        2
    }
}

/// Sin duplicados por etiqueta normalizada dentro de OpenCode: el mismo modelo sale
/// en `opencode-go/` y en `opencode/` (dos fuentes del mismo modelo). Se conserva
/// uno solo: el que coincide con lo guardado (para no perder la selección) y si no,
/// el de la suscripción (`opencode-go/`). Los demás agentes no se tocan. Pura.
pub(super) fn dedupe_model_options<'a>(options: &[&'a ModelOption], saved: &super::config::ModelRef) -> Vec<&'a ModelOption> {
    let mut winner: HashMap<String, usize> = HashMap::new();
    for (index, option) in options.iter().enumerate() {
        if option.agent != "OpenCode" {
            continue;
        }
        let key = option.label.trim().to_lowercase();
        match winner.get(&key).copied() {
            None => {
                winner.insert(key, index);
            }
            Some(kept) => {
                // Lo guardado nunca se descarta: el chip conservado sigue marcado.
                if options[kept].matches(saved) {
                    continue;
                }
                if option.matches(saved) || opencode_source_rank(&option.model) < opencode_source_rank(&options[kept].model) {
                    winner.insert(key, index);
                }
            }
        }
    }
    let kept: HashSet<usize> = winner.values().copied().collect();
    options.iter().enumerate().filter(|(index, option)| option.agent != "OpenCode" || kept.contains(index)).map(|(_, option)| *option).collect()
}

/// La insignia del chip: los gratis (`-free`) van como «gratis» y los que solo
/// están en Zen y cobran del saldo, como «Zen». Los de la suscripción
/// (`opencode-go/…` sin `-free`) no llevan. Pura (el texto lo pone la fila).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ModelBadge {
    Free,
    Zen,
}

pub(super) fn model_badge(option: &ModelOption) -> Option<ModelBadge> {
    if option.model.ends_with("-free") {
        Some(ModelBadge::Free)
    } else if option.model.starts_with("opencode/") {
        Some(ModelBadge::Zen)
    } else {
        None
    }
}

/// Los modelos de OpenCode agrupados por fabricante para sus sub-filas: cada
/// fabricante una vez, en alfabético con «Otros» al final, y dentro cada modelo en
/// `natural_cmp`. Solo para OpenCode; el resto no se sub-agrupa. Pura.
pub(super) fn group_opencode_vendors<'a>(models: &[&'a ModelOption]) -> Vec<(String, Vec<&'a ModelOption>)> {
    let mut vendors: Vec<(String, Vec<&'a ModelOption>)> = Vec::new();
    for option in models {
        let vendor = model_vendor(&option.model);
        match vendors.iter_mut().find(|(name, _)| *name == vendor) {
            Some((_, list)) => list.push(*option),
            None => vendors.push((vendor, vec![*option])),
        }
    }
    for (_, list) in vendors.iter_mut() {
        list.sort_by(|a, b| natural_cmp(a.short_label(), b.short_label()));
    }
    vendors.sort_by(|a, b| vendor_order(&a.0).cmp(&vendor_order(&b.0)));
    vendors
}

/// «Otros» al final; el resto, por nombre. Pura.
fn vendor_order(name: &str) -> (u8, String) {
    if name == "Otros" { (1, String::new()) } else { (0, name.to_lowercase()) }
}

/// ¿Pasa la opción el buscador de la sección? Por nombre, id o proveedor, como
/// en «Migrar a otro modelo». Sin búsqueda, todas pasan. Pura.
pub(super) fn model_pref_matches(option: &ModelOption, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    super::migrate_ui::matches_query(&format!("{} {} {} {}", option.label, option.model, option.agent, option.backend), query)
}

/// Las opciones de una fila con el buscador: todas las que coinciden, y lo ya
/// elegido aunque no coincida (para no perder de vista la selección). Pura.
pub(super) fn filter_model_options<'a>(options: &'a [ModelOption], saved: &super::config::ModelRef, query: &str) -> Vec<&'a ModelOption> {
    let mut out: Vec<&ModelOption> = options.iter().filter(|option| model_pref_matches(option, query)).collect();
    if !query.trim().is_empty() {
        if let Some(known) = options.iter().find(|option| option.matches(saved)) {
            if !out.iter().any(|option| option.matches(saved)) {
                out.push(known);
            }
        }
    }
    out
}

/// Lo guardado sigue valiendo: vacío (sin predeterminado) o entre las opciones.
pub(super) fn model_pref_known(options: &[ModelOption], saved: &super::config::ModelRef) -> bool {
    (saved.backend.is_empty() && saved.model.is_empty()) || options.iter().any(|o| o.matches(saved))
}

/// El rol en el idioma de ahora, para su fila.
fn model_pref_role_name(role: &str) -> &'static str {
    match role {
        "implementation" => tr("pill.code.settingsM3.modelPrefs.roleImplementation"),
        "research" => tr("pill.code.settingsM3.modelPrefs.roleResearch"),
        "review" => tr("pill.code.settingsM3.modelPrefs.roleReview"),
        "design" => tr("pill.code.settingsM3.modelPrefs.roleDesign"),
        "test" => tr("pill.code.settingsM3.modelPrefs.roleTest"),
        _ => tr("pill.code.settingsM3.modelPrefs.roleGeneral"),
    }
}

/// Lo que hace el rol, en el idioma de ahora, para su fila.
fn model_pref_role_desc(role: &str) -> &'static str {
    match role {
        "implementation" => tr("pill.code.settingsM3.modelPrefs.roleImplementationDesc"),
        "research" => tr("pill.code.settingsM3.modelPrefs.roleResearchDesc"),
        "review" => tr("pill.code.settingsM3.modelPrefs.roleReviewDesc"),
        "design" => tr("pill.code.settingsM3.modelPrefs.roleDesignDesc"),
        "test" => tr("pill.code.settingsM3.modelPrefs.roleTestDesc"),
        _ => tr("pill.code.settingsM3.modelPrefs.roleGeneralDesc"),
    }
}

/// ¿Se ve abierta la fila de un rol? Con algo en el buscador, todas abiertas (para ver las
/// coincidencias) sin tocar lo guardado; si no, solo las que se abrieron a mano. Pura.
pub(super) fn role_open(open: &HashSet<String>, query: &str, role: &str) -> bool {
    !query.trim().is_empty() || open.contains(role)
}

/// La muestra de cada estilo, como en la referencia: tres bloques que lo imitan.
pub(super) fn style_swatch(style: Style) -> AnyElement {
    let hex = |c: u32| gpui::rgb(c);
    let block = |color: gpui::Rgba, radius: f32| div().h_full().flex_1().rounded(px(radius)).bg(color);
    let base = div().h(px(52.)).mb(px(4.)).p(px(6.)).flex().gap(px(5.));
    match style {
        Style::Formal => base
            .rounded(px(6.))
            .bg(hex(0x0e0f11))
            .child(block(hex(0x1a1c20), 3.))
            .child(div().h_full().flex_grow().rounded(px(3.)).bg(hex(0x131417)).border_t_2().border_color(hex(0x4c8dff)))
            .child(block(hex(0x1a1c20), 3.))
            .into_any_element(),
        Style::Expressive => base
            .rounded(px(14.))
            .bg(hex(0xf3edf7))
            .child(div().h_full().w(px(18.)).rounded(px(8.)).bg(hex(0xeaddff)))
            .child(div().h_full().flex_grow().rounded(px(8.)).bg(hex(0xfef7ff)))
            .child(div().h_full().flex().items_end().child(div().size(px(24.)).rounded(px(12.)).bg(hex(0x6750a4))))
            .into_any_element(),
        Style::Glass => base
            .rounded(px(12.))
            .bg(hex(0x1b1442))
            .child(div().h_full().flex_grow().rounded(px(6.)).bg(gpui::white().opacity(0.16)))
            .child(div().h_full().flex_grow().rounded(px(6.)).bg(gpui::white().opacity(0.16)))
            .child(div().h_full().flex_grow().rounded(px(6.)).bg(gpui::white().opacity(0.16)))
            .into_any_element(),
    }
}

/// El adelanto del ajuste «Ancho del chat»: la ventana con la columna del hilo.
fn chat_width_swatch(width: f32) -> gpui::Div {
    let t = t();
    // La barra crece con el ancho elegido; «Completo» llena la ventana entera.
    let ratio = if width <= 0. { 1. } else { (0.28 + width / 1220. * 0.52).min(0.84) };
    div()
        .h(px(46.))
        .w_full()
        .p(px(5.))
        .rounded(px(t.r_ctl.min(10.)))
        .bg(t.editor)
        .border_1()
        .border_color(t.border)
        .flex()
        .justify_center()
        // Concéntrica con la caja: su radio menos el margen y el borde.
        .child(div().w(gpui::relative(ratio)).h_full().rounded(px((t.r_ctl.min(10.) - 6.).max(2.))).bg(t.accent.opacity(0.75)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn info(version: Option<&str>, latest: Option<&str>) -> ClaudeInfo {
        ClaudeInfo { version: version.map(str::to_string), latest: latest.map(str::to_string), ..Default::default() }
    }

    #[test]
    fn el_estado_de_claude_code() {
        assert_eq!(claude_health(&ClaudeInfo { checking: true, ..Default::default() }).0, Health::Checking);
        assert_eq!(claude_health(&ClaudeInfo { error: Some("falló".into()), ..Default::default() }), (Health::Failed, "falló".into()));
        assert_eq!(claude_health(&info(None, None)).0, Health::Missing);
        assert_eq!(claude_health(&info(Some("2.1.0"), None)).0, Health::Unchecked);
        assert_eq!(claude_health(&info(Some("2.1.0"), Some("2.1.0"))), (Health::Current, "Al día".into()));
        let (health, text) = claude_health(&info(Some("2.1.0"), Some("2.2.0")));
        assert_eq!((health, text.as_str()), (Health::Outdated, "Hay una versión nueva: 2.2.0"));
        assert!(is_outdated(&info(Some("2.1.0"), Some("2.2.0"))));
        assert!(!is_outdated(&info(Some("2.1.0"), Some("2.1.0"))));
        // Instalada desde `next`: la publicada en `latest` es más vieja.
        assert!(!is_outdated(&info(Some("2.1.319"), Some("2.1.318"))));
        assert_eq!(claude_health(&info(Some("2.1.319"), Some("2.1.318"))).0, Health::Current);
        assert!(is_outdated(&info(Some("2.1.9"), Some("2.1.10"))));
    }

    fn model_pref(claude: &str, model: &str) -> super::super::config::ModelRef {
        super::super::config::ModelRef { backend: claude.into(), model: model.into(), effort: String::new() }
    }

    #[test]
    fn las_opciones_juntan_claude_y_los_agentes_sin_duplicados() {
        let claude = vec![("".to_string(), "Predeterminado".to_string()), ("opus".to_string(), "Opus 4.5".to_string())];
        let agents: Vec<(&str, &str, Vec<(String, String)>)> =
            vec![("codex", "Codex", vec![("gpt".to_string(), "GPT-5".to_string()), ("gpt".to_string(), "GPT-5".to_string())])];
        let options = available_model_options(&claude, &agents);
        // El vacío de Claude no se ofrece y el duplicado del agente sale una vez; Claude va primero.
        assert_eq!(options.len(), 2);
        assert_eq!(options[0], ModelOption { backend: "claude".into(), model: "opus".into(), agent: "Claude".into(), label: "Opus 4.5".into() });
        assert_eq!(options[0].choice_label(), "Claude · Opus 4.5");
        assert_eq!(options[1].choice_label(), "Codex · GPT-5");
        // Vale backend y modelo exactos: el mismo modelo en otro backend no es lo guardado.
        assert!(options[1].matches(&model_pref("codex", "gpt")));
        assert!(!options[1].matches(&model_pref("cursor", "gpt")));
        assert!(!options[1].matches(&model_pref("", "")));
    }

    fn pref_option(backend: &str, agent: &str, model: &str, label: &str) -> ModelOption {
        ModelOption { backend: backend.into(), model: model.into(), agent: agent.into(), label: label.into() }
    }

    fn pref_options() -> Vec<ModelOption> {
        vec![
            pref_option("claude", "Claude", "opus", "Opus 4.5"),
            pref_option("codex", "Codex", "gpt-5", "GPT-5"),
            pref_option("opencode", "OpenCode", "opencode-go/deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
        ]
    }

    #[test]
    fn los_grupos_ordenan_claude_primero_y_luego_los_agentes() {
        let options = vec![
            pref_option("grok", "Grok", "grok-4", "Grok 4"),
            pref_option("codex", "Codex", "gpt-5", "GPT-5"),
            pref_option("claude", "Claude", "opus", "Opus 4.5"),
            pref_option("opencode", "OpenCode", "opencode-go/muse", "Muse Spark"),
            pref_option("cursor-agent", "Cursor", "cursor-x", "Cursor X"),
        ];
        let refs: Vec<&ModelOption> = options.iter().collect();
        let names: Vec<&str> = group_model_options(&refs).iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["Claude", "Codex", "OpenCode", "Cursor", "Grok"]);
        // Y lo desconocido, al final por nombre.
        let options = vec![pref_option("zeta", "Zeta", "z", "Z"), pref_option("claude", "Claude", "opus", "Opus 4.5"), pref_option("otro", "Otro", "o", "O")];
        let refs: Vec<&ModelOption> = options.iter().collect();
        let names: Vec<&str> = group_model_options(&refs).iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["Claude", "Otro", "Zeta"]);
    }

    #[test]
    fn el_grupo_conserva_el_orden_de_llegada() {
        // Claude trae los más capaces primero: agrupar no los reordena.
        let options = vec![pref_option("claude", "Claude", "opus", "Opus"), pref_option("claude", "Claude", "sonnet", "Sonnet")];
        let refs: Vec<&ModelOption> = options.iter().collect();
        let groups = group_model_options(&refs);
        assert_eq!(groups.len(), 1);
        let labels: Vec<&str> = groups[0].1.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Opus", "Sonnet"]);
    }

    #[test]
    fn el_chip_corto_no_lleva_el_proveedor() {
        let option = pref_option("codex", "Codex", "gpt-5", "GPT-5");
        assert_eq!(option.short_label(), "GPT-5");
        // `choice_label` no cambia: los menús siguen con el prefijo.
        assert_eq!(option.choice_label(), "Codex · GPT-5");
    }

    #[test]
    fn el_buscador_no_mira_mayusculas_ni_tildes_y_mira_nombre_id_y_proveedor() {
        let options = pref_options();
        assert!(model_pref_matches(&options[0], "OPUS"));
        assert!(model_pref_matches(&options[0], "ópus 4.5"));
        assert!(model_pref_matches(&options[2], "deepseek"));
        assert!(model_pref_matches(&options[2], "opencode"));
        assert!(model_pref_matches(&options[1], "codex gpt"));
        assert!(model_pref_matches(&options[0], ""));
        assert!(!model_pref_matches(&options[0], "codex"));
        // Todas las palabras tienen que aparecer: Opus no es de Codex.
        assert!(!model_pref_matches(&options[0], "opus codex"));
    }

    #[test]
    fn el_filtro_vale_para_todo_y_lo_elegido_sigue_aunque_no_coincida() {
        let options = pref_options();
        let none = model_pref("", "");
        assert_eq!(filter_model_options(&options, &none, "").len(), 3);
        let found = filter_model_options(&options, &none, "codex");
        assert_eq!(found.len(), 1);
        assert!(found[0].matches(&model_pref("codex", "gpt-5")));
        // Lo elegido (Opus) sigue aunque la búsqueda no lo traiga.
        let saved = model_pref("claude", "opus");
        let found = filter_model_options(&options, &saved, "codex");
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|o| o.matches(&saved)));
        // Y lo guardado que ya no existe no inventa nada.
        let stale = model_pref("claude", "sonnet");
        let found = filter_model_options(&options, &stale, "codex");
        assert_eq!(found.len(), 1);
        assert!(!found.iter().any(|o| o.model == "sonnet"));
    }

    #[test]
    fn los_roles_son_seis_y_lo_guardado_vacio_siempre_vale() {
        assert_eq!(MODEL_ROLES, ["implementation", "research", "review", "design", "test", "general"]);
        let options = available_model_options(&[], &[]);
        assert!(model_pref_known(&options, &model_pref("", "")));
        assert!(!model_pref_known(&options, &model_pref("claude", "opus")));
        let options = available_model_options(&[("opus".to_string(), "Opus 4.5".to_string())], &[]);
        assert!(model_pref_known(&options, &model_pref("claude", "opus")));
        assert!(!model_pref_known(&options, &model_pref("claude", "sonnet")));
    }

    #[test]
    fn el_fabricante_sale_del_id() {
        assert_eq!(model_vendor("opencode-go/deepseek-v4.1-flash"), "DeepSeek");
        assert_eq!(model_vendor("opencode/kimi-k3.1-pro"), "Kimi");
        assert_eq!(model_vendor("opencode-go/glm-5.3-flash"), "GLM");
        assert_eq!(model_vendor("opencode-go/minimax-m3"), "MiniMax");
        assert_eq!(model_vendor("opencode-go/muse-spark-1.3-contributor"), "Muse");
        assert_eq!(model_vendor("opencode/big-pickle"), "Otros");
        assert_eq!(model_vendor("opencode-go/nemotron-3.5-lightning-free"), "Nemotron");
        assert_eq!(model_vendor("opencode-go/beam-free"), "Otros");
        assert_eq!(model_vendor("opencode-go/gpt-6-luna"), "GPT");
    }

    #[test]
    fn el_orden_natural_compara_numeros() {
        assert_eq!(natural_cmp("Qwen3.8 Max", "Qwen4 Max"), Ordering::Less);
        assert_eq!(natural_cmp("Kimi K3", "Kimi K3.1 Pro"), Ordering::Less);
        assert_eq!(natural_cmp("abc", "ABC"), Ordering::Equal);
        assert_eq!(natural_cmp("a10", "a9"), Ordering::Greater);
        assert_eq!(natural_cmp("Hy4", "Hy4 flash"), Ordering::Less);
    }

    #[test]
    fn el_dedupe_deja_una_fuente_y_cuida_lo_guardado() {
        let options = vec![pref_option("opencode", "OpenCode", "opencode/beam-free", "Beam"), pref_option("opencode", "OpenCode", "opencode-go/beam-free", "Beam")];
        let refs: Vec<&ModelOption> = options.iter().collect();
        // Sin nada guardado: la suscripción, sin costo extra.
        let out = dedupe_model_options(&refs, &model_pref("", ""));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].model, "opencode-go/beam-free");
        // Guardado en Zen: se conserva esa variante para no perder la selección.
        let out = dedupe_model_options(&refs, &model_pref("opencode", "opencode/beam-free"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].model, "opencode/beam-free");
        // Claude no se toca aunque repita etiqueta.
        let options = vec![pref_option("claude", "Claude", "opus", "Opus"), pref_option("claude", "Claude", "opus-2", "Opus")];
        let refs: Vec<&ModelOption> = options.iter().collect();
        assert_eq!(dedupe_model_options(&refs, &model_pref("", "")).len(), 2);
    }

    #[test]
    fn el_logo_sale_del_agente() {
        assert_eq!(agent_logo("OpenCode"), Some("icons/agents/opencode.svg"));
        assert_eq!(agent_logo("Claude"), Some("icons/agents/claude.svg"));
        assert_eq!(agent_logo("Codex"), Some("icons/agents/openai.svg"));
        assert!(agent_logo("¿Otro?").is_none());
    }

    #[test]
    fn la_insignia_marca_gratis_y_zen() {
        assert_eq!(model_badge(&pref_option("opencode", "OpenCode", "opencode-go/beam-free", "Beam")), Some(ModelBadge::Free));
        assert_eq!(model_badge(&pref_option("opencode", "OpenCode", "opencode/big-pickle", "Big Pickle")), Some(ModelBadge::Zen));
        assert_eq!(model_badge(&pref_option("opencode", "OpenCode", "opencode-go/deepseek-v4-pro", "DeepSeek V4 Pro")), None);
    }

    #[test]
    fn los_roles_se_abren_a_mano_o_con_el_buscador() {
        let open: HashSet<String> = ["review".to_string()].into();
        assert!(role_open(&open, "", "review"));
        assert!(!role_open(&open, "", "test"));
        // Con búsqueda, todos abiertos sin tocar lo guardado.
        assert!(role_open(&open, "opus", "test"));
        assert!(!role_open(&HashSet::new(), "   ", "test"));
    }
}
