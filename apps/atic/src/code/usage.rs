//! Lo de la caja de texto que viene del agente, como en la referencia: el anillo de
//! contexto con «Cuenta y uso», el mapa de agentes (subagentes y tareas en
//! segundo plano) y el chip de Remote Control.

use std::time::Instant;

use gpui::{anchored, deferred, div, point, prelude::*, px, AnyElement, ClickEvent, Context, Anchor, FontWeight, MouseButton, SharedString};
use gpui_m3::{Chip, Icon, IconButton, IconTab, IconTabs, LinearProgress, Menu, MorphDot, DotShape, Ring, Switch};
use serde_json::{json, Value};

use super::chat::Chat;
use super::style::t;
use crate::i18n::{t as tr, tf};
use super::CodeView;

/// El panel abierto sobre la caja de texto: una sola tarjeta con pestañas.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pop {
    Usage,
    Agents,
    /// Los ajustes de subagentes (`subagents_panel.rs`).
    Subagents,
    Remote,
}

/// Una tarea de la conversación: un subagente o algo en segundo plano.
#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub tool_use_id: Option<String>,
    pub description: String,
    pub kind: String,
    pub background: bool,
    pub status: String,
    pub started: Instant,
    pub tokens: Option<u64>,
    pub tool_uses: Option<u64>,
    pub duration_ms: Option<u64>,
    pub summary: Option<String>,
}

/// Lo que muestra «Cuenta y uso».
#[derive(Clone, Default, Debug)]
pub struct UsageInfo {
    pub email: Option<String>,
    pub plan: Option<String>,
    /// Ventana, porcentaje y cuándo se reinicia.
    pub windows: Vec<(String, f32, String)>,
    pub error: Option<String>,
}

/// Id del límite y clave del nombre (se traduce al armar la lista).
const WINDOWS: [(&str, &str); 6] = [
    ("five_hour", "pill.code.usage.windowSession"),
    ("seven_day", "pill.code.usage.windowWeek"),
    ("seven_day_opus", "pill.code.usage.windowWeekOpus"),
    ("seven_day_sonnet", "pill.code.usage.windowWeekSonnet"),
    ("seven_day_fable", "pill.code.usage.windowWeekFable"),
    ("seven_day_oauth_apps", "pill.code.usage.windowWeekApps"),
];

/// 1.23M, 12.3k o el número; «—» sin dato.
pub(super) fn fmt(value: Option<u64>) -> String {
    match value {
        None => "—".into(),
        Some(n) if n >= 1_000_000 => format!("{:.2}M", n as f64 / 1e6),
        Some(n) if n >= 1_000 => format!("{:.1}k", n as f64 / 1e3),
        Some(n) => n.to_string(),
    }
}

fn resets_in(value: &Value) -> String {
    let at = match value {
        Value::String(text) => chrono::DateTime::parse_from_rfc3339(text).ok().map(|d| d.timestamp()),
        Value::Number(n) => n.as_i64().map(|n| if n > 10_000_000_000 { n / 1000 } else { n }),
        _ => None,
    };
    let Some(at) = at else {
        return tr("pill.code.usage.resetsSoon").into();
    };
    let hours = (at - chrono::Utc::now().timestamp()) / 3600;
    if hours >= 48 {
        tf("pill.code.usage.resetsDays", &[("days", &(hours / 24))])
    } else if hours >= 1 {
        tf("pill.code.usage.resetsHours", &[("hours", &hours)])
    } else {
        tr("pill.code.usage.resetsSoon").into()
    }
}

/// El nombre de un límite del formato nuevo de Claude Code (`limitLabel` de
/// la referencia): incluye los acotados a un modelo («Semana · Fable»).
fn limit_label(limit: &Value) -> String {
    let text = |value: Option<&Value>| value.and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
    let scope = limit.get("scope");
    let scoped = text(scope.and_then(|s| s.get("model")).and_then(|m| m.get("display_name"))).or_else(|| text(scope.and_then(|s| s.get("surface"))));
    let kind = text(limit.get("kind")).unwrap_or_default();
    let group = text(limit.get("group"));
    match (kind.as_str(), group.as_deref(), scoped) {
        ("session", _, _) => tr("pill.code.usage.windowSession").into(),
        ("weekly_all", _, _) => tr("pill.code.usage.windowWeek").into(),
        (_, Some("weekly"), Some(scoped)) => tf("pill.code.usage.weekScoped", &[("scope", &scoped)]),
        (_, Some("weekly"), None) => tr("pill.code.usage.week").into(),
        (_, Some("session"), Some(scoped)) => tf("pill.code.usage.sessionScoped", &[("scope", &scoped)]),
        (_, Some("session"), None) => tr("pill.code.usage.session").into(),
        (kind, group, Some(scoped)) => format!("{} · {scoped}", group.unwrap_or(kind)),
        (kind, group, None) => group.unwrap_or(kind).to_string(),
    }
}

/// Las ventanas de uso de `rate_limits`: el formato nuevo (`limits`, con los
/// límites de cada modelo) o, si no viene, las ventanas de siempre.
/// Devuelve nombre, porcentaje y cuándo se reinicia.
pub(super) fn usage_windows(limits: &Value) -> Vec<(String, f32, String)> {
    if let Some(list) = limits.get("limits").and_then(Value::as_array).filter(|l| !l.is_empty()) {
        return list
            .iter()
            .filter_map(|limit| {
                let percent = limit.get("percent").and_then(Value::as_f64)? as f32;
                Some((limit_label(limit), percent, resets_in(limit.get("resets_at").unwrap_or(&Value::Null))))
            })
            .collect();
    }
    WINDOWS
        .iter()
        .filter_map(|(id, label)| {
            let window = limits.get(id)?;
            let value = window.get("utilization").and_then(Value::as_f64)? as f32;
            Some((tr(*label).to_string(), value, resets_in(window.get("resets_at").unwrap_or(&Value::Null))))
        })
        .collect()
}

/// El aviso de límite que dejó el último evento `rate_limit`: ventana, porcentaje
/// y si ya se rechazó. Solo existe mientras el servidor avisa (no «allowed»).
#[derive(Clone, Debug, PartialEq)]
pub struct RateAlert {
    pub label: String,
    pub percent: f32,
    pub rejected: bool,
}

/// El nombre de la ventana de un evento `rate_limit` (`rateLimitType`).
fn rate_label(kind: &str) -> String {
    WINDOWS
        .iter()
        .find(|(id, _)| *id == kind)
        .map(|(_, label)| tr(*label).to_string())
        .unwrap_or_else(|| match kind {
            "seven_day_overage_included" => tr("pill.code.usage.weekOverage").into(),
            "overage" => tr("pill.code.usage.overage").into(),
            other => other.replace('_', " "),
        })
}

