//! Las solicitudes de permiso en Expressive, como en la referencia: todas apiladas al
//! final del hilo. La general (permitir, siempre, todo, rechazar con una
//! indicación), la de preguntas (AskUserQuestion) y la del plan (ExitPlanMode).

use std::collections::HashSet;
use std::sync::Mutex;

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, Div, Entity, FontWeight, SharedString};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use gpui_m3::{Badge, Button, ButtonSize, ButtonVariant, Card, ChoiceRow, IconButton, MenuItem, Shape, ShapeName, SplitButton, TextField, Tone};
use serde_json::{json, Value};

use super::chat::{Chat, Permission, ToolCall};
use super::style::{t, Style};
use crate::i18n::{t as tr, tf};
use super::CodeView;

/// Va al agente como motivo del rechazo: se queda en español, como el resto de lo que se le manda.
pub(super) const DENIED: &str = "El usuario rechazó esta acción.";

/// Las conversaciones donde el usuario eligió «Permitir todo»: dejan de preguntar hasta que
/// se elige otro modo o se cierra Atic. Va solo en memoria: el modo de permisos guardado es
/// uno para todos los proyectos, y un clic en una tarjeta no debe cambiarlo.
static ALLOWS_ALL: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn allows_all_list() -> std::sync::MutexGuard<'static, Vec<String>> {
    ALLOWS_ALL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// ¿La conversación `key` está en «Permitir todo»?
pub(super) fn allows_all(key: &str) -> bool {
    allows_all_list().iter().any(|allowed| allowed == key)
}

/// Pone `key` en «Permitir todo» sin tocar la sesión: lo usa una conversación nueva que parte
/// sin preguntar (`Configs::bypass_by_default`) antes de abrirse.
pub(super) fn mark_allow_all(key: &str) {
    let mut list = allows_all_list();
    if !list.iter().any(|allowed| allowed == key) {
        list.push(key.to_string());
    }
}

/// Saca de «Permitir todo» a `key` (o a todas) y devuelve las que estaban.
fn take_allows_all(key: Option<&str>) -> Vec<String> {
    let mut list = allows_all_list();
    let (ended, kept): (Vec<String>, Vec<String>) = std::mem::take(&mut *list).into_iter().partition(|allowed| key.is_none_or(|key| allowed == key));
    *list = kept;
    ended
}

/// Lo elegido en una tarjeta de preguntas: por pregunta, las opciones marcadas
/// y si está marcada «Otro».
#[derive(Default, Clone)]
pub struct AskPicks {
    pub picks: Vec<Vec<usize>>,
    pub other: Vec<bool>,
}

fn base_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// El título por defecto de la tarjeta, según la herramienta y quién la pide (`agent`:
/// Claude o el agente ACP de la conversación).
fn title_for(permission: &Permission, agent: &str) -> String {
    if let Some(title) = &permission.title {
        return title.clone();
    }
    let field = |name: &str| permission.input.get(name).and_then(Value::as_str).map(base_name).unwrap_or_default();
    match permission.tool.as_str() {
        "Bash" => tf("pill.code.permissions.titleBash", &[("agent", &agent)]),
        "Edit" | "MultiEdit" => tf("pill.code.permissions.titleEdit", &[("agent", &agent), ("file", &field("file_path"))]),
        "NotebookEdit" => tf("pill.code.permissions.titleEdit", &[("agent", &agent), ("file", &field("notebook_path"))]),
        "Write" => tf("pill.code.permissions.titleWrite", &[("agent", &agent), ("file", &field("file_path"))]),
        "Read" => tf("pill.code.permissions.titleRead", &[("agent", &agent), ("file", &field("file_path"))]),
        "Grep" => tf("pill.code.permissions.titleGrep", &[("agent", &agent)]),
        "WebFetch" => {
            let url = permission.input.get("url").and_then(Value::as_str).unwrap_or_default();
            match url.split("://").nth(1).and_then(|rest| rest.split('/').next()).filter(|host| !host.is_empty()) {
                Some(host) => tf("pill.code.permissions.titleOpenHost", &[("agent", &agent), ("host", &host)]),
                None => tf("pill.code.permissions.titleOpenPage", &[("agent", &agent)]),
            }
        }
        "WebSearch" => tf("pill.code.permissions.titleWebSearch", &[("agent", &agent)]),
        super::delegate::OUTSIDE_TOOL => tf("pill.code.permissions.titleDelegateOutside", &[("agent", &agent), ("folder", &field("cwd"))]),
        super::delegate::MODEL_TOOL => {
            let model = permission.input.get("model").and_then(Value::as_str).unwrap_or_default();
            tf("pill.code.permissions.titleModelSpend", &[("agent", &agent), ("model", &model)])
        }
        super::quota_gate::QUOTA_TOOL => super::quota_gate::card_title(&permission.input),
        _ => tf("pill.code.permissions.titleUse", &[("agent", &agent), ("tool", &permission.display_name.clone().unwrap_or_else(|| permission.tool.clone()))]),
    }
}

/// Las reglas que agrega «Permitir siempre», en texto: `Bash(cargo test:*)`.
pub(super) fn describe_suggestions(suggestions: &Value) -> String {
    describe_rules(suggestions, None)
}

/// Lo mismo, pero cada regla en una línea corta (a lo más `max` caracteres de su contenido),
/// para el menú de «Permitir ▾»: un script de 60 líneas no debe tapar «Permitir todo».
fn describe_suggestions_short(suggestions: &Value, max: usize) -> String {
    describe_rules(suggestions, Some(max))
}

/// La primera línea con texto de `content`, a lo más `max` caracteres; con «…» si se dejó algo fuera.
fn shorten_rule_content(content: &str, max: usize) -> String {
    let mut lines = content.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let more_lines = lines.next().is_some();
    if first.chars().count() > max {
        let cut: String = first.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    } else if more_lines {
        format!("{first}…")
    } else {
        first.to_string()
    }
}

fn describe_rules(suggestions: &Value, max: Option<usize>) -> String {
    let mut parts = Vec::new();
    for suggestion in suggestions.as_array().into_iter().flatten() {
        if let Some(rules) = suggestion.get("rules").and_then(Value::as_array) {
            for rule in rules {
                let tool = rule.get("toolName").and_then(Value::as_str).unwrap_or_default();
                match rule.get("ruleContent").and_then(Value::as_str) {
                    Some(content) => match max {
                        Some(max) => parts.push(format!("{tool}({})", shorten_rule_content(content, max))),
                        None => parts.push(format!("{tool}({content})")),
                    },
                    None => parts.push(tool.to_string()),
                }
            }
        } else if let Some(mode) = suggestion.get("mode").and_then(Value::as_str) {
            parts.push(tf("pill.code.permissions.mode", &[("mode", &mode)]));
        } else if let Some(dirs) = suggestion.get("directories").and_then(Value::as_array) {
            parts.extend(dirs.iter().filter_map(Value::as_str).map(str::to_string));
        }
    }
    parts.join(", ")
}

fn questions(permission: &Permission) -> Vec<&Value> {
    permission.input.get("questions").and_then(Value::as_array).map(|list| list.iter().collect()).unwrap_or_default()
}

fn options(question: &Value) -> Vec<(String, Option<String>)> {
    question
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|option| {
            let label = option.get("label").and_then(Value::as_str).unwrap_or_default().to_string();
            let description = option.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()).map(str::to_string);
            (label, description)
        })
        .collect()
}

/// Lo que va al agente si sigue planificando (también desde el celular).
pub(super) const KEEP_PLANNING: &str = "El usuario quiere seguir planificando.";
/// Lo que se le contesta a un subagente en plan cuyo orquestador decide (`deny_plan_for_orchestrator`).
const PLAN_AS_REPLY: &str = "Quien te delegó la tarea pidió solo el análisis, no cambios: no salgas del modo plan. Entrega ese mismo informe completo como respuesta final en texto, sin resumirlo (veredicto, hallazgos con archivo:línea y la corrección propuesta).";

/// Alto máximo de la vista previa de la herramienta en la tarjeta de permiso; pasado esto, scroll.
const PREVIEW_MAX_HEIGHT: f32 = 220.;
/// Cuántos caracteres de cada regla caben en el menú de «Permitir ▾».
const RULE_MENU_CHARS: usize = 60;

/// Tope de lo que viaja al celular de una solicitud (el plan entero puede ser largo).
const PHONE_DETAIL_MAX: usize = 8 * 1024;