/// Aplica un evento `rate_limit` (`rate_limit_info` del SDK) a las ventanas de
/// «Cuenta y uso»: pone el porcentaje y el reinicio de la ventana que nombra,
/// o la agrega. `utilization` llega como fracción (0 a 1), no como porcentaje.
/// Devuelve el aviso que corresponde, o `None` si el servidor dice «allowed».
pub(super) fn apply_rate_limit(windows: &mut Vec<(String, f32, String)>, info: &Value) -> Option<RateAlert> {
    let label = rate_label(info.get("rateLimitType").and_then(Value::as_str)?);
    // El SDK no dice la escala: los encabezados de Claude Code la dan como fracción y el
    // método `usage` como porcentaje (29). Hasta 1 se toma por fracción.
    let percent = info.get("utilization").and_then(Value::as_f64).map(|u| if u > 1. { u as f32 } else { (u * 100.) as f32 });
    if let Some(percent) = percent {
        let resets = resets_in(info.get("resetsAt").unwrap_or(&Value::Null));
        match windows.iter_mut().find(|w| w.0 == label) {
            Some(window) => {
                window.1 = percent;
                if info.get("resetsAt").is_some() {
                    window.2 = resets;
                }
            }
            None => windows.push((label.clone(), percent, resets)),
        }
    }
    let rejected = match info.get("status").and_then(Value::as_str) {
        Some("rejected") => true,
        Some("allowed_warning") => false,
        _ => return None,
    };
    let percent = percent.or_else(|| windows.iter().find(|w| w.0 == label).map(|w| w.1)).unwrap_or(if rejected { 100. } else { 0. });
    Some(RateAlert { label, percent, rejected })
}

/// «12 s», «3 min 4 s», «1 h 5 min» (el `duration` de la referencia).
pub(super) fn duration(ms: Option<u64>) -> String {
    let Some(ms) = ms.filter(|ms| *ms > 0) else {
        return String::new();
    };
    let seconds = (ms as f64 / 1000.).round() as u64;
    let minutes = seconds / 60;
    if seconds < 60 {
        format!("{seconds} s")
    } else if minutes < 60 {
        format!("{minutes} min {} s", seconds % 60)
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

/// Una tarea que es un comando (`run_in_background`) o un monitor, no un agente.
fn is_command(kind: &str) -> bool {
    matches!(kind, "local_bash" | "monitor")
}

/// El tipo de una tarea en palabras (`TASK_KINDS` de la referencia).
fn task_kind(kind: &str, background: bool) -> String {
    let base = match kind {
        "local_bash" => tr("pill.code.usage.kindCommand").to_string(),
        "local_agent" => tr("pill.code.usage.kindSubagent").to_string(),
        "remote_agent" => tr("pill.code.usage.kindRemote").to_string(),
        "monitor" => tr("pill.code.usage.kindMonitor").to_string(),
        "" => tr("pill.code.usage.kindTask").to_string(),
        "general-purpose" => tr("pill.code.usage.kindGeneral").to_string(),
        other => tf("pill.code.usage.kindSubagentOther", &[("kind", &other)]),
    };
    if background { tf("pill.code.usage.inBackground", &[("kind", &base)]) } else { base }
}

/// Un chip de la fila bajo la caja que es solo un ícono (y un número o porcentaje corto, si
/// dice algo): las medidas del `Chip` de gpui-m3 (32 px, esquina de 8, borde `outline_variant`),
/// relleno con el contenedor secundario mientras su ventana está abierta (`open`). Lo que es va
/// en el globito.
fn icon_chip(
    id: &'static str,
    icon: AnyElement,
    text: Option<String>,
    open: bool,
    tip: String,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    cx: &mut Context<CodeView>,
) -> AnyElement {
    let scheme = *gpui_m3::Theme::of(cx);
    div()
        .id(id)
        .flex_none()
        .h(px(32.))
        .min_w(px(32.))
        .px(px(if text.is_some() { 10. } else { 0. }))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(8.))
        .border_1()
        .border_color(scheme.outline_variant)
        .when(open, |el| el.bg(scheme.secondary_container))
        .cursor_pointer()
        .hover(move |el| el.bg(scheme.on_surface.opacity(0.08)))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if open { scheme.on_secondary_container } else { scheme.on_surface_variant })
        .tooltip(crate::hover::tip_text(tip.into()))
        .on_click(on_click)
        .child(icon)
        .children(text)
        .into_any_element()
}

fn task_state(status: &str) -> &'static str {
    match status {
        "running" => tr("pill.code.usage.stateRunning"),
        "completed" => tr("pill.code.usage.stateDone"),
        "failed" => tr("pill.code.usage.stateFailed"),
        _ => tr("pill.code.usage.stateStopped"),
    }
}

impl Chat {
    /// Lo que la vista guarda de los eventos del agente: tokens y costo del
    /// turno, tareas y el estado de Remote Control.
    pub fn track(&mut self, event: &str, data: &Value) {
        let text = |name: &str| data.get(name).and_then(Value::as_str).map(str::to_string);
        match event {
            "result" => {
                self.total_cost += data.get("costUsd").and_then(Value::as_f64).unwrap_or(0.);
                if let Some(ms) = data.get("durationMs").and_then(Value::as_u64) {
                    self.last_duration_ms = Some(ms);
                }
                if let Some(usage) = data.get("usage") {
                    let n = |name: &str| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
                    self.tokens.0 += n("input_tokens") + n("cache_creation_input_tokens");
                    self.tokens.1 += n("output_tokens");
                    self.tokens.2 += n("cache_read_input_tokens");
                }
            }
            "system" => match data.get("subtype").and_then(Value::as_str) {
                Some("bridge_state") => self.remote_state = text("state"),
                // El conjunto entero de lo que sigue corriendo: se reemplaza.
                Some("background_tasks_changed") => {
                    self.background = data
                        .get("tasks")
                        .and_then(Value::as_array)
                        .map(|tasks| {
                            tasks
                                .iter()
                                .filter(|t| !t.get("ambient").and_then(Value::as_bool).unwrap_or(false))
                                .filter_map(|t| t.get("task_id").and_then(Value::as_str).map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                }
                Some("task_started") => {
                    let Some(id) = text("task_id") else {
                        return;
                    };
                    self.tasks.retain(|t| t.id != id);
                    self.tasks.push(Task {
                        id,
                        tool_use_id: text("tool_use_id"),
                        description: text("description").unwrap_or_default(),
                        kind: text("subagent_type").or_else(|| text("task_type")).unwrap_or_default(),
                        background: data.get("is_backgrounded").and_then(Value::as_bool).unwrap_or(false),
                        status: "running".into(),
                        started: Instant::now(),
                        tokens: None,
                        tool_uses: None,
                        duration_ms: None,
                        summary: None,
                    });
                }
                Some(kind @ ("task_progress" | "task_notification")) => {
                    let Some(task) = text("task_id").and_then(|id| self.tasks.iter_mut().find(|t| t.id == id)) else {
                        return;
                    };
                    if let Some(usage) = data.get("usage") {
                        task.tokens = usage.get("total_tokens").and_then(Value::as_u64);
                        task.tool_uses = usage.get("tool_uses").and_then(Value::as_u64);
                        task.duration_ms = usage.get("duration_ms").and_then(Value::as_u64);
                    }
                    if kind == "task_notification" {
                        task.status = text("status").unwrap_or_else(|| "completed".into());
                        task.summary = text("summary");
                    } else if let Some(description) = text("description") {
                        task.description = description;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    pub fn running_tasks(&self) -> usize {
        self.tasks.iter().filter(|t| t.status == "running").count()
    }

    /// Los subagentes que corren (no los comandos en segundo plano ni los monitores).
    pub fn running_agents(&self) -> usize {
        self.tasks.iter().filter(|t| t.status == "running" && !is_command(&t.kind)).count()
    }

    /// Los comandos en segundo plano (y monitores) que corren.
    pub fn running_commands(&self) -> usize {
        self.tasks.iter().filter(|t| t.status == "running" && is_command(&t.kind)).count()
    }

    /// Algo sigue trabajando en su proceso (un turno, un permiso o una tarea en
    /// segundo plano): cerrarlo lo mataría.
    pub fn in_use(&self) -> bool {
        self.busy || !self.permissions.is_empty() || !self.background.is_empty()
    }

    /// El nombre de una tarea: la descripción corta que Claude le puso a la
    /// herramienta si la tiene (los comandos en segundo plano traen el comando
    /// entero como descripción), si no la de la tarea.
    pub fn task_label(&self, task: &Task) -> String {
        let from_tool = task.tool_use_id.as_deref().and_then(|id| {
            self.items.iter().find_map(|item| match item {
                super::chat::Item::Tool(tool) if tool.id == id => {
                    tool.input.as_ref()?.get("description")?.as_str().map(str::trim).filter(|d| !d.is_empty()).map(str::to_string)
                }
                _ => None,
            })
        });
        from_tool.unwrap_or_else(|| if task.description.is_empty() { task_kind(&task.kind, task.background) } else { task.description.clone() })
    }
}

impl CodeView {
    /// Pide cuánto contexto lleva la conversación (no gasta tokens).
    pub(super) fn refresh_context(&mut self, key: &str, cx: &mut Context<Self>) {
        let key = key.to_string();
        self.request("context", json!({ "key": key }), cx, move |view, reply, _| {
            let Ok(reply) = reply else {
                return;
            };
            let n = |a: &str, b: &str| reply.get(a).or_else(|| reply.get(b)).and_then(Value::as_u64);
            if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                chat.context = Some((n("totalTokens", "total_tokens").unwrap_or(0), n("maxTokens", "max_tokens").unwrap_or(200_000)));
            }
        });
    }

    pub(super) fn toggle_pop(&mut self, pop: Pop, cx: &mut Context<Self>) {
        if self.was_dismissed(super::Dismissed::Pop(pop)) {
            return;
        }
        if self.pop == Some(pop) {
            self.menu = None;
            self.pop = None;
            cx.notify();
            return;
        }
        self.show_pop(pop, cx);
    }

    /// Abre el panel en una pestaña (las pestañas y los chips llaman aquí): carga lo que
    /// falte y arranca el reloj de los tiempos en vivo. Con un agente ACP, Remote Control
    /// no aplica y cae en «Cuenta y uso».
    fn show_pop(&mut self, pop: Pop, cx: &mut Context<Self>) {
        let pop = if pop == Pop::Remote && self.current_agent().is_some() { Pop::Usage } else { pop };
        if self.pop == Some(pop) {
            return;
        }
        self.menu = None;
        self.pop = Some(pop);
        if pop == Pop::Usage {
            self.load_usage(cx);
        }
        if pop == Pop::Agents {
            self.start_agent_clock(cx);
        }
        if pop == Pop::Subagents {
            self.ensure_subagent_stats(cx);
            self.quota_panel_opened(cx);
            self.ensure_pending(cx);
            self.opened_to_test(cx);
        }
        cx.notify();
    }

    /// El reloj del mapa de agentes: redibuja cada segundo mientras está
    /// abierto y algo trabaja (el tiempo en vivo de cada fila). En el segundo
    /// justo de la grilla de gpui-m3, así cae en el mismo cuadro que un spinner.
    fn start_agent_clock(&mut self, cx: &mut Context<Self>) {
        self.agent_clock += 1;
        let generation = self.agent_clock;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(gpui_m3::motion::tick_delay(1.)).await;
            let alive = this.update(cx, |view, cx| {
                if view.agent_clock != generation || view.pop != Some(Pop::Agents) {
                    return false;
                }
                if view.active_chat().is_some_and(|c| c.running_tasks() > 0 || view.busy_children(&c.key) > 0) {
                    cx.notify();
                }
                true
            });
            if !matches!(alive, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    /// El evento `rate_limit` del sidecar: actualiza «Cuenta y uso» si está
    /// abierto o ya cargado, y deja o quita el chip de aviso (`agent.ts:383`).
    pub(super) fn read_rate_limit(&mut self, info: &Value) {
        let mut windows = self.usage.as_ref().map(|u| u.windows.clone()).unwrap_or_default();
        let alert = apply_rate_limit(&mut windows, info);
        // Sin la cuenta cargada, las ventanas llegarán enteras con la primera
        // lectura de `usage`: no se arma un `UsageInfo` a medias.
        if let Some(usage) = self.usage.as_mut() {
            usage.windows = windows;
        }
        match alert {
            Some(alert) => self.rate_alert = Some(alert),
            None => {
                let label = info.get("rateLimitType").and_then(Value::as_str).map(rate_label);
                if self.rate_alert.as_ref().is_some_and(|a| Some(&a.label) == label.as_ref()) {
                    self.rate_alert = None;
                }
            }
        }
    }

    fn load_usage(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.info_key() else {
            self.ensure_probe(cx);
            self.usage = Some(UsageInfo { error: Some(tr("pill.code.usage.connecting").into()), ..Default::default() });
            return;
        };
        self.usage = Some(UsageInfo::default());
        // El contexto es el de una conversación; la de sondeo no tiene.
        if key != super::PROBE {
            self.refresh_context(&key, cx);
        }
        self.request("account", json!({ "key": key }), cx, |view, reply, _| {
            let info = view.usage.get_or_insert_with(UsageInfo::default);
            match reply {
                Ok(account) => {
                    info.email = account.get("email").and_then(Value::as_str).map(super::config::mask_emails);
                    if info.plan.is_none() {
                        info.plan = account.get("subscriptionType").and_then(Value::as_str).map(plan_name);
                    }
                }
                Err(error) => info.error = Some(error),
            }
        });
        self.request("usage", json!({ "key": key }), cx, |view, reply, _| {
            let info = view.usage.get_or_insert_with(UsageInfo::default);
            let Ok(usage) = reply else {
                return;
            };
            if let Some(plan) = usage.get("subscription_type").and_then(Value::as_str) {
                info.plan = Some(plan_name(plan));
            }
            info.windows = usage_windows(usage.get("rate_limits").unwrap_or(&Value::Null));
        });
    }

    /// Si va el anillo de contexto: con Claude siempre; con otro agente, solo si
    /// informó su contexto (si no, mostraba un 0 % falso).
    pub(super) fn shows_context_ring(&self) -> bool {
        self.current_agent().is_none() || self.active_chat().is_some_and(|chat| chat.context.is_some())
    }

    /// El anillo de contexto junto a enviar.
    pub(super) fn context_ring(&self, cx: &mut Context<Self>) -> AnyElement {
        let known = self.active_chat().and_then(|c| c.context);
        let (used, max) = known.unwrap_or((0, 200_000));
        let value = if max > 0 { used as f32 / max as f32 } else { 0. };
        let pct = (value * 100.).round() as u32;
        // El porcentaje y, si Claude Code ya lo dijo, los tokens contra el límite.
        let tip = match known {
            Some((used, max)) => tf("pill.code.usage.contextPctTokens", &[("pct", &pct), ("used", &fmt(Some(used))), ("max", &fmt(Some(max)))]),
            None => tf("pill.code.usage.contextPct", &[("pct", &pct)]),
        };
        div()
            .id("composer-context")
            .size(px(32.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(16.))
            .cursor_pointer()
            .when(self.pop == Some(Pop::Usage), |el| el.bg(t().hover))
            .tooltip(crate::hover::tip_text(tip.into()))
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_pop(Pop::Usage, cx)))
            .child(Ring::new("context-ring", value).size(px(16.)).stroke(2.5).warn_at(0.8))
            .into_any_element()
    }

    /// Los chips de agentes, Remote Control y el aviso de uso bajo la caja: solo íconos (con el
    /// número o el porcentaje cuando dicen algo), cada uno con su globito. Los que el usuario
    /// escondió en Apariencia no salen.
    pub(super) fn agent_chips(&self, _compact: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let scheme = *gpui_m3::Theme::of(cx);
        let config = self.config();
        let chat = self.active_chat();
        // Los subagentes de Claude y los que esta conversación delegó con `atic_delegate`. Un
        // comando en segundo plano no es un agente: si solo hay comandos, el chip lo dice así.
        let running = chat.map(|c| c.running_agents() + self.busy_children(&c.key)).unwrap_or(0);
        let commands = chat.map(|c| c.running_commands()).unwrap_or(0);
        let only_commands = running == 0 && commands > 0;
        let mut chips = Vec::new();
        // Agentes: solo el ícono; con algo corriendo, el número al lado.
        // Solo con algo corriendo (o su panel abierto): quieto era un ícono más sin nombre.
        let count = if only_commands { commands } else { running };
        if self.configs.status_shown("agents") && (count > 0 || self.pop == Some(Pop::Agents)) {
            let icon: AnyElement = Icon::new(if only_commands { "terminal" } else { "layers" }).size(px(16.)).color(if count > 0 { scheme.primary } else { scheme.on_surface_variant }).into_any_element();
            let tip = if count > 0 {
                if only_commands {
                    tf(if commands == 1 { "pill.code.tools.groupCommand" } else { "pill.code.tools.groupCommands" }, &[("n", &commands)])
                } else if running == 1 {
                    tr("pill.code.usage.oneAgent").to_string()
                } else {
                    tf("pill.code.usage.nAgents", &[("count", &running)])
                }
            } else {
                tr("pill.code.usage.agentMapTip").to_string()
            };
            let on_click = cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_pop(Pop::Agents, cx));
            chips.push(icon_chip("agents-chip", icon, (count > 0).then(|| count.to_string()), self.pop == Some(Pop::Agents), tip, on_click, cx));
        }
        // Lo que un agente dejó «Por probar»: su número, y al tocarlo el panel en esa sección.
        let to_test = self.to_test.items.len();
        if self.configs.status_shown("agents") && to_test > 0 {
            let icon = gpui::svg().path("icons/circle-check.svg").size(px(16.)).text_color(scheme.primary).into_any_element();
            let on_click = cx.listener(|view, _: &ClickEvent, _, cx| {
                view.to_test.reveal.set(view.pop != Some(Pop::Subagents));
                view.toggle_pop(Pop::Subagents, cx);
            });
            chips.push(icon_chip("to-test-chip", icon, Some(to_test.to_string()), self.pop == Some(Pop::Subagents), tf("pill.code.toTest.chip", &[("n", &to_test)]), on_click, cx));
        }
        // Remote Control: el ícono con un punto que dice si está conectado (verde), conectando
        // (ámbar) o apagado (sin punto).
        if self.configs.status_shown("remote") {
            let connected = chat.is_some_and(|c| c.remote_url.is_some() || c.remote_state.as_deref() == Some("connected"));
            // Sin sesión todavía (nada enviado), no hay nada que conectar: se dice cuándo pasa.
            let live = chat.is_some_and(|c| c.live);
            let (dot, tip) = match (config.remote_control, connected) {
                (false, _) => (None, tr("pill.code.usage.rcOffTip")),
                (true, true) => (Some(scheme.success), tr("pill.code.usage.rcOnTip")),
                (true, false) if !live => (Some(scheme.warning), tr("pill.code.view.rcPending")),
                (true, false) => (Some(scheme.warning), tr("pill.code.usage.rcConnectingTip")),
            };
            let icon = div()
                .relative()
                .child(gpui::svg().path("icons/cast.svg").size(px(16.)).text_color(if dot.is_some() { scheme.on_surface } else { scheme.on_surface_variant }))
                .when_some(dot, |el, dot| {
                    el.child(div().absolute().right(px(-3.)).bottom(px(-2.)).size(px(8.)).rounded_full().border_2().border_color(scheme.surface).bg(dot))
                })
                .into_any_element();
            let on_click = cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_pop(Pop::Remote, cx));
            chips.push(icon_chip("rc-chip", icon, None, self.pop == Some(Pop::Remote), format!("Remote Control · {tip}"), on_click, cx));
        }
        // El servidor avisó que la ventana se acerca al límite o ya lo alcanzó: un anillo con el
        // porcentaje; el globito dice cuál ventana.
        if let Some(alert) = self.rate_alert.as_ref().filter(|_| self.configs.status_shown("usage")) {
            let tip = if alert.rejected { tr("pill.code.usage.limitReached") } else { tr("pill.code.usage.limitNear") };
            let percent = alert.percent.round();
            let ring = Ring::new("rate-ring", (percent as f32 / 100.).clamp(0., 1.)).size(px(15.)).stroke(2.5).into_any_element();
            let on_click = cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_pop(Pop::Usage, cx));
            chips.push(icon_chip("rate-chip", ring, Some(format!("{} {percent}%", alert.label.split(" (").next().unwrap_or(&alert.label))), self.pop == Some(Pop::Usage), format!("{} · {percent}% · {tip}", alert.label), on_click, cx));
        }
        chips
    }

    /// «Cuenta y uso» o el mapa de agentes, sobre la caja de texto a la derecha.
    pub(super) fn pop_layer(&self, window: &mut gpui::Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.pop_last.show("pop-presence", self.pop.filter(|_| self.composer_bounds.get().is_some()), window, cx)?;
        let pop = shown.value;
        let bounds = self.composer_bounds.get()?;
        let leaving = shown.leaving;
        let content = self.unified_popover(pop, cx);
        Some(
            deferred(
                div()
                    .absolute()
                    .occlude()
                    .inset_0()
                    .when(!leaving, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                if let Some(pop) = view.pop.take() {
                                    view.note_dismiss(super::Dismissed::Pop(pop));
                                }
                                cx.notify();
                            }),
                        )
                    })
                    .child(
                        anchored()
                            .position(point(bounds.right(), bounds.top() - px(8.)))
                            .anchor(Anchor::BottomRight)
                            .snap_to_window_with_margin(px(8.))
                            .child(
                                div()
                                    .id("pop-card")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .child(shown.shrink(Anchor::BottomRight, content)),
                            ),
                    )
                    // El popover va diferido, después de la capa de indicadores de la
                    // ventana: los huecos de sus filas (`spinners::slot`) los dibuja esta
                    // capa propia, encima de la tarjeta, y sus cuadros no tocan las secciones.
                    .children(self.sections.as_ref().map(|sections| sections.pop_spinners.clone())),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn close_button(id: &'static str, cx: &mut Context<Self>) -> IconButton {
        IconButton::new(id, "x").size(px(32.)).target(px(40.)).tooltip(tr("pill.code.usage.close")).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            view.pop = None;
            cx.notify();
        }))
    }

    /// Una sola tarjeta con pestañas (Cuenta y uso / Agentes / Remote): las pestañas y el
    /// cierre quedan fijos arriba y solo el contenido se desplaza (`Menu::header`).
    fn unified_popover(&self, pop: Pop, cx: &mut Context<Self>) -> AnyElement {
        let chat = self.active_chat();
        let working = chat.map(|c| c.running_agents() + self.busy_children(&c.key)).unwrap_or(0);
        // Remote Control es de Claude: con un agente ACP no va.
        let remote = self.current_agent().is_none();
        let selected = match pop {
            Pop::Usage => 0,
            Pop::Agents => 1,
            Pop::Subagents => 2,
            Pop::Remote => 3,
        };
        let agents_label = if working > 0 { format!("{} ({working})", tr("pill.code.usage.agents")) } else { tr("pill.code.usage.agents").to_string() };
        let set_tab = cx.listener(move |view, tab: &usize, _, cx| {
            view.show_pop(match *tab {
                1 => Pop::Agents,
                2 => Pop::Subagents,
                3 => Pop::Remote,
                _ => Pop::Usage,
            }, cx);
        });
        let mut tabs = vec![IconTab::new("gauge", tr("pill.code.usage.title")), IconTab::new("layers", agents_label), IconTab::new("icons/sliders.svg", tr("pill.code.subagents.chip"))];
        if remote {
            tabs.push(IconTab::new("plug", tr("pill.code.usage.tabRemote")));
        }
        let header = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w(px(0.)).child(IconTabs::new("usage-tabs", tabs, selected).on_change(move |tab, window, cx| set_tab(&tab, window, cx))))
            .child(Self::close_button("pop-close", cx));
        let width = if matches!(pop, Pop::Agents | Pop::Subagents) { 420. } else { 380. };
        let mut menu = Menu::new("usage-pop").width(width).max_h(px(520.)).origin(Anchor::BottomRight).pin_to_anchor(true).content_key(pop as u64).header(header);
        if pop == Pop::Subagents {
            return self.subagents_settings(menu, cx).into_any_element();
        }
        for item in match pop {
            Pop::Usage => self.usage_items(cx),
            Pop::Agents => self.agents_items(cx),
            Pop::Subagents => Vec::new(),
            Pop::Remote => self.remote_items(cx),
        } {
            menu = menu.item(item);
        }
        menu.into_any_element()
    }