/// Una solicitud como la contesta el celular: el plan en Markdown, las preguntas con sus
/// opciones o, en un permiso, sobre qué es (el comando, la ruta).
pub(crate) fn phone_ask(permission: &Permission) -> super::link::PhoneAsk {
    let field = |key: &str| permission.input.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (detail, questions) = match permission.tool.as_str() {
        "ExitPlanMode" => (field("plan"), Vec::new()),
        "AskUserQuestion" => {
            let list = questions(permission)
                .into_iter()
                .map(|q| atic_sync::AgentQuestion {
                    question: q.get("question").and_then(Value::as_str).unwrap_or_default().to_string(),
                    header: q.get("header").and_then(Value::as_str).unwrap_or_default().to_string(),
                    options: options(q).into_iter().map(|(label, description)| atic_sync::QuestionOption { label, description: description.unwrap_or_default() }).collect(),
                    multi_select: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                })
                .collect();
            (None, list)
        }
        _ => {
            let about = ["command", "file_path", "notebook_path", "path", "url", "pattern", "query"].iter().find_map(|key| field(key));
            (about.or_else(|| permission.description.clone()).or_else(|| (!permission.input.is_null()).then(|| permission.input.to_string())), Vec::new())
        }
    };
    let detail = detail.map(|text| {
        if text.len() <= PHONE_DETAIL_MAX {
            return text;
        }
        let mut end = PHONE_DETAIL_MAX;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &text[..end])
    });
    super::link::PhoneAsk {
        id: permission.request_id.clone(),
        tool: permission.tool.clone(),
        detail,
        can_always: permission.tool == "ExitPlanMode",
        questions,
    }
}

/// La respuesta a una decisión del celular, y el modo que queda si aprobó un plan
/// («Permitir siempre» en un plan es aprobarlo aceptando las ediciones). Una pregunta no
/// se aprueba sin respuestas: solo se rechaza.
pub(super) fn phone_decision(permission: &Permission, decision: atic_sync::Decision) -> Option<(Value, Option<&'static str>)> {
    use atic_sync::Decision;
    let allow = || json!({ "behavior": "allow", "updatedInput": permission.input });
    match (permission.tool.as_str(), decision) {
        ("ExitPlanMode", Decision::Deny) => Some((json!({ "behavior": "deny", "message": KEEP_PLANNING }), None)),
        ("ExitPlanMode", Decision::Allow) => Some((allow(), Some("default"))),
        ("ExitPlanMode", Decision::AllowAlways) => Some((allow(), Some("acceptEdits"))),
        (_, Decision::Deny) => Some((json!({ "behavior": "deny", "message": DENIED }), None)),
        ("AskUserQuestion", _) => None,
        _ => Some((allow(), None)),
    }
}

/// Las respuestas del celular (una por pregunta, en orden; vacía: sin contestar) puestas
/// en la entrada de AskUserQuestion, como las arma `submit_answers`.
pub(super) fn phone_answers(permission: &Permission, answers: &[String]) -> Value {
    let mut map = serde_json::Map::new();
    for (q, question) in questions(permission).iter().enumerate() {
        let text = question.get("question").and_then(Value::as_str).unwrap_or_default().to_string();
        map.insert(text, json!(answers.get(q).map(|a| a.trim()).unwrap_or_default()));
    }
    let mut input = permission.input.clone();
    input["answers"] = Value::Object(map);
    json!({ "behavior": "allow", "updatedInput": input })
}

/// Una tecla sobre las solicitudes de permiso (Permission.tsx:90-96, 209-217, 305-312).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PermKey {
    Enter,
    /// Ctrl+Enter: envía las respuestas de una pregunta desde cualquier parte.
    CtrlEnter,
    Escape,
}

/// Dónde se pulsó: en la caja del chat vacía o en el campo de la tarjeta.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PermAt {
    Composer,
    Field { empty: bool },
}

/// Lo que hace la tecla.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PermAction {
    Allow,
    /// Rechaza (con la indicación del campo, si la hay).
    Deny,
    /// Envía las respuestas de AskUserQuestion.
    Submit,
    /// Cancela una pregunta.
    Cancel,
    /// «No, seguir planificando» (con la indicación, si la hay).
    KeepPlanning,
}

/// Como en la referencia: en un permiso, Enter permite (salvo `defaultToNo`), Esc
/// rechaza y Enter en el campo rechaza con el texto; en una pregunta, Esc
/// cancela y Enter en «Otro» o Ctrl+Enter envían si está completa; en el
/// plan, Esc y Enter en el campo con texto siguen planificando.
pub fn permission_key(tool: &str, default_to_no: bool, key: PermKey, at: PermAt, complete: bool) -> Option<PermAction> {
    match (tool, key, at) {
        ("AskUserQuestion", PermKey::Escape, _) => Some(PermAction::Cancel),
        ("AskUserQuestion", PermKey::CtrlEnter, _) | ("AskUserQuestion", PermKey::Enter, PermAt::Field { .. }) => {
            complete.then_some(PermAction::Submit)
        }
        ("AskUserQuestion", PermKey::Enter, PermAt::Composer) => None,
        ("ExitPlanMode", PermKey::Escape, _) => Some(PermAction::KeepPlanning),
        ("ExitPlanMode", PermKey::Enter | PermKey::CtrlEnter, PermAt::Field { empty: false }) => Some(PermAction::KeepPlanning),
        ("ExitPlanMode", _, _) => None,
        (_, PermKey::Escape, _) => Some(PermAction::Deny),
        (_, PermKey::Enter | PermKey::CtrlEnter, PermAt::Field { empty }) => (!empty).then_some(PermAction::Deny),
        (_, PermKey::Enter | PermKey::CtrlEnter, PermAt::Composer) => (!default_to_no).then_some(PermAction::Allow),
    }
}

// --- Piezas de la tarjeta: Expressive con gpui-m3; Formal y Glass con los tokens -------

/// Qué tanto destaca un botón de la tarjeta. Formal y Glass no distinguen
/// entre tonal y con borde más que por el fondo.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Weight {
    Filled,
    Tonal,
    Outlined,
}

/// Un archivo adjunto a una respuesta, con su «×». En Formal y Glass usa el mismo par de la
/// tarjeta (`control` con `on_attention`), que contrasta sobre su fondo.
fn file_chip(id: SharedString, name: String, on_remove: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static) -> AnyElement {
    let tokens = t();
    if tokens.style == Style::Expressive {
        return gpui_m3::Chip::input(id, name).on_remove(on_remove).into_any_element();
    }
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .h(px(28.))
        .pl(px(10.))
        .pr(px(4.))
        .rounded_full()
        .bg(tokens.control)
        .text_color(tokens.on_attention)
        .text_size(px(12.5))
        .child(div().max_w(px(220.)).truncate().child(name))
        .child(
            div()
                .id(id)
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(|el| el.bg(tokens.control2))
                .on_click(on_remove)
                .child(svg().path("icons/x.svg").size(px(11.)).text_color(tokens.on_attention)),
        )
        .into_any_element()
}

/// Un botón de la tarjeta. `autofocus` solo lo recibe el botón destacado; `tip` es el
/// globito de «Permitir siempre» con las reglas que va a agregar.
pub(super) fn action(
    id: SharedString,
    label: &'static str,
    weight: Weight,
    disabled: bool,
    autofocus: bool,
    tip: Option<SharedString>,
    focus: Option<gpui::FocusHandle>,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let tokens = t();
    if tokens.style == Style::Expressive {
        let mut button = Button::new(id, label)
            .size(ButtonSize::Comfortable)
            .disabled(disabled)
            .autofocus(autofocus)
            .on_click(on_click);
        if let Some(tip) = tip {
            button = button.tooltip(tip);
        }
        return match weight {
            Weight::Filled => button.filled(),
            Weight::Tonal => button.tonal(),
            Weight::Outlined => button.outlined(),
        }
        .into_any_element();
    }
    let el = div()
        .id(id)
        .px(px(16.))
        .h(px(34.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(tokens.r_btn.min(18.)))
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(13.))
        .map(|el| match weight {
            Weight::Filled => el.bg(tokens.accent).text_color(tokens.on_accent),
            Weight::Tonal => el.bg(tokens.control).text_color(tokens.on_attention).hover(|el| el.bg(tokens.control2)),
            Weight::Outlined => el.border_1().border_color(tokens.border).text_color(tokens.on_attention).hover(|el| el.bg(tokens.hover)),
        })
        .map(|el| if disabled { el.opacity(0.45) } else { el.cursor_pointer().on_click(on_click) })
        // Con el foco (el botón destacado, como `autofocus` en Expressive), Enter o
        // Espacio lo activan; un anillo de acento lo muestra.
        .when_some(focus, |el, handle| el.track_focus(&handle).focus(|style| style.border_2().border_color(tokens.accent)))
        .child(label);
    match tip {
        Some(tip) => el.tooltip(crate::hover::tip_text(tip)),
        None => el,
    }
    .into_any_element()
}

/// El chip con el encabezado de una pregunta.
fn header_badge(header: String) -> AnyElement {
    let tokens = t();
    if tokens.style == Style::Expressive {
        return Badge::tonal(Tone::Secondary, header).height(px(20.)).into_any_element();
    }
    div()
        .h(px(20.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(px(tokens.r_chip.min(10.)))
        .bg(tokens.accent_soft)
        .text_color(tokens.on_accent_soft)
        .text_size(px(11.5))
        .child(header)
        .into_any_element()
}

/// Una opción de una pregunta: radio, o casilla si admite varias. `trailing` es
/// el campo de «Otro».
fn choice(
    id: SharedString,
    label: String,
    description: Option<String>,
    on: bool,
    multi: bool,
    trailing: Option<AnyElement>,
    autofocus: bool,
    focus: Option<gpui::FocusHandle>,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let tokens = t();
    if tokens.style == Style::Expressive {
        let mut row = if multi { ChoiceRow::checkbox(id, label, on) } else { ChoiceRow::radio(id, label, on) };
        if let Some(description) = description {
            row = row.description(description);
        }
        if let Some(trailing) = trailing {
            row = row.trailing(trailing);
        }
        row = row.autofocus(autofocus);
        return row.on_click(on_click).into_any_element();
    }
    let mark = div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(if multi { 4. } else { 8. }))
        .border_1()
        .border_color(if on { tokens.accent } else { tokens.muted })
        .when(on && multi, |el| el.bg(tokens.accent).child(svg().path("icons/check.svg").size(px(11.)).text_color(tokens.on_accent)))
        .when(on && !multi, |el| el.child(div().size(px(8.)).rounded_full().bg(tokens.accent)));
    div()
        .id(id)
        .px(px(8.))
        .py(px(6.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(tokens.r_ctl))
        .cursor_pointer()
        .hover(|el| el.bg(tokens.hover))
        .on_click(on_click)
        .when_some(focus, |el, handle| el.track_focus(&handle).focus(|style| style.bg(tokens.hover).border_1().border_color(tokens.accent)))
        .child(mark)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.))
                .child(div().text_size(px(13.5)).child(label))
                .when_some(description, |el, text| el.child(div().text_size(px(12.)).opacity(0.7).child(text))),
        )
        .when_some(trailing, |el, trailing| el.child(trailing))
        .into_any_element()
}