    /// El contenido de «Cuenta y uso»: el héroe de contexto con su número y su barra (el %
    /// real que ya calcula el código), el aviso cuando una ventana pasa del 80 % (qué ventana
    /// y cuándo se reinicia; sin botón porque «compactar» no se puede pedir desde aquí), la
    /// cuenta y el plan en una línea, cada ventana con su barra y el turno en otra línea.
    fn usage_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let chat = self.active_chat();
        let context = chat.and_then(|c| c.context);
        let info = self.usage.clone().unwrap_or_default();
        let ratio = context.map(|(used, max)| if max > 0 { used as f32 / max as f32 } else { 0. }).unwrap_or(0.);
        let pct = (ratio.clamp(0., 1.) * 100.).round() as u32;
        let mut items = Vec::new();
        items.push(
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .px(px(10.))
                .py(px(6.))
                .child(div().flex_none().text_size(px(34.)).font_weight(FontWeight::SEMIBOLD).child(format!("{pct} %")))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        // Sin onda: `WavyProgress` anima a 30 fps aunque el valor no cambie, y
                        // aquí rehacía la raíz de la ventana mientras el popover estaba abierto.
                        .child(LinearProgress::new("usage-hero", ratio).height(px(12.)).danger(ratio >= 0.8))
                        .child(div().text_size(px(12.)).text_color(t.muted).child(match context {
                            Some((used, max)) => tf("pill.code.usage.contextTokens", &[("used", &fmt(Some(used))), ("max", &fmt(Some(max)))]),
                            None => tr("pill.code.usage.contextNone").to_string(),
                        })),
                )
                .into_any_element(),
        );
        // La ventana más llena que pasó del 80 %: qué ventana y cuándo se reinicia.
        if let Some((label, percent, resets)) = info.windows.iter().filter(|w| w.1 >= 80.).max_by(|a, b| a.1.total_cmp(&b.1)).cloned() {
            let title = if percent >= 100. { tr("pill.code.usage.limitReachedTitle") } else { tr("pill.code.usage.limitNearTitle") };
            items.push(
                div()
                    .flex()
                    .gap(px(10.))
                    .mx(px(4.))
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(px(16.))
                    .bg(scheme.error_container)
                    .text_color(scheme.on_error_container)
                    .child(Icon::new("alert").size(px(20.)).color(scheme.on_error_container))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_size(px(12.5)).child(format!("{label} · {} % · {resets}", percent.round()))),
                    )
                    .into_any_element(),
            );
        } else if context.is_some() && ratio >= 0.8 {
            items.push(div().px(px(10.)).text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.usage.contextHigh")).into_any_element());
        }
        if let Some(error) = info.error.clone() {
            items.push(div().px(px(10.)).text_size(px(12.)).text_color(t.muted).child(error).into_any_element());
        }
        // La cuenta y el plan caben en una línea, con elipsis.
        let account = match (&info.email, &info.plan) {
            (Some(email), Some(plan)) => format!("{email} · {plan}"),
            (Some(email), None) => email.clone(),
            (None, Some(plan)) => plan.clone(),
            (None, None) => String::new(),
        };
        if !account.is_empty() {
            items.push(div().px(px(10.)).py(px(2.)).text_size(px(12.5)).text_color(t.muted).truncate().child(account).into_any_element());
        }
        for (index, (label, value, resets)) in info.windows.iter().enumerate() {
            items.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(4.))
                    .child(div().flex().justify_between().child(label.clone()).child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{}%", value.round()))))
                    .child(LinearProgress::new(("usage-window", index), *value / 100.).height(px(8.)).danger(*value >= 80.))
                    .child(div().text_size(px(12.)).text_color(t.muted).child(resets.clone()))
                    .into_any_element(),
            );
        }
        // El turno también en una línea, con elipsis.
        if let Some(chat) = chat {
            let line = [
                format!("{} {}", tr("pill.code.usage.input"), fmt(Some(chat.tokens.0))),
                format!("{} {}", tr("pill.code.usage.output"), fmt(Some(chat.tokens.1))),
                format!("{} {}", tr("pill.code.usage.cache"), fmt(Some(chat.tokens.2))),
                format!("{} ${:.2}", tr("pill.code.usage.cost"), chat.total_cost),
            ]
            .join(" · ");
            items.push(div().px(px(10.)).py(px(4.)).text_size(px(12.5)).text_color(t.muted).truncate().child(line).into_any_element());
        }
        items
    }

    /// El contenido de la pestaña «Agentes»: la conversación principal y una sola lista con
    /// las tareas del SDK y los subagentes delegados (`subagent_map`), cada uno con su estado
    /// y su tiempo en vivo. El reloj de 1 s que ya existe (`start_agent_clock`) los actualiza;
    /// no se agrega otro continuo.
    fn agents_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let mut items = Vec::new();
        let Some(chat) = self.active_chat() else {
            items.push(div().px(px(10.)).py(px(8.)).text_color(t.muted).child(tr("pill.code.usage.noTasks")).into_any_element());
            return items;
        };
        let title = if super::chat::is_default_title(&chat.title) { tr("pill.code.usage.mainConversation").to_string() } else { chat.title.clone() };
        let model = chat.model.clone().map(|m| super::config::model_name(&[], &m)).unwrap_or_default();
        items.push(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .mx(px(4.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(12.))
                .bg(t.hover)
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().size(px(8.)).rounded_full().bg(if chat.busy { scheme.primary } else { scheme.success }))
                .child(div().flex_1().min_w(px(0.)).truncate().child(title))
                .child(div().flex_none().text_size(px(11.5)).text_color(t.muted).font_weight(FontWeight::NORMAL).child(model))
                .into_any_element(),
        );
        // Agentes y comandos van en bloques aparte: son cosas distintas (uno razona, el otro
        // corre un proceso). Dentro de cada bloque, lo más reciente primero.
        let is_command = |task: &Task| matches!(task.kind.as_str(), "local_bash" | "monitor");
        let (sub_working, sub_done) = self.subagent_map(chat, cx).unwrap_or_default();
        let mut agents_working: Vec<(Instant, AnyElement)> = Vec::new();
        let mut agents_done: Vec<(Instant, AnyElement)> = Vec::new();
        let mut commands_working: Vec<(Instant, AnyElement)> = Vec::new();
        let mut commands_done: Vec<(Instant, AnyElement)> = Vec::new();
        for task in chat.tasks.iter().rev() {
            let row = (task.started, self.task_row(task, cx));
            match (is_command(task), task.status == "running") {
                (false, true) => agents_working.push(row),
                (false, false) => agents_done.push(row),
                (true, true) => commands_working.push(row),
                (true, false) => commands_done.push(row),
            }
        }
        agents_working.extend(sub_working);
        agents_done.extend(sub_done);
        for rows in [&mut agents_working, &mut agents_done, &mut commands_working, &mut commands_done] {
            rows.sort_by(|a, b| b.0.cmp(&a.0));
        }
        if agents_working.is_empty() && agents_done.is_empty() && commands_working.is_empty() && commands_done.is_empty() {
            items.push(div().px(px(10.)).py(px(8.)).text_color(t.muted).child(tr("pill.code.usage.noTasks")).into_any_element());
            return items;
        }
        let section = |label: String| div().px(px(4.)).text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(t.accent).child(label);
        let blocks = [
            (tr("pill.code.usage.agentsSection"), agents_working, agents_done, self.agents_done_open, "agents-done"),
            (tr("pill.code.usage.commandsSection"), commands_working, commands_done, self.commands_done_open, "commands-done"),
        ];
        // Lo que está corriendo va primero, de los dos bloques; los terminados, plegados,
        // después: así lo vivo se ve sin hacer scroll aunque haya decenas de terminados.
        let mut finished = Vec::new();
        for (title, working, done, open, id) in blocks {
            if !working.is_empty() {
                items.push(div().px(px(10.)).pt(px(8.)).child(section(format!("{title} · {}", working.len()))).into_any_element());
                items.extend(working.into_iter().map(|(_, row)| row));
            }
            if !done.is_empty() {
                finished.push((title, done, open, id));
            }
        }
        for (title, done, open, id) in finished {
            let count = done.len();
            items.push(
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_h(px(40.))
                    .px(px(10.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if id == "agents-done" {
                            view.agents_done_open = !view.agents_done_open;
                        } else {
                            view.commands_done_open = !view.commands_done_open;
                        }
                        cx.notify();
                    }))
                    .child(div().text_size(px(12.5)).text_color(t.muted).child(format!("{title} · {}", tf("pill.code.usage.finishedSection", &[("count", &count)]))))
                    .child(gpui_m3::Icon::new(if open { "chevron-down" } else { "chevron-right" }).size(px(13.)).color(t.muted))
                    .into_any_element(),
            );
            if open {
                items.extend(done.into_iter().map(|(_, row)| row));
            }
        }
        items
    }

    /// El contenido de la pestaña «Remote»: el interruptor con su estado en palabras y la
    /// leyenda de cada punto. El interruptor hace lo mismo que hacía el chip (prender o
    /// apagar y avisar con un toast).
    fn remote_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let config = self.config();
        let chat = self.active_chat();
        let connected = chat.is_some_and(|c| c.remote_url.is_some() || c.remote_state.as_deref() == Some("connected"));
        // Sin sesión todavía (nada enviado), no hay nada que conectar: se dice cuándo pasa.
        let live = chat.is_some_and(|c| c.live);
        let (dot, desc): (Option<gpui::Hsla>, String) = match (config.remote_control, connected) {
            (false, _) => (None, tr("pill.code.usage.rcOffTip").to_string()),
            (true, true) => (Some(scheme.success), tr("pill.code.usage.rcOnTip").to_string()),
            (true, false) if !live => (Some(scheme.warning), tr("pill.code.view.rcPending").to_string()),
            (true, false) => (Some(scheme.warning), tr("pill.code.usage.rcConnectingTip").to_string()),
        };
        let view = cx.weak_entity();
        let switch = Switch::new(("rc-switch", 0usize), config.remote_control).on_toggle(move |now, _, cx| {
            let _ = view.update(cx, |view, cx| {
                view.set_config(|c| c.remote_control = now, cx);
                view.show_toast(if now { tr("pill.code.usage.rcOnToast") } else { tr("pill.code.usage.rcOffToast") }, cx);
            });
        });
        let mut items = vec![
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .mx(px(4.))
                .px(px(10.))
                .py(px(8.))
                .min_h(px(56.))
                .rounded(px(16.))
                .bg(t.hover)
                .child(div().flex_none().size(px(8.)).rounded_full().bg(dot.unwrap_or(scheme.outline_variant)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(13.)).child(tr("pill.code.usage.tabRemote")))
                        .child(div().text_size(px(12.)).text_color(t.muted).child(desc)),
                )
                .child(switch)
                .into_any_element(),
        ];
        let legend = |color: gpui::Hsla, label: &'static str| {
            div().flex().items_center().gap(px(8.)).text_size(px(12.)).text_color(t.muted).child(div().flex_none().size(px(8.)).rounded_full().bg(color)).child(label)
        };
        items.push(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .px(px(14.))
                .py(px(4.))
                .child(legend(scheme.success, tr("pill.code.usage.rcLegendOn")))
                .child(legend(scheme.warning, tr("pill.code.usage.rcLegendConnecting")))
                .child(legend(scheme.outline_variant, tr("pill.code.usage.rcLegendOff")))
                .into_any_element(),
        );
        items
    }

    /// Una fila del mapa de agentes: lo que hace, su tipo, el tiempo (en vivo
    /// si trabaja) y los tokens; Detener a la mano y el detalle al abrirla.
    fn task_row(&self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let scheme = *gpui_m3::Theme::of(cx);
        let chat = self.active_chat();
        let live = task.status == "running";
        let color = match task.status.as_str() {
            "running" => scheme.primary,
            "completed" => scheme.success,
            "failed" => scheme.error,
            _ => scheme.outline,
        };
        let open = self.expanded.contains(&format!("task-{}", task.id));
        let toggle = format!("task-{}", task.id);
        let duration_ms = if live { Some(task.started.elapsed().as_millis() as u64) } else { task.duration_ms };
        let meta = [duration(duration_ms), task.tokens.map(|t| format!("{} tok", fmt(Some(t)))).unwrap_or_default()]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let mut sub = task_kind(&task.kind, task.background);
        if !live {
            sub = format!("{sub} · {}", task_state(&task.status));
        }
        let label = chat.map(|c| c.task_label(task)).unwrap_or_else(|| task.description.clone());
        let (stop_id, background_id) = (task.id.clone(), task.tool_use_id.clone());
        let can_background = live && !task.background && background_id.is_some();
        let has_detail = task.summary.is_some() || task.tool_uses.is_some() || can_background;
        let marker = if live && super::view::expressive() {
            // El hueco lo dibuja la capa de indicadores del popover (`pop_layer`).
            super::spinners::slot(16.).into_any_element()
        } else {
            MorphDot::new(SharedString::from(format!("task-dot-{}", task.id)), if live { DotShape::Square } else { DotShape::Circle })
                .size(px(8.))
                .color(color)
                .into_any_element()
        };
        div()
            .id(SharedString::from(format!("task-row-{}", task.id)))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .px(px(10.))
            .py(px(6.))
            .min_h(px(44.))
            .rounded(px(12.))
            .cursor_pointer()
            .hover(|el| el.bg(t.hover))
            .tooltip(crate::hover::tip_text(SharedString::from(task.description.clone())))
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                if !view.expanded.remove(&toggle) {
                    view.expanded.insert(toggle.clone());
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(16.)).flex_none().flex().justify_center().child(marker))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().line_clamp(2).child(label))
                            .child(div().text_size(px(11.5)).text_color(t.muted).child(sub)),
                    )
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.muted).child(meta))
                    .when(live, |el| {
                        el.child(
                            IconButton::new(SharedString::from(format!("task-stop-{}", task.id)), "stop").tonal().danger(true).hover_morph(true).size(px(40.)).tooltip(tr("pill.code.usage.stop")).on_click(cx.listener(
                                move |view, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    view.task_call("stopTask", json!({ "taskId": stop_id }), cx);
                                },
                            )),
                        )
                    }),
            )
            .when(open, |el| {
                el.when_some(task.summary.clone(), |el, summary| el.child(div().text_size(px(12.5)).child(summary)))
                    .when_some(task.tool_uses, |el, n| el.child(div().text_size(px(12.)).text_color(t.muted).child(tf("pill.code.usage.toolsUsed", &[("n", &n)]))))
                    .when(can_background, |el| {
                        let id = background_id.clone().unwrap_or_default();
                        el.child(div().flex().child(Chip::new(SharedString::from(format!("task-bg-{}", task.id)), tr("pill.code.usage.toBackground")).on_click(
                            cx.listener(move |view, _: &ClickEvent, _, cx| view.task_call("backgroundTasks", json!({ "toolUseId": id }), cx)),
                        )))
                    })
                    .when(!has_detail, |el| el.child(div().text_size(px(12.)).text_color(t.muted).child(task.description.clone())))
            })
            .into_any_element()
    }

    fn task_call(&mut self, method: &str, mut params: Value, cx: &mut Context<Self>) {
        let Some(key) = self.active_chat().filter(|c| c.live).map(|c| c.key.clone()) else {
            return;
        };
        params["key"] = json!(key);
        self.request(method, params, cx, |view, reply, cx| {
            if let Err(error) = reply {
                view.show_toast(error, cx);
            }
        });
    }
}