/// El armazón de una tarjeta de solicitud. Expressive: tonal terciaria. Formal:
/// con borde y la franja de acento a la izquierda, como la referencia. Glass: con el
/// borde de luz y la sombra de lo que flota.
pub(super) fn shell(id: SharedString, icon: &'static str, title: String, body: Vec<AnyElement>, cx: &gpui::App) -> AnyElement {
    let tokens = t();
    let inner = super::view::r_card() - 1.;
    if tokens.style == Style::Expressive {
        // La forma marca que esto pide tu atención: una galleta terciaria (sobre su propio
        // contenedor, el color lleno para que se vea) con el ícono, y el título enfatizado.
        let scheme = gpui_m3::Theme::of(cx);
        let badge = Shape::new(ShapeName::Cookie9).size(px(32.)).color(scheme.tertiary).child(gpui_m3::Icon::new(icon).size(px(16.)).color(scheme.on_tertiary));
        let title = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(badge)
            .child(div().flex_1().min_w(px(0.)).type_emphasized(type_scale::TITLE_MEDIUM).child(title));
        let card = Card::tonal(Tone::Tertiary).id(id).entrance(true).padding_xy(px(18.), px(16.)).gap(px(10.)).child(title);
        return body.into_iter().fold(card, |card, part| card.child(part)).into_any_element();
    }
    let title = div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(title);
    div()
        .id(id)
        .rounded(px(super::view::r_card()))
        .bg(tokens.attention)
        .text_color(tokens.on_attention)
        .flex()
        .overflow_hidden()
        .map(|el| match tokens.style {
            // La franja es tan ancha como la curva para poder redondearla; el contenido la
            // tapa salvo 3 px (`overflow_hidden` recorta en rectángulo, no con la curva).
            Style::Formal => el.border_1().border_color(tokens.border).child(div().w(px(inner)).flex_none().rounded_l(px(inner)).bg(tokens.accent)),
            Style::Glass => el.border_1().border_color(tokens.highlight.opacity(0.4)).shadow(super::view::float_shadow()),
            Style::Expressive => el,
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .when(tokens.style == Style::Formal, |el| el.ml(px(3. - inner)).rounded_r(px(inner)).bg(tokens.attention))
                .p(px(16.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(title)
                .children(body),
        )
        .into_any_element()
}

impl CodeView {
    /// «Permitir todo»: la conversación `key` deja de preguntar. Solo ella, y sin guardarlo.
    /// La migración la usa para honrar «Sí, mantenerlo» en el chat nuevo.
    pub(super) fn allow_all(&mut self, key: &str, cx: &mut Context<Self>) {
        if !allows_all(key) {
            allows_all_list().push(key.to_string());
        }
        self.fire("setPermissionMode", json!({ "key": key, "mode": "bypassPermissions" }), cx);
        self.allow_pending_acp(key, cx);
        cx.notify();
    }

    /// Un subagente cuyo orquestador decide por él pide salir del modo plan: el padre lo abrió
    /// en plan porque quería el análisis, no cambios, así que el plan es su resultado. Se le
    /// contesta aquí que lo entregue como respuesta final, sin despertar al padre (un turno de
    /// modelo para decir siempre lo mismo).
    pub(super) fn deny_plan_for_orchestrator(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.parent_decides_for(key) {
            return;
        }
        let plans: Vec<String> = self.chats.iter().filter(|c| c.key == key).flat_map(|c| c.permissions.iter()).filter(|p| p.tool == "ExitPlanMode").map(|p| p.request_id.clone()).collect();
        for request in plans {
            self.reply_permission(key, &request, |_| json!({ "behavior": "deny", "message": PLAN_AS_REPLY }), cx);
        }
    }

    /// Un agente ACP no tiene un modo «sin preguntar» que Atic conozca: con «Permitir todo»,
    /// lo que pida se permite solo (una vez cada cosa) mientras dure. Las preguntas y el plan
    /// siguen esperando al usuario.
    ///
    /// Lo mismo para un subagente cuyo orquestador decide por él (Configuración → General):
    /// un agente ACP no tiene el modo que no pregunta, y sin esto se quedaba esperando al
    /// usuario aunque nadie fuera a mirarlo.
    pub(super) fn allow_pending_acp(&mut self, key: &str, cx: &mut Context<Self>) {
        if !allows_all(key) && !self.parent_decides_for(key) {
            return;
        }
        let pending: Vec<String> = self
            .chats
            .iter()
            .filter(|c| c.key == key && c.acp.is_some())
            .flat_map(|c| c.permissions.iter())
            .filter(|p| !matches!(p.tool.as_str(), "AskUserQuestion" | "ExitPlanMode" | super::delegate::MODEL_TOOL | super::quota_gate::QUOTA_TOOL))
            .map(|p| p.request_id.clone())
            .collect();
        for request in pending {
            self.reply_permission(key, &request, |p| json!({ "behavior": "allow", "updatedInput": p.input }), cx);
        }
    }

    /// Termina «Permitir todo» en `key` (o en todas, con `None`): cada conversación vuelve a
    /// su modo, el guardado o, si es un subagente, el de su delegación.
    pub(super) fn end_allow_all(&mut self, key: Option<&str>, cx: &mut Context<Self>) {
        for key in take_allows_all(key) {
            let mode = self.chats.iter().find(|c| c.key == key && c.live && c.acp.is_none()).map(|chat| {
                chat.delegation.as_ref().and_then(|d| d.permission_mode.clone()).unwrap_or_else(|| self.configs.get(chat.workspace).permission_mode)
            });
            if let Some(mode) = mode {
                self.fire("setPermissionMode", json!({ "key": key, "mode": mode }), cx);
            }
        }
        cx.notify();
    }

    /// Responde un permiso con el resultado que arma `result`.
    pub(super) fn reply_permission(&mut self, key: &str, request_id: &str, result: impl FnOnce(&Permission) -> Value, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        let Some(index) = chat.permissions.iter().position(|p| p.request_id == request_id) else {
            return;
        };
        let permission = chat.permissions.remove(index);
        let result = result(&permission);
        self.asks.remove(request_id);
        self.perm_feedback.update(cx, |field, cx| field.set_text("", cx));
        self.plan_feedback.update(cx, |field, cx| field.set_text("", cx));
        // La pregunta de Atic por una carpeta fuera del proyecto no es del agente: la contesta el hub.
        if permission.tool == super::delegate::OUTSIDE_TOOL {
            self.answer_outside(request_id, &result, cx);
        } else if permission.tool == super::delegate::MODEL_TOOL {
            self.answer_model(request_id, &result, cx);
        } else if permission.tool == super::quota_gate::QUOTA_TOOL {
            self.answer_quota(request_id, &result, cx);
        } else {
            self.fire("permission", json!({ "key": key, "requestId": request_id, "result": result }), cx);
        }
        cx.notify();
    }

    /// Una tecla sobre la solicitud `request` (o la primera) de la conversación
    /// visible; devuelve si hizo algo.
    pub(super) fn permission_keypress(&mut self, key: PermKey, at: PermAt, request: Option<&str>, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.active_chat() else {
            return false;
        };
        let Some(permission) = chat.permissions.iter().find(|p| request.is_none_or(|id| p.request_id == id)) else {
            return false;
        };
        let complete = permission.tool != "AskUserQuestion" || self.ask_complete(permission, cx);
        let Some(action) = permission_key(&permission.tool, permission.default_to_no, key, at, complete) else {
            return false;
        };
        let (key, request) = (chat.key.clone(), permission.request_id.clone());
        match action {
            PermAction::Allow => self.reply_permission(&key, &request, |p| json!({ "behavior": "allow", "updatedInput": p.input }), cx),
            PermAction::Deny => {
                let message = self.deny_message(&self.perm_feedback.clone(), DENIED, cx);
                self.reply_permission(&key, &request, |_| json!({ "behavior": "deny", "message": message }), cx)
            }
            PermAction::Submit => self.submit_answers(&key, &request, cx),
            PermAction::Cancel => {
                self.ask_other.retain(|(id, _), _| *id != request);
                self.ask_files.remove(&request);
                self.reply_permission(&key, &request, |_| json!({ "behavior": "deny", "message": DENIED }), cx)
            }
            PermAction::KeepPlanning => {
                let message = self.deny_message(&self.plan_feedback.clone(), "El usuario quiere seguir planificando.", cx);
                self.reply_permission(&key, &request, |_| json!({ "behavior": "deny", "message": message }), cx)
            }
        }
        true
    }

    /// Cada pregunta tiene una opción o un «Otro» con texto.
    fn ask_complete(&self, permission: &Permission, cx: &Context<Self>) -> bool {
        let picks = self.asks.get(&permission.request_id).cloned().unwrap_or_default();
        (0..questions(permission).len()).all(|q| {
            let other_on = picks.other.get(q).copied().unwrap_or(false);
            let other_text = self.ask_other.get(&(permission.request_id.clone(), q)).map(|f| f.read(cx).text().trim().to_string()).unwrap_or_default();
            picks.picks.get(q).is_some_and(|p| !p.is_empty()) || (other_on && !other_text.is_empty())
        })
    }

    /// Enfocar el campo «Otro» de una pregunta lo deja elegido (como en la referencia). Solo al
    /// tomar el foco: con el campo enfocado se puede elegir otra opción con un clic.
    pub(super) fn pick_focused_other(&mut self, window: &gpui::Window, cx: &mut Context<Self>) {
        let focused: HashSet<(String, usize)> =
            self.ask_other.iter().filter(|(_, field)| field.read(cx).is_focused(window)).map(|(slot, _)| slot.clone()).collect();
        let newly = newly_focused(&self.ask_other_focused, &focused);
        self.ask_other_focused = focused;
        for (request, q) in newly {
            self.pick_other(request, q);
        }
    }

    /// Deja elegida «Otra» en la pregunta `q` de `request` (en una de una sola respuesta,
    /// sin las demás opciones).
    fn pick_other(&mut self, request: String, q: usize) {
        let multi = self
            .active_chat()
            .and_then(|c| c.permissions.iter().find(|p| p.request_id == request))
            .and_then(|p| questions(p).get(q).and_then(|question| question.get("multiSelect")).and_then(Value::as_bool))
            .unwrap_or(false);
        let entry = self.asks.entry(request).or_default();
        entry.picks.resize(entry.picks.len().max(q + 1), Vec::new());
        entry.other.resize(entry.other.len().max(q + 1), false);
        if !entry.other[q] {
            entry.other[q] = true;
            if !multi {
                entry.picks[q].clear();
            }
        }
    }

    /// Los campos «Otro…»: Enter envía las respuestas y Esc cancela la pregunta. Escribir deja
    /// elegida «Otra» (si antes se había elegido otra opción con un clic).
    fn ask_field_event(&mut self, request: &str, q: usize, event: &gpui_m3::TextAreaEvent, cx: &mut Context<Self>) {
        match event {
            gpui_m3::TextAreaEvent::Submit(_) => {
                self.permission_keypress(PermKey::Enter, PermAt::Field { empty: false }, Some(request), cx);
            }
            gpui_m3::TextAreaEvent::Cancelled => {
                self.permission_keypress(PermKey::Escape, PermAt::Field { empty: true }, Some(request), cx);
            }
            gpui_m3::TextAreaEvent::Changed(text) => {
                if !text.is_empty() {
                    self.pick_other(request.to_string(), q);
                }
            }
            gpui_m3::TextAreaEvent::Newline | gpui_m3::TextAreaEvent::Paste(_) => {}
        }
        cx.notify();
    }

    fn deny_message(&self, field: &Entity<TextField>, fallback: &str, cx: &Context<Self>) -> String {
        let text = field.read(cx).text().trim().to_string();
        if text.is_empty() { fallback.to_string() } else { text }
    }

    /// El foco de un botón u opción de una tarjeta en Formal y Glass (se crea la primera
    /// vez). Si es la primera vez que se pide, `render` le da el foco en el próximo cuadro
    /// (aquí no hay ventana): el `autofocus` de Expressive.
    fn perm_handle(&self, id: &str, cx: &mut Context<Self>) -> gpui::FocusHandle {
        let handle = self.perm_focus.borrow_mut().entry(id.to_string()).or_insert_with(|| cx.focus_handle()).clone();
        if !self.perm_autofocused.borrow().contains(id) {
            *self.perm_autofocus.borrow_mut() = Some(id.to_string());
        }
        handle
    }

    /// Las tarjetas de las solicitudes pendientes de `chat`, al final del hilo, en
    /// el estilo de ahora (la misma lógica en los tres).
    pub(super) fn permission_cards(&self, chat: &Chat, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap(px(10.));
        // Con la caja de texto enfocada nada se roba el foco: un Espacio o Enter
        // escrito ahí no debe terminar aprobando el permiso.
        // Tampoco con un campo de la tarjeta enfocado: al elegir «Otra» y escribir, la
        // primera opción le quitaba el foco y no se podía escribir.
        let autofocus = !self.composer_focused && !self.perm_typing;
        for (index, permission) in chat.permissions.iter().enumerate() {
            // El campo de respuesta es uno: va en la primera tarjeta.
            let first = index == 0;
            list = list.child(match permission.tool.as_str() {
                "AskUserQuestion" => self.ask_card(&chat.key, permission, first && autofocus, cx),
                "ExitPlanMode" => self.plan_card(&chat.key, permission, first, cx),
                super::quota_gate::QUOTA_TOOL => self.quota_card(&chat.key, permission, first && autofocus, cx),
                _ => self.general_card(&chat.key, permission, first, first && autofocus, cx),
            });
        }
        list
    }

    fn general_card(&self, key: &str, permission: &Permission, first: bool, autofocus: bool, cx: &mut Context<Self>) -> AnyElement {
        let request = permission.request_id.clone();
        let mono = gpui_m3::theme::MONO_FONT_FAMILY;
        let tool = ToolCall::new(String::new(), permission.tool.clone(), (!permission.input.is_null()).then(|| permission.input.clone()));
        let description = permission
            .description
            .clone()
            .or_else(|| (permission.tool == "Bash").then(|| permission.input.get("description").and_then(Value::as_str).map(str::to_string)).flatten())
            // Codex manda el comando mismo como descripción: repetirlo duplicaría el script.
            .filter(|text| permission.input.get("command").and_then(Value::as_str).map(str::trim) != Some(text.trim()));
        let rules = (!permission.suppress_always).then(|| permission.suggestions.as_ref().map(describe_suggestions)).flatten().filter(|r| !r.is_empty());
        let feedback = first.then(|| self.perm_feedback.read(cx).text().trim().to_string()).unwrap_or_default();
        let notes = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .text_size(px(12.))
            .opacity(0.78)
            .when_some(description, |el, text| el.child(text))
            .when_some(permission.decision_reason.clone().filter(|r| Some(r) != permission.description.as_ref()), |el, text| el.child(text))
            .when_some(permission.blocked_path.clone(), |el, path| el.child(tf("pill.code.permissions.path", &[("path", &path)])));

        let allow = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.reply_permission(&key, &request, |p| json!({ "behavior": "allow", "updatedInput": p.input }), cx)
            })
        };
        let always = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.reply_permission(
                    &key,
                    &request,
                    |p| json!({ "behavior": "allow", "updatedInput": p.input, "updatedPermissions": p.suggestions.clone().unwrap_or(json!([])) }),
                    cx,
                )
            })
        };
        let all = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.reply_permission(&key, &request, |p| json!({ "behavior": "allow", "updatedInput": p.input }), cx);
                view.allow_all(&key, cx);
            })
        };
        let deny = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                let message = view.deny_message(&view.perm_feedback.clone(), DENIED, cx);
                view.reply_permission(&key, &request, |_| json!({ "behavior": "deny", "message": message }), cx)
            })
        };
        let id = |name: &str| SharedString::from(format!("perm-{name}-{request}"));
        // «Permitir todo» es del modo de permisos del agente: no decide qué modelos gastan.
        let offers_all = permission.tool != super::delegate::MODEL_TOOL;
        // Con `defaultToNo`, lo destacado es rechazar y Enter no permite.
        let no_first = permission.default_to_no;
        // Formal y Glass: el botón destacado toma el foco como en Expressive.
        let flat = !super::view::expressive();
        let allow_focus = (flat && autofocus && !no_first).then(|| self.perm_handle(&format!("allow-{request}"), cx));
        let deny_focus = (flat && autofocus && no_first).then(|| self.perm_handle(&format!("deny-{request}"), cx));
        let rules_tip = rules.clone().map(SharedString::from);
        let deny_label = if feedback.is_empty() { tr("pill.code.permissions.deny") } else { tr("pill.code.permissions.denyReply") };
        // Expressive: «Permitir ▾», un botón dividido con «Permitir siempre» (con sus reglas) y
        // «Permitir todo» en su menú, y «Rechazar» al lado.
        let actions = if flat {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(action(id("allow"), tr("pill.code.permissions.allow"), if no_first { Weight::Tonal } else { Weight::Filled }, false, autofocus && !no_first, None, allow_focus, allow))
                .when(rules.is_some(), |el| {
                    el.child(action(id("always"), tr("pill.code.permissions.allowAlways"), Weight::Tonal, false, false, rules_tip, None, always))
                })
                .when(offers_all, |el| el.child(action(id("all"), tr("pill.code.permissions.allowAll"), Weight::Tonal, false, false, Some(tr("pill.code.permissions.allowAllTip").into()), None, all)))
                .child(action(id("deny"), deny_label, if no_first { Weight::Filled } else { Weight::Outlined }, false, autofocus && no_first, None, deny_focus, deny))
                .when_some(rules, |el, rules| {
                    // Sobre la tarjeta terciaria, el texto secundario sale de su color de contenido
                    // (`faint` gris quedaba bajo 3:1, sobre todo en oscuro).
                    let ink = if super::view::expressive() { gpui_m3::Theme::of(cx).on_tertiary_container.opacity(0.72) } else { t().muted };
                    // Con poco ancho baja entera a su propia línea (la fila envuelve) en vez de quedar en «Bash(».
                    el.child(div().flex_1().min_w(px(150.)).truncate().font_family(mono).text_size(px(11.)).text_color(ink).child(rules))
                })
        } else {
            let open = self.perm_split.as_deref() == Some(request.as_str());
            let mut menu = Vec::new();
            // En el menú, una línea corta por regla; la completa se ve en la rama plana (su globito).
            if rules.is_some() {
                let short = permission.suggestions.as_ref().map(|s| describe_suggestions_short(s, RULE_MENU_CHARS)).unwrap_or_default();
                menu.push(MenuItem::new(id("always"), tr("pill.code.permissions.allowAlways")).sublabel(short).on_click(always));
            }
            if offers_all {
                menu.push(MenuItem::new(id("all"), tr("pill.code.permissions.allowAll")).sublabel(tr("pill.code.permissions.allowAllTip")).on_click(all));
            }
            let toggle = {
                let request = request.clone();
                cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.perm_split = if view.perm_split.as_deref() == Some(request.as_str()) { None } else { Some(request.clone()) };
                    cx.notify();
                })
            };
            let dismiss = cx.listener(|view, _: &ClickEvent, _, cx| {
                view.perm_split = None;
                cx.notify();
            });
            let allow = SplitButton::new(id("allow"), tr("pill.code.permissions.allow"))
                .variant(if no_first { ButtonVariant::Tonal } else { ButtonVariant::Filled })
                .autofocus(autofocus && !no_first)
                .open(open)
                .menu(menu)
                .menu_width(320.)
                .on_click(allow)
                .on_toggle(toggle)
                .on_dismiss(dismiss);
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(allow)
                .child(action(id("deny"), deny_label, if no_first { Weight::Filled } else { Weight::Outlined }, false, autofocus && no_first, None, None, deny))
        };
        // La vista previa del comando con tope de alto y scroll propio: un script largo no debe
        // mandar los botones fuera de la vista. Un comando corto se ve igual que siempre.
        let scroll = self.scroll_for(id("preview"));
        let preview = div().id(id("preview")).track_scroll(&scroll).max_h(px(PREVIEW_MAX_HEIGHT)).overflow_y_scroll().child(super::view::tool_input(&tool));
        let preview = div().relative().child(preview).child(gpui_m3::Scrollbar::new(id("preview-bar"), scroll));
        let mut body = vec![preview.into_any_element(), notes.into_any_element()];
        if first {
            body.push(self.perm_feedback.clone().into_any_element());
        }
        body.push(actions.into_any_element());
        let subagent = self.chats.iter().any(|c| c.key == key && c.delegation.is_some());
        if first && subagent && !self.configs.orchestrator_decides && !self.subagent_hint_closed {
            body.push(self.subagent_hint(&request, cx));
        }
        let agent = self.chats.iter().find(|c| c.key == key).map_or("Claude", |c| c.agent_name());
        shell(id("card"), "shield", title_for(permission, agent), body, cx)
    }

    /// Bajo los botones de un permiso de subagente, mientras «El orquestador decide» siga
    /// apagado: cuenta que existe y lo enciende. El permiso a la vista lo contestas tú igual.
    fn subagent_hint(&self, request: &str, cx: &mut Context<Self>) -> AnyElement {
        let scheme = gpui_m3::Theme::of(cx);
        let id = |name: &str| SharedString::from(format!("perm-hint-{name}-{request}"));
        let enable = cx.listener(|view, _: &ClickEvent, _, cx| {
            view.set_orchestrator_decides(true, cx);
            view.show_toast(tr("pill.code.permissions.subagentHintDone"), cx);
        });
        let settings = cx.listener(|view, _: &ClickEvent, _, cx| view.open_settings_at("general", None, cx));
        let close = cx.listener(|view, _: &ClickEvent, _, cx| {
            view.subagent_hint_closed = true;
            cx.notify();
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .child(div().flex_1().min_w(px(180.)).type_style(type_scale::BODY_SMALL).text_color(scheme.on_surface_variant).child(tr("pill.code.permissions.subagentHint")))
            .child(Button::new(id("enable"), tr("pill.code.permissions.subagentHintEnable")).size(ButtonSize::Small).text().on_click(enable))
            .child(Button::new(id("settings"), tr("pill.code.permissions.subagentHintSettings")).size(ButtonSize::Small).text().on_click(settings))
            .child(IconButton::new(id("close"), "x").size(px(28.)).tooltip(tr("pill.code.permissions.subagentHintClose")).on_click(close))
            .into_any_element()
    }

    fn plan_card(&self, key: &str, permission: &Permission, first: bool, cx: &mut Context<Self>) -> AnyElement {
        let request = permission.request_id.clone();
        let plan = permission.input.get("plan").and_then(Value::as_str).unwrap_or_default().to_string();
        let plan_md = super::view::markdown(&format!("plan-{request}"), &plan, self.path_lookup(false), cx);
        let accept = |mode: &'static str| {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.reply_permission(&key, &request, |p| json!({ "behavior": "allow", "updatedInput": p.input }), cx);
                view.set_config(|c| c.permission_mode = mode.into(), cx);
            })
        };
        let keep = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                let message = view.deny_message(&view.plan_feedback.clone(), "El usuario quiere seguir planificando.", cx);
                view.reply_permission(&key, &request, |_| json!({ "behavior": "deny", "message": message }), cx)
            })
        };
        let copy = {
            let plan = plan.clone();
            cx.listener(move |view, _: &ClickEvent, _, cx| view.copy_plan(&plan, cx))
        };
        let save = {
            let plan = plan.clone();
            cx.listener(move |view, _: &ClickEvent, _, cx| view.save_plan(plan.clone(), cx))
        };
        let id = |name: &str| SharedString::from(format!("plan-{name}-{request}"));
        let scroll = self.scroll_for(id("body"));
        let body = div()
            .id(id("body"))
            .track_scroll(&scroll)
            .max_h(px(380.))
            .overflow_y_scroll()
            .px(px(12.))
            .py(px(10.))
            .rounded(px(super::view::r_card().min(16.)))
            .bg(t().editor)
            .text_color(t().text)
            .child(plan_md);
        let body = div().relative().child(body).child(gpui_m3::Scrollbar::new(id("bar"), scroll));
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .child(action(id("edits"), tr("pill.code.permissions.planEdits"), Weight::Filled, false, false, None, None, accept("acceptEdits")))
            .child(action(id("review"), tr("pill.code.permissions.planReview"), Weight::Tonal, false, false, None, None, accept("default")))
            .child(action(id("keep"), tr("pill.code.permissions.planKeep"), Weight::Outlined, false, false, None, None, keep))
            .child(action(id("copy"), tr("pill.code.permissions.planCopy"), Weight::Outlined, false, false, None, None, copy))
            .child(action(id("save"), tr("pill.code.permissions.planSave"), Weight::Outlined, false, false, None, None, save));
        let mut parts = vec![body.into_any_element()];
        if first {
            parts.push(self.plan_feedback.clone().into_any_element());
        }
        parts.push(actions.into_any_element());
        shell(id("card"), "layers", tr("pill.code.permissions.planTitle").into(), parts, cx)
    }

    /// Copia el plan (Markdown) al portapapeles.
    pub(super) fn copy_plan(&mut self, plan: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(plan.to_string()));
        self.show_toast(tr("pill.code.permissions.planCopied"), cx);
    }

    /// Copia el prompt «Trabajar sin pedir permisos» al portapapeles: el usuario lo pega en
    /// SU agente (Claude, Codex, OpenCode, Antigravity…) para que su cliente configure su
    /// propio modo autónomo y deje de pedirle permisos.
    pub(super) fn copy_autonomy_prompt(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(crate::agent_prompts::autonomy_text()));
        self.show_toast(tr("pill.code.permissions.autonomyCopied"), cx);
    }

    /// Guarda el plan como `.md`: pregunta dónde, empezando en la carpeta de la conversación.
    pub(super) fn save_plan(&mut self, plan: String, cx: &mut Context<Self>) {
        let dir = self.active_chat().map(|chat| chat.cwd.clone()).or_else(|| self.workspaces.active().and_then(|w| w.main().cloned())).unwrap_or_default();
        let picked = cx.prompt_for_new_path(&dir, Some(&plan_file_name(&plan)));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let result = std::fs::write(&path, plan);
            let _ = this.update(cx, |view, cx| match result {
                Ok(()) => view.show_toast(tr("pill.code.permissions.planSaved"), cx),
                Err(error) => view.show_toast(crate::i18n::tf("pill.code.permissions.planSaveFailed", &[("error", &error)]), cx),
            });
        })
        .detach();
    }

    fn ask_card(&self, key: &str, permission: &Permission, autofocus: bool, cx: &mut Context<Self>) -> AnyElement {
        let request = permission.request_id.clone();
        let picks = self.asks.get(&request).cloned().unwrap_or_default();
        let list = questions(permission);
        let mut complete = true;
        let mut body = div().flex().flex_col().gap(px(10.));
        for (q, question) in list.iter().enumerate() {
            let multi = question.get("multiSelect").and_then(Value::as_bool).unwrap_or(false);
            let header = question.get("header").and_then(Value::as_str).unwrap_or_default().to_string();
            let text = question.get("question").and_then(Value::as_str).unwrap_or_default().to_string();
            let chosen = picks.picks.get(q).cloned().unwrap_or_default();
            let other_on = picks.other.get(q).copied().unwrap_or(false);
            let other_text = self.ask_other.get(&(request.clone(), q)).map(|f| f.read(cx).text().trim().to_string()).unwrap_or_default();
            if chosen.is_empty() && !(other_on && !other_text.is_empty()) {
                complete = false;
            }
            let mut block = div().flex().flex_col().gap(px(4.)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mb(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!header.is_empty(), |el| el.child(div().flex_none().child(header_badge(header))))
                    .child(div().flex_1().min_w(px(0.)).child(text)),
            );
            for (o, (label, description)) in options(question).into_iter().enumerate() {
                let on = chosen.contains(&o);
                let row_id = SharedString::from(format!("ask-{request}-{q}-{o}"));
                let autofocus = autofocus && q == 0 && o == 0;
                let focus = (autofocus && !super::view::expressive()).then(|| self.perm_handle(&format!("ask-{request}"), cx));
                let request = request.clone();
                block = block.child(choice(
                    row_id,
                    label,
                    description,
                    on,
                    multi,
                    None,
                    autofocus,
                    focus,
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        let entry = view.asks.entry(request.clone()).or_default();
                        entry.picks.resize(entry.picks.len().max(q + 1), Vec::new());
                        entry.other.resize(entry.other.len().max(q + 1), false);
                        let picked = &mut entry.picks[q];
                        if multi {
                            match picked.iter().position(|p| *p == o) {
                                Some(at) => {
                                    picked.remove(at);
                                }
                                None => picked.push(o),
                            }
                        } else {
                            *picked = vec![o];
                            entry.other[q] = false;
                        }
                        cx.notify();
                    }),
                ));
            }
            if let Some(field) = self.ask_other.get(&(request.clone(), q)) {
                let row_id = SharedString::from(format!("ask-{request}-{q}-other"));
                let request = request.clone();
                // En Expressive la fila elegida se pinta con el primario: un campo dentro de
                // ella escribiría en un color que no se ve, y la fila le quitaría el foco. El
                // campo va debajo, sobre su superficie, y aparece al elegir «Otra».
                let below = super::view::expressive();
                let focus_field = field.clone();
                block = block.child(choice(
                    row_id,
                    tr("pill.code.permissions.other").into(),
                    None,
                    other_on,
                    multi,
                    (!below).then(|| div().flex_1().child(field.clone()).into_any_element()),
                    false,
                    None,
                    cx.listener(move |view, _: &ClickEvent, window, cx| {
                        let entry = view.asks.entry(request.clone()).or_default();
                        entry.picks.resize(entry.picks.len().max(q + 1), Vec::new());
                        entry.other.resize(entry.other.len().max(q + 1), false);
                        entry.other[q] = !entry.other[q] || !multi;
                        if !multi {
                            entry.picks[q].clear();
                        }
                        // El clic deja el foco en la fila: se pasa al campo para escribir de una.
                        if entry.other[q] {
                            focus_field.update(cx, |field, cx| field.focus(window, cx));
                        }
                        cx.notify();
                    }),
                ));
                if below && other_on {
                    let scheme = gpui_m3::Theme::of(cx).clone();
                    block = block.child(
                        div()
                            .ml(px(38.))
                            .px(px(14.))
                            .py(px(9.))
                            .rounded(px(16.))
                            .bg(scheme.surface)
                            .border_1()
                            .border_color(scheme.primary)
                            .text_color(scheme.on_surface)
                            .child(field.clone()),
                    );
                }
            }
            body = body.child(block);
        }
        // Archivos para acompañar la respuesta: el agente recibe sus rutas junto con ella.
        let mut files_row = div().flex().flex_wrap().items_center().gap(px(6.)).child(action(
            SharedString::from(format!("ask-attach-{request}")),
            tr("pill.code.permissions.attachFiles"),
            Weight::Outlined,
            false,
            false,
            None,
            None,
            {
                let request = request.clone();
                cx.listener(move |view, _: &ClickEvent, _, cx| view.pick_answer_files(&request, cx))
            },
        ));
        for (n, path) in self.ask_files.get(&request).into_iter().flatten().enumerate() {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
            let request = request.clone();
            files_row = files_row.child(file_chip(SharedString::from(format!("ask-file-{request}-{n}")), name, cx.listener(move |view, _: &ClickEvent, _, cx| view.drop_answer_file(&request, n, cx))));
        }
        body = body.child(files_row);
        let submit = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| view.submit_answers(&key, &request, cx))
        };
        let cancel = {
            let (key, request) = (key.to_string(), request.clone());
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.ask_files.remove(&request);
                view.reply_permission(&key, &request, |_| json!({ "behavior": "deny", "message": DENIED }), cx)
            })
        };
        let id = |name: &str| SharedString::from(format!("ask-{name}-{request}"));
        let agent = self.chats.iter().find(|c| c.key == key).map_or("Claude", |c| c.agent_name());
        let title = permission.title.clone().unwrap_or_else(|| tf("pill.code.permissions.askTitle", &[("agent", &agent)]));
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .child(action(id("send"), tr("pill.code.permissions.sendAnswers"), Weight::Filled, !complete, false, None, None, submit))
            .child(action(id("cancel"), tr("pill.settings.cancel"), Weight::Outlined, false, false, None, None, cancel));
        shell(id("card"), "chat", title, vec![body.into_any_element(), actions.into_any_element()], cx)
    }

    /// Elige archivos del disco para adjuntarlos a la respuesta de `request`.
    fn pick_answer_files(&mut self, request: &str, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(tr("pill.code.permissions.attachFiles").into()) });
        let request = request.to_string();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let files = view.ask_files.entry(request).or_default();
                for path in paths {
                    if !files.contains(&path) {
                        files.push(path);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Quita el archivo `index` de los adjuntos de la respuesta de `request`.
    fn drop_answer_file(&mut self, request: &str, index: usize, cx: &mut Context<Self>) {
        if let Some(files) = self.ask_files.get_mut(request) {
            if index < files.len() {
                files.remove(index);
            }
        }
        cx.notify();
    }

    /// Manda las respuestas de AskUserQuestion: `answers` con «a, b, texto de Otro» por pregunta.
    fn submit_answers(&mut self, key: &str, request: &str, cx: &mut Context<Self>) {
        let Some(permission) = self.chats.iter().find(|c| c.key == key).and_then(|c| c.permissions.iter().find(|p| p.request_id == request)) else {
            return;
        };
        let picks = self.asks.get(request).cloned().unwrap_or_default();
        let mut answers = serde_json::Map::new();
        for (q, question) in questions(permission).iter().enumerate() {
            let labels: Vec<String> = options(question).into_iter().map(|(label, _)| label).collect();
            let mut chosen: Vec<String> = picks.picks.get(q).into_iter().flatten().filter_map(|o| labels.get(*o).cloned()).collect();
            if picks.other.get(q).copied().unwrap_or(false) {
                if let Some(field) = self.ask_other.get(&(request.to_string(), q)) {
                    let text = field.read(cx).text().trim().to_string();
                    if !text.is_empty() {
                        chosen.push(text);
                    }
                }
            }
            let text = question.get("question").and_then(Value::as_str).unwrap_or_default().to_string();
            answers.insert(text, json!(chosen.join(", ")));
        }
        // Los archivos adjuntos van con la primera respuesta, como una lista de rutas.
        let files = self.ask_files.remove(request).unwrap_or_default();
        if !files.is_empty() {
            let list = files.iter().map(|path| format!("- {}", path.display())).collect::<Vec<_>>().join("\n");
            let note = format!("{}\n{list}", tr("pill.code.permissions.attachedFiles"));
            if let Some((_, first)) = answers.iter_mut().next() {
                let base = first.as_str().unwrap_or_default().to_string();
                *first = json!(if base.is_empty() { note } else { format!("{base}\n\n{note}") });
            }
        }
        let answers = Value::Object(answers);
        self.ask_other.retain(|(id, _), _| id != request);
        self.reply_permission(
            key,
            request,
            move |p| {
                let mut input = p.input.clone();
                input["answers"] = answers;
                json!({ "behavior": "allow", "updatedInput": input })
            },
            cx,
        );
    }

    /// Al llegar una pregunta se crean sus campos «Otro…».
    pub(super) fn prepare_permission(&mut self, key: &str, cx: &mut Context<Self>) {
        // Un revisor es de solo lectura: ni «Permitir todo» ni el orquestador lo cambian.
        if self.deny_review_permissions(key, cx) {
            return;
        }
        self.allow_pending_acp(key, cx);
        self.deny_plan_for_orchestrator(key, cx);
        let pending: Vec<(String, usize)> = self
            .chats
            .iter()
            .filter(|c| c.key == key)
            .flat_map(|c| c.permissions.iter())
            .filter(|p| p.tool == "AskUserQuestion")
            .flat_map(|p| (0..questions(p).len()).map(move |q| (p.request_id.clone(), q)))
            .collect();
        for slot in pending {
            if self.ask_other.contains_key(&slot) {
                continue;
            }
            // Un área que crece con lo escrito (hasta un tope, con scroll): una respuesta larga
            // con el campo de una línea se salía del borde y no se veía.
            let field = cx.new(|cx| gpui_m3::TextArea::new(cx).min_rows(1).max_height(px(160.)).placeholder(tr("pill.code.permissions.otherPlaceholder")));
            let (request, q) = slot.clone();
            cx.subscribe(&field, move |view, _, event: &gpui_m3::TextAreaEvent, cx| view.ask_field_event(&request, q, event, cx)).detach();
            self.ask_other.insert(slot, field);
        }
    }
}

/// Los campos que tienen el foco ahora y no lo tenían en el cuadro anterior.
fn newly_focused(before: &HashSet<(String, usize)>, now: &HashSet<(String, usize)>) -> Vec<(String, usize)> {
    now.difference(before).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_reglas_del_menu_son_de_una_linea_corta() {
        let script = format!("$ErrorActionPreference = 'Stop'\n\n{}\nWrite-Host listo", "Get-ChildItem -Recurse -Force C:\\Users\\alguien\\proyecto | Where-Object { $_.Length -gt 1 }");
        let suggestions = json!([{ "rules": [{ "toolName": "Bash", "ruleContent": script }, { "toolName": "Bash", "ruleContent": "cargo test:*" }] }]);
        let short = describe_suggestions_short(&suggestions, 20);
        assert_eq!(short, "Bash($ErrorActionPreferen…), Bash(cargo test:*)");
        assert!(!short.contains('\n'));
        // Varias líneas con la primera corta: queda la primera, con «…».
        assert_eq!(shorten_rule_content("\n  cd app \nls", 60), "cd app…");
        // Una línea corta queda intacta.
        assert_eq!(shorten_rule_content("cargo test:*", 60), "cargo test:*");
        // El largo cuenta caracteres, no bytes.
        assert_eq!(shorten_rule_content("ñññññ", 3), "ñññ…");
        // La regla completa sigue disponible para el globito.
        assert!(describe_suggestions(&suggestions).contains("Write-Host listo"));
    }

    #[test]
    fn otra_se_elige_solo_al_tomar_el_foco() {
        let slot = ("r".to_string(), 0);
        let none = HashSet::new();
        let focused: HashSet<_> = [slot.clone()].into();
        // Recién enfocado: se elige «Otra».
        assert_eq!(newly_focused(&none, &focused), vec![slot]);
        // Sigue enfocado en el cuadro siguiente: no vuelve a elegirla (se pudo cambiar de opción).
        assert!(newly_focused(&focused, &focused).is_empty());
    }

    #[test]
    fn permitir_todo_es_de_una_conversacion_y_se_termina() {
        allows_all_list().extend(["prueba-p1".to_string(), "prueba-p2".to_string()]);
        assert!(allows_all("prueba-p1") && allows_all("prueba-p2"));
        assert!(!allows_all("prueba-p3"));
        // Terminarlo en una no toca a la otra.
        assert_eq!(take_allows_all(Some("prueba-p1")), vec!["prueba-p1".to_string()]);
        assert!(!allows_all("prueba-p1") && allows_all("prueba-p2"));
        assert!(take_allows_all(Some("prueba-p1")).is_empty());
        // Y en todas (al cambiar el modo guardado).
        assert!(take_allows_all(None).contains(&"prueba-p2".to_string()));
        assert!(!allows_all("prueba-p2"));
    }

    fn pedido(tool: &str, input: Value) -> Permission {
        Permission {
            request_id: "r1".into(),
            tool: tool.into(),
            input,
            title: None,
            description: None,
            decision_reason: None,
            display_name: None,
            blocked_path: None,
            suppress_always: false,
            suggestions: None,
            tool_use_id: None,
            default_to_no: false,
        }
    }

    #[test]
    fn el_celular_recibe_el_plan_las_preguntas_y_el_comando() {
        let plan = phone_ask(&pedido("ExitPlanMode", json!({ "plan": "1. Leer\n2. Cambiar" })));
        assert_eq!((plan.tool.as_str(), plan.detail.as_deref(), plan.can_always), ("ExitPlanMode", Some("1. Leer\n2. Cambiar"), true));
        let ask = phone_ask(&pedido(
            "AskUserQuestion",
            json!({ "questions": [{ "question": "¿Qué BD?", "header": "BD", "multiSelect": true, "options": [{ "label": "Postgres", "description": "La de siempre" }, { "label": "SQLite" }] }] }),
        ));
        assert_eq!(ask.questions.len(), 1);
        let q = &ask.questions[0];
        assert_eq!((q.question.as_str(), q.header.as_str(), q.multi_select, q.options.len()), ("¿Qué BD?", "BD", true, 2));
        assert_eq!((q.options[0].description.as_str(), q.options[1].description.as_str()), ("La de siempre", ""));
        let bash = phone_ask(&pedido("Bash", json!({ "command": "cargo test", "description": "Probar" })));
        assert_eq!((bash.detail.as_deref(), bash.can_always, bash.questions.is_empty()), (Some("cargo test"), false, true));
        // Un plan enorme se corta en un borde de carácter.
        let long = phone_ask(&pedido("ExitPlanMode", json!({ "plan": "ñ".repeat(PHONE_DETAIL_MAX) })));
        assert!(long.detail.unwrap().len() <= PHONE_DETAIL_MAX + "…".len());
    }

    #[test]
    fn lo_que_contesta_el_celular() {
        use atic_sync::Decision;
        let plan = pedido("ExitPlanMode", json!({ "plan": "x" }));
        assert_eq!(phone_decision(&plan, Decision::Allow).map(|(r, m)| (r["behavior"].clone(), m)), Some((json!("allow"), Some("default"))));
        assert_eq!(phone_decision(&plan, Decision::AllowAlways).map(|(_, m)| m), Some(Some("acceptEdits")));
        assert_eq!(phone_decision(&plan, Decision::Deny).map(|(r, _)| r["message"].clone()), Some(json!(KEEP_PLANNING)));
        let bash = pedido("Bash", json!({ "command": "ls" }));
        assert_eq!(phone_decision(&bash, Decision::Allow).map(|(r, m)| (r["updatedInput"]["command"].clone(), m)), Some((json!("ls"), None)));
        assert_eq!(phone_decision(&bash, Decision::Deny).map(|(r, _)| r["behavior"].clone()), Some(json!("deny")));
        // Una pregunta no se aprueba sin respuestas.
        let ask = pedido("AskUserQuestion", json!({ "questions": [{ "question": "¿Qué BD?", "options": [] }, { "question": "¿Tests?", "options": [] }] }));
        assert_eq!(phone_decision(&ask, Decision::Allow), None);
        let answered = phone_answers(&ask, &["Postgres, SQLite".into()]);
        assert_eq!(answered["updatedInput"]["answers"], json!({ "¿Qué BD?": "Postgres, SQLite", "¿Tests?": "" }));
        assert_eq!(answered["behavior"], json!("allow"));
    }

    #[test]
    fn el_teclado_de_un_permiso() {
        let key = |no: bool, key, at| permission_key("Bash", no, key, at, true);
        assert_eq!(key(false, PermKey::Enter, PermAt::Composer), Some(PermAction::Allow));
        // Si Claude Code sugiere rechazar, Enter no permite.
        assert_eq!(key(true, PermKey::Enter, PermAt::Composer), None);
        assert_eq!(key(false, PermKey::Escape, PermAt::Composer), Some(PermAction::Deny));
        assert_eq!(key(true, PermKey::Escape, PermAt::Field { empty: true }), Some(PermAction::Deny));
        // En el campo, Enter rechaza con el texto; vacío no hace nada.
        assert_eq!(key(false, PermKey::Enter, PermAt::Field { empty: false }), Some(PermAction::Deny));
        assert_eq!(key(false, PermKey::Enter, PermAt::Field { empty: true }), None);
    }

    #[test]
    fn el_teclado_de_una_pregunta_y_del_plan() {
        let ask = |key, at, complete| permission_key("AskUserQuestion", false, key, at, complete);
        assert_eq!(ask(PermKey::Escape, PermAt::Composer, false), Some(PermAction::Cancel));
        assert_eq!(ask(PermKey::Enter, PermAt::Composer, true), None);
        assert_eq!(ask(PermKey::CtrlEnter, PermAt::Composer, true), Some(PermAction::Submit));
        assert_eq!(ask(PermKey::CtrlEnter, PermAt::Composer, false), None);
        assert_eq!(ask(PermKey::Enter, PermAt::Field { empty: false }, true), Some(PermAction::Submit));
        let plan = |key, at| permission_key("ExitPlanMode", false, key, at, true);
        assert_eq!(plan(PermKey::Escape, PermAt::Composer), Some(PermAction::KeepPlanning));
        assert_eq!(plan(PermKey::Enter, PermAt::Composer), None);
        assert_eq!(plan(PermKey::Enter, PermAt::Field { empty: false }), Some(PermAction::KeepPlanning));
        assert_eq!(plan(PermKey::Enter, PermAt::Field { empty: true }), None);
    }
}

/// El nombre con que se propone guardar un plan: `plan-<título>.md`, con el título de su
/// primer encabezado (o su primera línea) en minúsculas y con guiones.
pub(super) fn plan_file_name(plan: &str) -> String {
    let title = plan.lines().map(|line| line.trim().trim_start_matches('#').trim()).find(|line| !line.is_empty()).unwrap_or_default();
    let mut slug = String::new();
    for ch in title.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.chars().count() >= 50 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "plan.md".to_string()
    } else {
        format!("plan-{slug}.md")
    }
}

#[cfg(test)]
mod plan_name_tests {
    use super::plan_file_name;

    #[test]
    fn el_nombre_sale_del_primer_encabezado() {
        assert_eq!(plan_file_name("\n# Agrupar herramientas!\n\n- paso"), "plan-agrupar-herramientas.md");
        assert_eq!(plan_file_name("Sin encabezado, solo texto"), "plan-sin-encabezado-solo-texto.md");
        assert_eq!(plan_file_name("  \n"), "plan.md");
        assert_eq!(plan_file_name("###  ¿¡!?"), "plan.md");
    }

    #[test]
    fn el_nombre_no_pasa_de_unos_50_caracteres() {
        let name = plan_file_name(&format!("# {}", "palabra ".repeat(30)));
        assert!(name.chars().count() <= "plan-.md".len() + 50);
    }
}

// --- Autonomía: copia de seguridad para «Deshacer» -------------------------------------

/// La copia de seguridad de un archivo ajeno antes de que Atic lo escriba («Deshacer» la
/// restaura). Pura y en memoria: guarda el texto que había (`None` si el archivo no
/// existía). Atic solo escribe archivos ajenos con confirmación explícita y mostrando qué
/// archivo y qué cambio (ver `docs/PERMISOS_AUTONOMOS.md`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileBackup {
    previous: Option<String>,
}

impl FileBackup {
    /// La copia de lo que había antes de escribir (`None` si no existía).
    pub fn take(previous: Option<String>) -> Self {
        Self { previous }
    }

    /// Lo que hay que escribir para deshacer: `Some(texto)` restaura lo que había y `None`
    /// borra lo que se creó.
    pub fn restore(&self) -> Option<String> {
        self.previous.clone()
    }
}

#[cfg(test)]
mod autonomy_backup_tests {
    use super::FileBackup;
    use super::super::config::AutonomyLevel;

    #[test]
    fn la_copia_de_seguridad_se_restaura() {
        assert_eq!(FileBackup::take(Some("antes".into())).restore(), Some("antes".to_string()));
        assert_eq!(FileBackup::take(None).restore(), None);
        assert_eq!(FileBackup::default().restore(), None);
    }

    #[test]
    fn el_nivel_autonomo_es_solo_bypass() {
        assert!(AutonomyLevel::of_mode("bypassPermissions").is_autonomous());
        assert!(!AutonomyLevel::of_mode("default").is_autonomous());
        assert!(!AutonomyLevel::of_mode("acceptEdits").is_autonomous());
        assert!(!AutonomyLevel::of_mode("plan").is_autonomous());
    }
}