fn plan_name(plan: &str) -> String {
    let mut name = plan.to_string();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    format!("Claude {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_el_formato_nuevo_de_los_limites() {
        let limits = json!({
            "five_hour": { "utilization": 99.0 },
            "limits": [
                { "kind": "session", "group": "session", "percent": 12.0, "resets_at": null },
                { "kind": "weekly_all", "group": "weekly", "percent": 40.5 },
                { "kind": "weekly_model", "group": "weekly", "percent": 70.0, "scope": { "model": { "display_name": "Fable" } } },
                { "kind": "weekly_surface", "group": "weekly", "percent": 5.0, "scope": { "model": null, "surface": "apps" } },
                { "kind": "other", "percent": null }
            ]
        });
        let windows: Vec<(String, f32)> = usage_windows(&limits).into_iter().map(|(label, value, _)| (label, value)).collect();
        // Con `limits` no se miran las ventanas viejas, y los sin porcentaje se saltan.
        assert_eq!(
            windows,
            vec![("Sesión (5 h)".into(), 12.0), ("Semana (7 días)".into(), 40.5), ("Semana · Fable".into(), 70.0), ("Semana · apps".into(), 5.0)]
        );
    }

    #[test]
    fn el_evento_rate_limit_actualiza_las_ventanas_y_avisa() {
        let mut windows = vec![("Sesión (5 h)".to_string(), 30.0, "Se reinicia en 2 h".to_string())];
        // Aviso en una ventana que ya está: cambia su porcentaje (la fracción se vuelve %).
        let info = json!({ "status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.85, "resetsAt": chrono::Utc::now().timestamp() + 3 * 3600 + 60 });
        let alert = apply_rate_limit(&mut windows, &info).unwrap();
        assert_eq!((alert.label.as_str(), alert.percent.round(), alert.rejected), ("Sesión (5 h)", 85., false));
        assert_eq!(windows.len(), 1);
        assert_eq!((windows[0].1.round(), windows[0].2.as_str()), (85., "Se reinicia en 3 h"));
        // Una ventana nueva se agrega; rechazada sin porcentaje conocido es 100 %.
        let info = json!({ "status": "rejected", "rateLimitType": "seven_day_opus" });
        let alert = apply_rate_limit(&mut windows, &info).unwrap();
        assert!(alert.rejected && alert.percent == 100.);
        assert_eq!(windows.len(), 1);
        let info = json!({ "status": "allowed", "rateLimitType": "seven_day", "utilization": 0.4 });
        assert!(apply_rate_limit(&mut windows, &info).is_none());
        assert_eq!(windows[1].0, "Semana (7 días)");
        assert_eq!(windows[1].1.round(), 40.);
        // Sin tipo no hay a qué ventana aplicarlo.
        assert!(apply_rate_limit(&mut windows, &json!({ "status": "rejected" })).is_none());
    }

    #[test]
    fn sin_limits_quedan_las_ventanas_de_siempre() {
        let limits = json!({ "five_hour": { "utilization": 30.0 }, "seven_day_opus": { "utilization": 10.0 }, "limits": [] });
        let windows: Vec<(String, f32)> = usage_windows(&limits).into_iter().map(|(label, value, _)| (label, value)).collect();
        assert_eq!(windows, vec![("Sesión (5 h)".into(), 30.0), ("Semana · Opus".into(), 10.0)]);
        assert!(usage_windows(&Value::Null).is_empty());
    }

    #[test]
    fn el_tipo_y_el_nombre_de_cada_tarea() {
        assert_eq!(task_kind("local_bash", true), "Comando en segundo plano");
        assert_eq!(task_kind("general-purpose", false), "Subagente · General");
        assert_eq!(task_kind("Explore", false), "Subagente · Explore");
        assert_eq!(task_kind("", false), "Tarea");
        assert_eq!(duration(Some(3_725_000)), "1 h 2 min");

        let mut chat = Chat::new("c1".into(), 0, std::path::PathBuf::from("."));
        chat.items.push(super::super::chat::Item::Tool(super::super::chat::ToolCall::new(
            "tool-1".into(),
            "Bash".into(),
            Some(json!({ "command": "npm run build -- --watch", "description": "Compila en modo vigilancia" })),
        )));
        let task = |tool: Option<&str>, description: &str| Task {
            id: "t".into(),
            tool_use_id: tool.map(str::to_string),
            description: description.into(),
            kind: "local_bash".into(),
            background: true,
            status: "running".into(),
            started: Instant::now(),
            tokens: None,
            tool_uses: None,
            duration_ms: None,
            summary: None,
        };
        // La descripción corta de la herramienta gana al comando entero.
        assert_eq!(chat.task_label(&task(Some("tool-1"), "npm run build -- --watch")), "Compila en modo vigilancia");
        assert_eq!(chat.task_label(&task(None, "Revisar tests")), "Revisar tests");
        assert_eq!(chat.task_label(&task(None, "")), "Comando en segundo plano");
    }

    #[test]
    fn un_comando_en_segundo_plano_no_cuenta_como_agente() {
        let task = |kind: &str, status: &str| Task {
            id: "t".into(),
            tool_use_id: None,
            description: String::new(),
            kind: kind.into(),
            background: true,
            status: status.into(),
            started: Instant::now(),
            tokens: None,
            tool_uses: None,
            duration_ms: None,
            summary: None,
        };
        let mut chat = Chat::new("c1".into(), 0, std::path::PathBuf::from("."));
        chat.tasks = vec![task("local_bash", "running"), task("monitor", "running"), task("local_agent", "running"), task("local_agent", "completed")];
        assert_eq!(chat.running_agents(), 1);
        assert_eq!(chat.running_commands(), 2);
    }
}
