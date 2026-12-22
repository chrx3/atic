//! Codex en el chat, por `codex app-server`: su propio protocolo JSON-RPC por stdio
//! (hilos, turnos e ítems en vez de las sesiones de ACP). Lo que avisa se traduce a
//! las actualizaciones de ACP (`agent_message_chunk`, `tool_call`, `plan`…) y pasa por
//! el mismo `Translator`, así el chat lo dibuja igual que a los demás agentes.
//!
//! El modelo y el razonamiento se eligen con las mismas opciones que manda un agente
//! ACP (`configOptions`), armadas con `model/list`; los modos son los de la CLI de
//! Codex (solo lectura, automático, acceso total). Sin uno elegido, vale el de
//! `~/.codex/config.toml`. Codex los recibe en cada turno.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use atic_core::MutexExt;
use serde_json::{json, Value};

use super::{effort_name, Asked, Reply, Session, Translator};
use crate::i18n::{t as tr, tf};

/// Los modos de Codex, como en su CLI: (id, clave del nombre, clave de la explicación). Los dos primeros
/// corren los comandos en el sandbox de Codex (en Windows hay que prepararlo).
const MODES: [(&str, &str, &str); 3] = [
    ("read-only", "pill.code.acpCodex.modeReadOnly", "pill.code.acpCodex.modeReadOnlyHint"),
    ("workspace-write", "pill.code.acpCodex.modeAuto", "pill.code.acpCodex.modeAutoHint"),
    ("full-access", "pill.code.acpCodex.modeFull", "pill.code.acpCodex.modeFullHint"),
];

/// El modo que corresponde a lo que Codex dice que usa (su `config.toml`, si no se
/// pidió otro): el sandbox y la política de aprobación de `thread/start`.
fn mode_of(opened: &Value) -> &'static str {
    match opened.pointer("/sandbox/type").and_then(Value::as_str) {
        Some("readOnly") => "read-only",
        Some("dangerFullAccess") | Some("externalSandbox") => "full-access",
        _ => "workspace-write",
    }
}

/// Lo que devuelve el sandbox de Windows de Codex cuando no está preparado.
fn sandbox_broken(output: &str) -> bool {
    output.contains("Failed to create unified exec process") || output.contains("setup refresh had errors")
}

/// Lo que la sesión de Codex recuerda entre mensajes.
#[derive(Default)]
pub(super) struct State {
    /// Los modelos de `model/list`, para armar las opciones.
    models: Vec<Value>,
    /// El turno en curso (para detenerlo).
    turn: Option<String>,
    /// Codex aceptó un turno (`turn/start`) y todavía no avisa que terminó.
    turn_open: bool,
    /// El modo con que Codex trabaja ahora (si el usuario cambia otro, va en el turno).
    mode_applied: String,
    /// Los ítems cuyo texto llegó por trozos: al completarse no se repite.
    streamed: HashSet<String>,
    /// Los tokens de salida del hilo, ahora y al empezar el turno.
    output_total: u64,
    output_at_start: u64,
}

/// Qué hacer con un aviso de Codex.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// Una actualización con la forma de ACP para el `Translator`.
    Update(Value),
    /// Cierra el mensaje en curso (el siguiente texto va en una burbuja nueva).
    Finish,
    /// Fin del turno: la respuesta de `session/prompt` de ACP o un error.
    EndTurn(Value, Option<String>),
}

/// Va a salir un `turn/start`: no queda nada del turno anterior, aunque Codex nunca haya
/// avisado que terminó.
fn turn_starting(state: &mut State) {
    state.turn = None;
    state.turn_open = false;
    state.streamed.clear();
    state.output_at_start = state.output_total;
}

/// Codex aceptó el turno: su id sirve para detenerlo.
fn turn_accepted(state: &mut State, result: &Value) {
    state.turn = result.pointer("/turn/id").and_then(Value::as_str).map(str::to_string);
    state.turn_open = true;
}

/// El turno ya no va a terminar con su aviso (Codex lo rechazó o su proceso se fue).
/// Devuelve si había uno aceptado.
fn turn_lost(state: &mut State) -> bool {
    state.turn = None;
    state.streamed.clear();
    std::mem::take(&mut state.turn_open)
}

/// Los avisos de `codex app-server` que Atic conoce: los que traduce (`notification`) y
/// los que deja pasar a sabiendas. Del resto se avisa en el log: si Codex renombra
/// `turn/completed`, el chat se queda trabajando y esa es la pista.
fn known_notification(method: &str) -> bool {
    // Los avisos del protocolo anterior, que Codex repite junto a los nuevos.
    method.starts_with("codex/event/")
        || matches!(
            method,
            "item/agentMessage/delta"
                | "item/reasoning/summaryTextDelta"
                | "item/reasoning/textDelta"
                | "item/started"
                | "item/completed"
                | "turn/plan/updated"
                | "thread/tokenUsage/updated"
                | "turn/completed"
                | "turn/started"
                | "turn/diff/updated"
                | "thread/started"
                | "thread/status/changed"
                | "thread/name/updated"
                | "thread/compacted"
                | "item/commandExecution/outputDelta"
                | "item/commandExecution/terminalInteraction"
                | "item/fileChange/outputDelta"
                | "item/mcpToolCall/progress"
                | "item/reasoning/summaryPartAdded"
                | "item/plan/delta"
                | "account/updated"
                | "account/rateLimits/updated"
                | "account/login/completed"
                | "mcpServer/startupStatus/updated"
                | "mcpServer/oauthLogin/completed"
                | "skills/changed"
                | "app/list/updated"
                | "serverRequest/resolved"
                | "model/rerouted"
                | "configWarning"
                | "deprecationNotice"
                | "windows/worldWritableWarning"
                | "windowsSandbox/setupCompleted"
                | "sessionConfigured"
                | "error"
        )
}

fn approval_policy(mode: &str) -> &'static str {
    if mode == "full-access" { "never" } else { "on-request" }
}

fn sandbox_mode(mode: &str) -> &'static str {
    match mode {
        "read-only" => "read-only",
        "full-access" => "danger-full-access",
        _ => "workspace-write",
    }
}

fn sandbox_policy(mode: &str) -> Value {
    match mode {
        "read-only" => json!({ "type": "readOnly" }),
        "full-access" => json!({ "type": "dangerFullAccess" }),
        _ => json!({ "type": "workspaceWrite" }),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// Los modos con la forma de `modes` de ACP.
fn modes(current: &str) -> Value {
    let available: Vec<Value> = MODES.iter().map(|(id, name, description)| json!({ "id": id, "name": tr(*name), "description": tr(*description) })).collect();
    json!({ "availableModes": available, "currentModeId": current })
}

/// El modelo y el razonamiento como `configOptions` de ACP. El razonamiento ofrece lo
/// que admite el modelo elegido; si el actual no está, el del modelo.
pub(super) fn config(models: &[Value], model: &str, effort: &str) -> Value {
    let mut choices: Vec<Value> = models
        .iter()
        .filter(|m| !m.get("hidden").and_then(Value::as_bool).unwrap_or(false))
        .map(|m| json!({ "value": text(m, "id"), "name": text(m, "displayName"), "description": text(m, "description") }))
        .collect();
    let entry = models.iter().find(|m| text(m, "id") == model || text(m, "model") == model);
    if entry.is_none() && !model.is_empty() {
        choices.insert(0, json!({ "value": model, "name": model, "description": "" }));
    }
    let efforts: Vec<Value> = entry
        .and_then(|m| m.get("supportedReasoningEfforts"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|e| {
            let id = text(e, "reasoningEffort");
            json!({ "value": id, "name": effort_name(id), "description": text(e, "description") })
        })
        .collect();
    let supported = |id: &str| efforts.iter().any(|e| text(e, "value") == id);
    let effort = if supported(effort) {
        effort.to_string()
    } else {
        entry.map(|m| text(m, "defaultReasoningEffort").to_string()).filter(|e| supported(e)).unwrap_or_default()
    };
    let mut options = vec![json!({ "id": "model", "name": "Modelo", "category": "model", "type": "select", "currentValue": model, "options": choices })];
    if !efforts.is_empty() {
        options.push(json!({ "id": "effort", "name": "Razonamiento", "category": "thought_level", "type": "select", "currentValue": effort, "options": efforts }));
    }
    Value::Array(options)
}

/// El `input` de un mensaje para Codex (texto e imágenes del usuario, estas como
/// URL de datos): igual para `turn/start` y para `turn/steer`.
pub(super) fn prompt_input(text: &str, images: &[Value]) -> Vec<Value> {
    let mut input: Vec<Value> = images
        .iter()
        .map(|image| {
            let media = image.get("mediaType").and_then(Value::as_str).unwrap_or("image/png");
            let data = image.get("data").and_then(Value::as_str).unwrap_or_default();
            json!({ "type": "image", "url": format!("data:{media};base64,{data}") })
        })
        .collect();
    input.push(json!({ "type": "text", "text": text, "text_elements": [] }));
    input
}

/// El id del turno en curso, si se conoce (para dirigirlo con `turn/steer`).
pub(super) fn open_turn(state: &State) -> Option<String> {
    state.turn_open.then(|| state.turn.clone()).flatten()
}

/// El pedido `turn/steer` para dirigir el turno en curso: el hilo, el id del turno
/// que se espera seguir (el servidor lo exige) y lo nuevo del usuario.
/// Confirmado contra `codex app-server generate-json-schema` (0.171.0) y en vivo:
/// responde `{"turnId": <el mismo>}` y el turno sigue; sin turno activo falla con
/// `no active turn to steer`, con otro id con `expected active turn id …`, y en un
/// turno no dirigible (`/review`, `/compact`) con `ActiveTurnNotSteerable`.
pub(super) fn steer_params(thread: &str, turn: &str, input: Vec<Value>) -> Value {
    json!({ "threadId": thread, "expectedTurnId": turn, "input": input })
}

/// El eco de un mensaje dirigido que entró al turno: sin `isReplay` para que arme
/// su burbuja (no hay una local) y con las imágenes para verlas, con la forma que
/// entiende el chat.
pub(super) fn steer_echo(text: &str, images: &[Value]) -> Value {
    let mut content = vec![json!({ "type": "text", "text": text })];
    for image in images {
        let media = image.get("mediaType").and_then(Value::as_str).unwrap_or("image/png");
        let data = image.get("data").and_then(Value::as_str).unwrap_or_default();
        content.push(json!({ "type": "image", "source": { "media_type": media, "data": data } }));
    }
    json!({ "content": content })
}

/// Si el fallo de `turn/steer` es que el turno no acepta dirigidos
/// (`ActiveTurnNotSteerable`, p. ej. una revisión): para avisarlo al encolar.
/// El código viene anidado donde Codex lo ponga, así que se busca en todo el error.
pub(super) fn is_not_steerable(error: &Value) -> bool {
    fn has(value: &Value) -> bool {
        match value {
            Value::String(text) => text.contains("ctiveTurnNotSteerable"),
            Value::Array(items) => items.iter().any(has),
            Value::Object(map) => map.iter().any(|(key, value)| key.contains("ctiveTurnNotSteerable") || has(value)),
            _ => false,
        }
    }
    has(error)
}

/// Lo que Codex aguanta una herramienta MCP (`atic_delegate` con `mode: "wait"` espera
/// hasta una hora).
const MCP_TOOL_TIMEOUT: u64 = 3900;

/// Los servidores MCP con la forma de ACP (`[{ name, command, args, env: [{ name, value }] }]`)
/// como las claves de config de Codex: `{ "mcp_servers.<nombre>": { command, args, env } }`.
/// `None` si no hay ninguno.
pub(super) fn mcp_config(mcp: &Value) -> Option<Value> {
    let mut config = serde_json::Map::new();
    for server in mcp.as_array().into_iter().flatten() {
        let name = text(server, "name");
        let command = server.get("command").cloned().unwrap_or(Value::Null);
        if name.is_empty() || command.is_null() {
            continue;
        }
        let env: serde_json::Map<String, Value> = server
            .get("env")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|pair| !text(pair, "name").is_empty())
            .map(|pair| (text(pair, "name").to_string(), json!(text(pair, "value"))))
            .collect();
        let args = server.get("args").cloned().unwrap_or_else(|| json!([]));
        config.insert(format!("mcp_servers.{name}"), json!({ "command": command, "args": args, "env": env, "tool_timeout_sec": MCP_TOOL_TIMEOUT }));
    }
    (!config.is_empty()).then_some(Value::Object(config))
}

/// Vuelve a armar las opciones con el modelo y el razonamiento actuales (al cambiar
/// de modelo cambian los niveles que admite).
fn refit(translate: &mut Translator, models: &[Value]) {
    let current = |id: &str| translate.current(id).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    let (model, effort) = (current("model"), current("effort"));
    translate.config = config(models, &model, &effort);
}

/// El comando que corre Codex sin el envoltorio de PowerShell
/// (`"…\powershell.exe" -Command 'echo hola'` → `echo hola`).
pub(super) fn shell_command(raw: &str) -> String {
    let Some((_, rest)) = raw.split_once(" -Command ") else {
        return raw.to_string();
    };
    let rest = rest.trim();
    for quote in ['\'', '"'] {
        if let Some(inner) = rest.strip_prefix(quote).and_then(|r| r.strip_suffix(quote)) {
            return inner.replace("''", "'");
        }
    }
    rest.to_string()
}

/// Lo de antes y lo de después de un diff unificado (las líneas de contexto en los dos).
fn diff_sides(diff: &str) -> (String, String) {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for line in diff.lines() {
        if line.starts_with("@@") || line.starts_with("---") || line.starts_with("+++") || line.starts_with("diff ") || line.starts_with("index ") {
            continue;
        }
        match line.chars().next() {
            Some('-') => old.push(&line[1..]),
            Some('+') => new.push(&line[1..]),
            Some(' ') => {
                old.push(&line[1..]);
                new.push(&line[1..]);
            }
            _ => {}
        }
    }
    (old.join("\n"), new.join("\n"))
}

/// La salida de un comando; si el sandbox de Windows falló, con qué hacer.
fn command_output(output: &str) -> String {
    if sandbox_broken(output) {
        tf("pill.code.acpCodex.sandboxBroken", &[("output", &output)])
    } else {
        output.to_string()
    }
}

fn tool_status(status: &str) -> &'static str {
    match status {
        "completed" => "completed",
        "failed" | "declined" => "failed",
        _ => "in_progress",
    }
}

/// Un ítem de herramienta de Codex como `tool_call` de ACP; `None` si no es una.
fn tool_call(item: &Value) -> Option<Value> {
    let id = text(item, "id");
    let status = tool_status(text(item, "status"));
    let update = match text(item, "type") {
        "commandExecution" => {
            let command = shell_command(text(item, "command"));
            let actions = item.get("commandActions").and_then(Value::as_array).cloned().unwrap_or_default();
            let only = (actions.len() == 1).then(|| &actions[0]);
            let (kind, input) = match only.map(|a| text(a, "type")) {
                Some("read") => ("read", json!({ "path": only.map(|a| text(a, "path")) })),
                Some("search") => ("search", json!({ "pattern": only.map(|a| text(a, "query")), "path": only.and_then(|a| a.get("path")) })),
                _ => ("execute", json!({ "command": command })),
            };
            json!({
                "toolCallId": id, "kind": kind, "title": command, "rawInput": input, "status": status,
                "rawOutput": { "output": command_output(item.get("aggregatedOutput").and_then(Value::as_str).unwrap_or_default()) },
            })
        }
        "fileChange" => {
            let changes = item.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
            let content: Vec<Value> = changes
                .iter()
                .map(|change| {
                    let diff = text(change, "diff");
                    let added = change.pointer("/kind/type").and_then(Value::as_str) == Some("add");
                    let (old, new) = diff_sides(diff);
                    // Un archivo nuevo puede venir con su contenido tal cual, sin «+».
                    let (old, new) = if added { (String::new(), if new.is_empty() { diff.to_string() } else { new }) } else { (old, new) };
                    json!({ "type": "diff", "path": text(change, "path"), "oldText": old, "newText": new })
                })
                .collect();
            let title = match changes.as_slice() {
                [one] => text(one, "path").to_string(),
                many => tf("pill.code.acpCodex.files", &[("count", &many.len())]),
            };
            json!({ "toolCallId": id, "kind": "edit", "title": title, "content": content, "status": status })
        }
        "mcpToolCall" => {
            let output = match item.get("result") {
                Some(Value::Null) | None => item.get("error").map(|e| e.to_string()).unwrap_or_default(),
                Some(result) => result
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|parts| parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"))
                    .unwrap_or_else(|| result.to_string()),
            };
            json!({
                "toolCallId": id, "kind": "other", "title": format!("{} · {}", text(item, "server"), text(item, "tool")),
                "rawInput": item.get("arguments").cloned().unwrap_or(Value::Null), "status": status, "rawOutput": { "output": output },
            })
        }
        "webSearch" => json!({ "toolCallId": id, "kind": "web_search", "title": text(item, "query"), "rawInput": { "query": text(item, "query") }, "status": status }),
        _ => return None,
    };
    Some(json!({ "sessionUpdate": "tool_call", "toolCallId": update["toolCallId"], "title": update["title"], "kind": update["kind"], "status": update["status"], "rawInput": update.get("rawInput").cloned().unwrap_or(Value::Null), "rawOutput": update.get("rawOutput").cloned().unwrap_or(Value::Null), "content": update.get("content").cloned().unwrap_or(Value::Null) }))
}

fn chunk(thinking: bool, text: &str) -> Step {
    let kind = if thinking { "agent_thought_chunk" } else { "agent_message_chunk" };
    Step::Update(json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } }))
}

/// Un aviso de Codex como pasos para el chat.
pub(super) fn notification(state: &mut State, method: &str, params: &Value) -> Vec<Step> {
    match method {
        "item/agentMessage/delta" => {
            state.streamed.insert(text(params, "itemId").to_string());
            vec![chunk(false, text(params, "delta"))]
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            state.streamed.insert(text(params, "itemId").to_string());
            vec![chunk(true, text(params, "delta"))]
        }
        "item/started" | "item/completed" => {
            let item = params.get("item").unwrap_or(&Value::Null);
            let done = method == "item/completed";
            let id = text(item, "id");
            match text(item, "type") {
                "agentMessage" if done => {
                    let mut steps = Vec::new();
                    let message = text(item, "text");
                    if !state.streamed.contains(id) && !message.is_empty() {
                        steps.push(chunk(false, message));
                    }
                    steps.push(Step::Finish);
                    steps
                }
                // Lo que encontró `/review`: como una respuesta.
                "exitedReviewMode" if done => {
                    let review = text(item, "review");
                    if review.trim().is_empty() { Vec::new() } else { vec![chunk(false, review), Step::Finish] }
                }
                "reasoning" if done && !state.streamed.contains(id) => {
                    let summary: Vec<&str> = item
                        .get("summary")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part.as_str().or_else(|| part.get("text").and_then(Value::as_str)))
                        .collect();
                    let summary = summary.join("\n\n");
                    if summary.trim().is_empty() { Vec::new() } else { vec![chunk(true, &summary)] }
                }
                _ => tool_call(item).map(Step::Update).into_iter().collect(),
            }
        }
        "turn/plan/updated" => {
            let entries: Vec<Value> = params
                .get("plan")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|step| {
                    let status = match text(step, "status") {
                        "inProgress" => "in_progress",
                        "completed" => "completed",
                        _ => "pending",
                    };
                    json!({ "content": text(step, "step"), "status": status })
                })
                .collect();
            vec![Step::Update(json!({ "sessionUpdate": "plan", "entries": entries }))]
        }
        "thread/tokenUsage/updated" => {
            if let Some(total) = params.pointer("/tokenUsage/total/outputTokens").and_then(Value::as_u64) {
                state.output_total = total;
            }
            // Lo que ocupa el último turno de la ventana del modelo: el medidor de contexto,
            // como el `usage_update` de ACP.
            let used = params.pointer("/tokenUsage/last/totalTokens").and_then(Value::as_u64);
            let size = params.pointer("/tokenUsage/modelContextWindow").and_then(Value::as_u64).filter(|size| *size > 0);
            match (used, size) {
                (Some(used), Some(size)) => vec![Step::Update(json!({ "sessionUpdate": "usage_update", "used": used, "size": size }))],
                _ => Vec::new(),
            }
        }
        // Un turno que no abrió `turn/start` (`/compact`): su id sirve para detenerlo.
        "turn/started" => {
            if state.turn.is_none() {
                state.turn = params.pointer("/turn/id").and_then(Value::as_str).map(str::to_string);
                state.turn_open = true;
            }
            Vec::new()
        }
        "turn/completed" => {
            state.turn = None;
            state.turn_open = false;
            state.streamed.clear();
            let turn = params.get("turn").unwrap_or(&Value::Null);
            let output = state.output_total.saturating_sub(state.output_at_start);
            match text(turn, "status") {
                "interrupted" => vec![Step::EndTurn(json!({ "stopReason": "cancelled" }), None)],
                "failed" => {
                    let message = turn.pointer("/error/message").and_then(Value::as_str).unwrap_or(tr("pill.code.acpCodex.turnFailed"));
                    vec![Step::EndTurn(Value::Null, Some(message.to_string()))]
                }
                _ => vec![Step::EndTurn(json!({ "stopReason": "end_turn", "usage": { "outputTokens": output } }), None)],
            }
        }
        _ => Vec::new(),
    }
}

/// Los comandos con «/» que Atic traduce a pedidos de `codex app-server` (que no anuncia
/// comandos): `/compact` resume el hilo y `/review` revisa los cambios sin confirmar o, con
/// texto, lo que se le pida.
pub(super) fn slash_request(text: &str, thread: &str) -> Option<(&'static str, Value)> {
    let text = text.trim();
    let (command, rest) = text.split_once(char::is_whitespace).map_or((text, ""), |(c, r)| (c, r.trim()));
    match command {
        "/compact" => Some(("thread/compact/start", json!({ "threadId": thread }))),
        "/review" if rest.is_empty() => Some(("review/start", json!({ "threadId": thread, "target": { "type": "uncommittedChanges" } }))),
        "/review" => Some(("review/start", json!({ "threadId": thread, "target": { "type": "custom", "instructions": rest } }))),
        _ => None,
    }
}

/// Un permiso de Codex con la forma de `session/request_permission` de ACP: la
/// herramienta (ya avisada al empezar) y las opciones.
pub(super) fn approval(params: &Value) -> Value {
    let command = params.get("command").and_then(Value::as_str).map(shell_command);
    let mut call = json!({ "toolCallId": text(params, "itemId") });
    if let Some(command) = command {
        call["kind"] = "execute".into();
        call["title"] = command.clone().into();
        call["rawInput"] = json!({ "command": command });
    }
    json!({ "toolCall": call, "options": [{ "kind": "allow_once" }, { "kind": "allow_always" }, { "kind": "reject_once" }] })
}

/// Los pasos de un aviso, por el `Translator`: los eventos para el chat.
pub(super) fn run_steps(translate: &mut Translator, steps: Vec<Step>) -> Vec<(&'static str, Value)> {
    let mut events = Vec::new();
    for step in steps {
        events.extend(match step {
            Step::Update(update) => translate.update(&update),
            Step::Finish => translate.finish_message(),
            Step::EndTurn(result, error) => translate.end_turn(&result, error),
        });
    }
    events
}

/// Al repasar un `turn/start` guardado: lo que cambió el usuario para ese turno (modelo,
/// razonamiento, modo) y desde dónde se cuentan sus tokens.
pub(super) fn turn_began(state: &mut State, translate: &mut Translator, params: &Value) {
    turn_starting(state);
    for (option, field) in [("model", "model"), ("effort", "effort")] {
        if let Some(value) = params.get(field).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
            translate.configured(&json!({ "configId": option, "value": value }), &Value::Null);
        }
    }
    let mode = match params.pointer("/sandboxPolicy/type").and_then(Value::as_str) {
        Some("readOnly") => Some("read-only"),
        Some("dangerFullAccess") => Some("full-access"),
        Some("workspaceWrite") => Some("workspace-write"),
        _ => None,
    };
    if let Some(mode) = mode {
        state.mode_applied = mode.to_string();
        translate.configured(&json!({ "modeId": mode }), &Value::Null);
    }
    let models = state.models.clone();
    refit(translate, &models);
}

/// Al repasar las líneas guardadas: la respuesta de Codex a una petición de la pill. Devuelve
/// los eventos para el chat y el hilo, si es la que lo abrió.
pub(super) fn replayed(state: &mut State, translate: &mut Translator, method: &str, request: &Value, reply: Result<&Value, &Value>) -> (Vec<(&'static str, Value)>, Option<String>) {
    match (method, reply) {
        ("model/list", Ok(result)) => {
            state.models = result.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
            (Vec::new(), None)
        }
        ("thread/start" | "thread/resume", Ok(opened)) => {
            let thread = opened.pointer("/thread/id").and_then(Value::as_str).map(str::to_string);
            let field = |name: &str| request.get(name).or_else(|| opened.get(name)).and_then(Value::as_str).map(str::to_string).unwrap_or_default();
            let (model, effort) = (field("model"), opened.get("reasoningEffort").and_then(Value::as_str).unwrap_or_default().to_string());
            let mode = match request.get("sandbox").and_then(Value::as_str) {
                Some("read-only") => "read-only",
                Some("danger-full-access") => "full-access",
                Some(_) => "workspace-write",
                None => mode_of(opened),
            };
            translate.config = config(&state.models, &model, &effort);
            translate.modes = modes(mode);
            state.mode_applied = mode.to_string();
            (vec![translate.config_event()], thread)
        }
        ("turn/start", Ok(result)) => {
            turn_accepted(state, result);
            (Vec::new(), None)
        }
        ("turn/start", Err(error)) => {
            turn_lost(state);
            let message = error.get("message").and_then(Value::as_str).unwrap_or(tr("pill.code.acpCodex.turnFailed")).to_string();
            (translate.end_turn(&Value::Null, Some(message)), None)
        }
        _ => (Vec::new(), None),
    }
}

impl Session {
    /// `initialize`, los modelos y el hilo: nuevo, o el anterior con `thread/resume`. Lo
    /// elegido antes del primer mensaje (`want`) va al abrir: el modelo y el modo en el
    /// hilo, el razonamiento en las opciones (Codex lo recibe en cada turno).
    pub(super) fn codex_open(&self, cwd: &PathBuf, resume: Option<&str>, want: Option<&Value>, mcp: &Value) -> Reply {
        let client = json!({ "name": "atic", "title": "Atic Code", "version": env!("CARGO_PKG_VERSION") });
        self.request_wait("initialize", json!({ "clientInfo": client }))?;
        self.write(&json!({ "method": "initialized" }))?;
        let models = self.request_wait("model/list", json!({})).ok().and_then(|r| r.get("data").and_then(Value::as_array).cloned()).unwrap_or_default();
        let wanted = |id: &str| want.and_then(|w| w.pointer(&format!("/config/{id}"))).and_then(Value::as_str).map(str::to_string);
        // Un modo elegido en el chat va al hilo; sin él, Codex usa el de su config.
        let chosen = want.and_then(|w| w.get("mode")).and_then(Value::as_str).filter(|m| MODES.iter().any(|(id, ..)| id == m)).map(str::to_string);
        let mut start = json!({ "cwd": cwd.to_string_lossy() });
        if let Some(mode) = &chosen {
            start["approvalPolicy"] = approval_policy(mode).into();
            start["sandbox"] = sandbox_mode(mode).into();
        }
        if let Some(model) = wanted("model") {
            start["model"] = model.into();
        }
        // Los servidores MCP de esta conversación (el de Atic para delegar), sobre los de su config.
        if let Some(config) = mcp_config(mcp) {
            start["config"] = config;
        }
        // La sesión de prueba no deja un hilo guardado.
        if self.quiet {
            start["ephemeral"] = true.into();
        }
        let opened = match resume {
            Some(id) => {
                let mut params = start.clone();
                params["threadId"] = id.into();
                params["excludeTurns"] = true.into();
                // Si ya no existe, uno nuevo (y se avisa: Codex no recuerda lo anterior).
                match self.request_wait("thread/resume", params) {
                    Ok(opened) => opened,
                    Err(error) => {
                        tracing::info!(%error, "codex: no se pudo retomar el hilo anterior");
                        self.notice(tf("pill.code.acp.loadFailed", &[("name", &self.agent.name)]));
                        self.request_wait("thread/start", start)?
                    }
                }
            }
            None => self.request_wait("thread/start", start)?,
        };
        let id = opened.pointer("/thread/id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| tr("pill.code.acpCodex.noThread").to_string())?;
        let model = wanted("model").or_else(|| opened.get("model").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
        let effort = wanted("effort").or_else(|| opened.get("reasoningEffort").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
        let mode = chosen.unwrap_or_else(|| mode_of(&opened).to_string());
        let event = {
            let mut translate = self.translate.lock_or_recover();
            translate.config = config(&models, &model, &effort);
            translate.modes = modes(&mode);
            translate.config_event()
        };
        {
            let mut state = self.codex.lock_or_recover();
            state.models = models;
            state.mode_applied = mode;
        }
        self.send_all(vec![event]);
        *self.session_id.lock_or_recover() = Some(id.clone());
        Ok(json!({ "ok": true, "reused": true, "sessionId": id }))
    }

    /// Cambiar el modelo, el razonamiento o el modo: queda aquí y viaja en el próximo turno.
    pub(super) fn codex_configure(&self, method: &str, params: &Value) {
        let request = if method == "setMode" {
            json!({ "modeId": params.get("modeId").cloned().unwrap_or(Value::Null) })
        } else {
            json!({ "configId": params.get("configId").cloned().unwrap_or(Value::Null), "value": params.get("value").cloned().unwrap_or(Value::Null) })
        };
        let models = self.codex.lock_or_recover().models.clone();
        let event = {
            let mut translate = self.translate.lock_or_recover();
            translate.configured(&request, &Value::Null);
            refit(&mut translate, &models);
            translate.config_event()
        };
        self.send_all(vec![event]);
    }

    /// Un mensaje: `turn/start` con el modelo, el razonamiento y, si cambió, el modo. El
    /// fin del turno llega aparte (`turn/completed`).
    /// `cancel_mark`: los Detener que había al salir el mensaje (`Session::cancelled_since`).
    pub(super) fn codex_prompt(self: &Arc<Self>, text: String, images: Vec<Value>, cancel_mark: u64) {
        let input = prompt_input(&text, &images);
        let slash = text.clone();
        let session = self.clone();
        std::thread::spawn(move || {
            let opened = session.wait_open_for(cancel_mark);
            if session.cancelled_since(cancel_mark) {
                // Detenido mientras abría: Codex no llega a recibir el mensaje.
                session.end_cancelled();
                return;
            }
            let Some(thread) = opened else {
                let error = tf("pill.code.acpCodex.openFailed", &[("name", &session.agent.name)]);
                let events = session.translate.lock_or_recover().end_turn(&Value::Null, Some(error));
                session.send_all(events);
                return;
            };
            let mut params = json!({ "threadId": thread, "input": input });
            {
                let translate = session.translate.lock_or_recover();
                for (option, field) in [("model", "model"), ("effort", "effort")] {
                    if let Some(value) = translate.current(option).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
                        params[field] = value;
                    }
                }
                let mut state = session.codex.lock_or_recover();
                let mode = translate.modes.get("currentModeId").and_then(Value::as_str).unwrap_or(&state.mode_applied).to_string();
                if mode != state.mode_applied {
                    params["approvalPolicy"] = approval_policy(&mode).into();
                    params["sandboxPolicy"] = sandbox_policy(&mode);
                    state.mode_applied = mode;
                }
                turn_starting(&mut state);
            }
            // `/compact` y `/review` son pedidos propios de Codex; el turno avisa igual.
            let (method, params) = slash_request(&slash, &thread).unwrap_or(("turn/start", params));
            let reply = match session.request(method, params) {
                Ok(receiver) => receiver.recv().unwrap_or_else(|_| Err(json!({ "message": tr("pill.code.acpCodex.stopped") }))),
                Err(error) => Err(json!({ "message": error })),
            };
            match reply {
                Ok(result) => {
                    turn_accepted(&mut session.codex.lock_or_recover(), &result);
                    // Detenido entre `turn/start` y su respuesta: recién ahora se sabe qué turno cortar.
                    if session.cancelled_since(cancel_mark) {
                        session.codex_cancel();
                    }
                }
                Err(error) => {
                    turn_lost(&mut session.codex.lock_or_recover());
                    // Antes de tomar el traductor: `failure_text` puede esperar un momento
                    // las últimas líneas del proceso.
                    let text = session.failure_text(&error);
                    let events = session.translate.lock_or_recover().end_turn(&Value::Null, Some(text));
                    session.send_all(events);
                }
            }
        });
    }

    /// Dirigir el turno en curso: `turn/steer` con lo nuevo del usuario, sin
    /// detenerlo. El eco (y con él la burbuja) sale solo si entra: lo que no
    /// entra cae a la cola de la conversación con `steer_failed`, sin perderse.
    /// Sin turno conocido, sale como un mensaje normal.
    pub(super) fn codex_steer(self: Arc<Self>, text: String, images: Vec<Value>) {
        let cancel_mark = self.cancels.load(Ordering::SeqCst);
        std::thread::spawn(move || {
            let Some(thread) = self.wait_open() else {
                // La sesión se cayó entre el envío y ahora: a la cola (la vista la
                // suelta con aviso si ya se cerró, o la manda al reabrir).
                self.steer_failed(text, images, false);
                return;
            };
            let turn = open_turn(&self.codex.lock_or_recover());
            let Some(turn) = turn else {
                // El turno terminó entre el envío y ahora: como un mensaje normal
                // (su eco crea la burbuja, como en el dirigido).
                self.emit("user", steer_echo(&text, &images));
                self.translate.lock_or_recover().begin_turn();
                self.codex_prompt(text, images, cancel_mark);
                return;
            };
            // Lo que abre un turno propio (`/compact`, `/review`) no se dirige:
            // a la cola, que sale al terminar.
            if slash_request(&text, &thread).is_some() {
                self.steer_failed(text, images, false);
                return;
            }
            let input = prompt_input(&text, &images);
            let reply = match self.request("turn/steer", steer_params(&thread, &turn, input)) {
                Ok(receiver) => receiver.recv().unwrap_or_else(|_| Err(json!({ "message": tr("pill.code.acpCodex.stopped") }))),
                Err(error) => Err(json!({ "message": error })),
            };
            match reply {
                Ok(result) => {
                    if let Some(id) = result.get("turnId").and_then(Value::as_str) {
                        self.codex.lock_or_recover().turn = Some(id.to_string());
                    }
                    // Si el turno venía de un aviso (`turn/started`), el traductor
                    // todavía no cuenta: lo dirigido no se pierde.
                    if self.translate.lock_or_recover().started.is_none() {
                        self.translate.lock_or_recover().begin_turn();
                    }
                    self.emit("user", steer_echo(&text, &images));
                }
                Err(error) => self.steer_failed(text, images, is_not_steerable(&error)),
            }
        });
    }

    /// `turn/steer` no entró (o no había a dónde): la vista lo encola (o lo manda
    /// ya si el turno terminó), sin perderlo. `not_steerable` si el turno no acepta
    /// dirigidos (una revisión): se avisa.
    fn steer_failed(&self, text: String, images: Vec<Value>, not_steerable: bool) {
        self.emit("steer_failed", json!({ "text": text, "images": images, "notSteerable": not_steerable }));
    }

    /// El proceso de Codex terminó (`gone`) o dejó de oírse. Codex cierra sus turnos con un
    /// aviso (`turn/completed`) que ya no va a llegar: si había uno aceptado, se cierra
    /// aquí con el error, o el chat quedaría trabajando para siempre. Uno que esperaba la
    /// respuesta de `turn/start` lo cierra `codex_prompt`, que recibe el fallo.
    pub(super) fn codex_exited(&self, gone: bool) -> Vec<(&'static str, Value)> {
        let open = turn_lost(&mut self.codex.lock_or_recover());
        // Sin conexión con el daemon el turno sigue allá; cerrado a propósito, no hay chat.
        if !open || !gone || self.killed.load(Ordering::Relaxed) || self.translate.lock_or_recover().started.is_none() {
            return Vec::new();
        }
        let error = self.explain(tr("pill.code.acpCodex.stopped").to_string());
        self.translate.lock_or_recover().end_turn(&Value::Null, Some(error))
    }

    /// Detener: `turn/interrupt` y los permisos pendientes, cancelados.
    pub(super) fn codex_cancel(&self) {
        let thread = self.session_id.lock_or_recover().clone();
        let turn = self.codex.lock_or_recover().turn.clone();
        if let (Some(thread), Some(turn)) = (thread, turn) {
            let _ = self.request("turn/interrupt", json!({ "threadId": thread, "turnId": turn }));
        }
        let asked: Vec<Asked> = self.asked.lock_or_recover().drain().map(|(_, asked)| asked).collect();
        for asked in asked {
            let _ = self.write(&json!({ "id": asked.rpc_id, "result": { "decision": "cancel" } }));
        }
    }

    /// La respuesta del usuario a un permiso de Codex.
    pub(super) fn codex_answer(&self, asked: Asked, allow: bool, always: bool) {
        let decision = match (allow, always) {
            (true, true) => "acceptForSession",
            (true, false) => "accept",
            (false, _) => "decline",
        };
        let _ = self.write(&json!({ "id": asked.rpc_id, "result": { "decision": decision } }));
    }

    pub(super) fn codex_incoming(&self, message: Value) {
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").cloned().filter(|id| !id.is_null());
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            (None, Some(id)) => self.answered(&id, &message),
            // Un permiso: la herramienta (ya avisada al empezar) y la pregunta en el chat.
            (Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval"), Some(id)) => {
                let (request, events) = self.translate.lock_or_recover().permission(&approval(&params));
                self.asked.lock_or_recover().insert(request, Asked { rpc_id: id, options: Vec::new(), form: None });
                self.send_all(events);
            }
            (Some(_), Some(id)) => {
                let _ = self.write(&json!({ "id": id, "error": { "code": -32601, "message": "No disponible" } }));
            }
            (Some(method), None) => {
                if !known_notification(method) {
                    super::warn_unknown(self.agent.name, "method", method);
                }
                let steps = notification(&mut self.codex.lock_or_recover(), method, &params);
                let events = run_steps(&mut self.translate.lock_or_recover(), steps);
                self.send_all(events);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirigir_arma_turn_steer_con_su_turno_y_sus_imagenes() {
        let images = vec![json!({ "mediaType": "image/png", "data": "AAA" }), json!({ "mediaType": "image/jpeg", "data": "BBB" })];
        let input = prompt_input("mira esto", &images);
        assert_eq!(
            input,
            vec![
                json!({ "type": "image", "url": "data:image/png;base64,AAA" }),
                json!({ "type": "image", "url": "data:image/jpeg;base64,BBB" }),
                json!({ "type": "text", "text": "mira esto", "text_elements": [] }),
            ],
            "las imágenes van como en `turn/start`, que las acepta"
        );
        // Sin imágenes, solo el texto.
        assert_eq!(prompt_input("hola", &[]), vec![json!({ "type": "text", "text": "hola", "text_elements": [] })]);
        // Método y parámetros confirmados contra el esquema de `codex app-server`
        // (0.171.0) y en vivo: el turno sigue con el mismo id.
        assert_eq!(
            steer_params("th-1", "tu-9", input.clone()),
            json!({ "threadId": "th-1", "expectedTurnId": "tu-9", "input": input })
        );
        // Solo se dirige con un turno activo cuyo id se conoce.
        let mut state = State::default();
        assert_eq!(open_turn(&state), None);
        turn_accepted(&mut state, &json!({ "turn": { "id": "tu-9" } }));
        assert_eq!(open_turn(&state).as_deref(), Some("tu-9"));
        turn_lost(&mut state);
        assert_eq!(open_turn(&state), None);
    }

    #[test]
    fn el_eco_del_dirigido_crea_su_burbuja_con_imagenes() {
        let echo = steer_echo("mira", &[json!({ "mediaType": "image/png", "data": "AAA" })]);
        assert!(echo.get("isReplay").is_none(), "sin eco local, la burbuja la crea este eco");
        let content = echo.get("content").and_then(Value::as_array).expect("contenido");
        assert_eq!(content[0], json!({ "type": "text", "text": "mira" }));
        assert_eq!(content[1], json!({ "type": "image", "source": { "media_type": "image/png", "data": "AAA" } }));
        assert_eq!(steer_echo("solo texto", &[]), json!({ "content": [{ "type": "text", "text": "solo texto" }] }));
    }

    #[test]
    fn el_fallo_del_dirigido_siempre_cae_a_la_cola_y_el_no_dirigible_se_avisa() {
        // `ActiveTurnNotSteerable` venga anidado donde venga (objeto o texto, con
        // minúscula o mayúscula inicial).
        assert!(is_not_steerable(&json!({ "data": { "codexErrorInfo": { "activeTurnNotSteerable": { "turnKind": "review" } } } })));
        assert!(is_not_steerable(&json!({ "message": "ActiveTurnNotSteerable: el turno no acepta dirigidos" })));
        assert!(is_not_steerable(&json!([{ "activeTurnNotSteerable": {} }])));
        // Los demás fallos (sin turno, otro id, corte) también encolan, sin aviso.
        assert!(!is_not_steerable(&json!({ "code": -32600, "message": "no active turn to steer" })));
        assert!(!is_not_steerable(&json!({ "code": -32600, "message": "expected active turn id `a` but found `b`" })));
        assert!(!is_not_steerable(&json!({ "message": "stopped" })));
        assert!(!is_not_steerable(&Value::Null));
    }

    #[test]
    fn compact_y_review_van_como_pedidos_de_codex() {
        assert_eq!(slash_request("/compact", "t1"), Some(("thread/compact/start", json!({ "threadId": "t1" }))));
        assert_eq!(slash_request(" /review ", "t1").map(|r| r.1["target"]["type"].clone()), Some(json!("uncommittedChanges")));
        let custom = slash_request("/review mira el parser", "t1").unwrap();
        assert_eq!(custom.1["target"], json!({ "type": "custom", "instructions": "mira el parser" }));
        assert_eq!(slash_request("/compactar", "t1"), None);
        assert_eq!(slash_request("hola /compact", "t1"), None);
    }

    #[test]
    fn la_revision_llega_como_respuesta_y_el_turno_ajeno_se_puede_detener() {
        let mut state = State::default();
        let started = notification(&mut state, "turn/started", &json!({ "turn": { "id": "u9" } }));
        assert!(started.is_empty());
        assert_eq!(state.turn.as_deref(), Some("u9"));
        let steps = notification(&mut state, "item/completed", &json!({ "item": { "type": "exitedReviewMode", "id": "r", "review": "Todo bien" } }));
        assert_eq!(steps, vec![chunk(false, "Todo bien"), Step::Finish]);
    }

    #[test]
    fn el_comando_se_ve_sin_powershell() {
        let raw = r#""C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" -Command 'echo hola'"#;
        assert_eq!(shell_command(raw), "echo hola");
        assert_eq!(shell_command("ls -la"), "ls -la");
        assert_eq!(shell_command(r#"pwsh -Command 'echo ''x'''"#), "echo 'x'");
    }

    #[test]
    fn los_mcp_de_la_conversacion_van_como_config_de_codex() {
        assert_eq!(mcp_config(&json!([])), None);
        let mcp = json!([{ "name": "atic", "command": "C:\\atic-mcp.exe", "args": ["--delegate"], "env": [{ "name": "ATIC_SESSION", "value": "c4" }] }]);
        let config = mcp_config(&mcp).unwrap();
        let atic = &config["mcp_servers.atic"];
        assert_eq!(atic["command"], "C:\\atic-mcp.exe");
        assert_eq!(atic["args"], json!(["--delegate"]));
        assert_eq!(atic["env"], json!({ "ATIC_SESSION": "c4" }));
        assert_eq!(atic["tool_timeout_sec"], MCP_TOOL_TIMEOUT);
    }

    #[test]
    fn sin_modo_elegido_vale_el_de_la_config_de_codex() {
        assert_eq!(mode_of(&json!({ "sandbox": { "type": "dangerFullAccess" } })), "full-access");
        assert_eq!(mode_of(&json!({ "sandbox": { "type": "readOnly" } })), "read-only");
        assert_eq!(mode_of(&json!({ "sandbox": { "type": "workspaceWrite" } })), "workspace-write");
        assert!(command_output("Failed to create unified exec process: helper_unknown_error: setup refresh had errors").contains("Acceso total"));
        assert_eq!(command_output("hola"), "hola");
    }

    #[test]
    fn el_razonamiento_es_el_del_modelo() {
        let models = vec![
            json!({ "id": "a", "model": "a", "displayName": "A", "description": "", "hidden": false, "defaultReasoningEffort": "medium",
                    "supportedReasoningEfforts": [{ "reasoningEffort": "low", "description": "" }, { "reasoningEffort": "medium", "description": "" }] }),
            json!({ "id": "b", "model": "b", "displayName": "B", "description": "", "hidden": true, "defaultReasoningEffort": "low",
                    "supportedReasoningEfforts": [{ "reasoningEffort": "low", "description": "" }] }),
        ];
        let options = config(&models, "a", "ultra");
        assert_eq!(options[0]["options"].as_array().unwrap().len(), 1, "los ocultos no se ofrecen");
        assert_eq!(options[1]["currentValue"], "medium", "un nivel que el modelo no admite vuelve al suyo");
        assert_eq!(config(&models, "a", "low")[1]["currentValue"], "low");
        let unknown = config(&models, "z", "");
        assert_eq!(unknown[0]["options"][0]["value"], "z");
        assert_eq!(unknown.as_array().unwrap().len(), 1);
    }

    #[test]
    fn los_avisos_llegan_como_los_de_acp() {
        let mut state = State::default();
        let steps = notification(&mut state, "item/agentMessage/delta", &json!({ "itemId": "m", "delta": "Ho" }));
        assert_eq!(steps, vec![chunk(false, "Ho")]);
        // El mensaje completo ya llegó por trozos: solo se cierra.
        let done = notification(&mut state, "item/completed", &json!({ "item": { "type": "agentMessage", "id": "m", "text": "Hola" } }));
        assert_eq!(done, vec![Step::Finish]);
        // Sin trozos, el texto llega entero.
        let whole = notification(&mut state, "item/completed", &json!({ "item": { "type": "agentMessage", "id": "n", "text": "Listo" } }));
        assert_eq!(whole, vec![chunk(false, "Listo"), Step::Finish]);

        let started = notification(
            &mut state,
            "item/started",
            &json!({ "item": { "type": "commandExecution", "id": "c", "command": "pwsh -Command 'cargo test'", "commandActions": [], "status": "inProgress" } }),
        );
        let Step::Update(update) = &started[0] else { panic!() };
        assert_eq!(update["kind"], "execute");
        assert_eq!(update["rawInput"]["command"], "cargo test");
        assert_eq!(update["status"], "in_progress");

        state.output_total = 120;
        state.output_at_start = 20;
        let end = notification(&mut state, "turn/completed", &json!({ "turn": { "status": "completed" } }));
        assert_eq!(end, vec![Step::EndTurn(json!({ "stopReason": "end_turn", "usage": { "outputTokens": 100 } }), None)]);
        let stopped = notification(&mut state, "turn/completed", &json!({ "turn": { "status": "interrupted" } }));
        assert_eq!(stopped, vec![Step::EndTurn(json!({ "stopReason": "cancelled" }), None)]);
    }

    #[test]
    fn el_turno_no_queda_abierto_si_falta_su_cierre() {
        let mut state = State::default();
        assert!(!turn_lost(&mut state), "sin turno no hay nada que cerrar");

        // Aceptado y terminado con su aviso.
        turn_starting(&mut state);
        assert!(!state.turn_open, "mientras `turn/start` espera respuesta lo cierra quien la espera");
        turn_accepted(&mut state, &json!({ "turn": { "id": "t1" } }));
        assert_eq!((state.turn.as_deref(), state.turn_open), (Some("t1"), true));
        notification(&mut state, "turn/completed", &json!({ "turn": { "status": "completed" } }));
        assert_eq!((state.turn.as_deref(), state.turn_open), (None, false));

        // Aceptado sin id (si Codex cambia la respuesta) sigue contando como abierto.
        turn_starting(&mut state);
        turn_accepted(&mut state, &json!({}));
        assert_eq!((state.turn.as_deref(), state.turn_open), (None, true));

        // El proceso se va a mitad de turno: se cierra una vez, y no queda nada.
        state.streamed.insert("m1".into());
        assert!(turn_lost(&mut state));
        assert!(!turn_lost(&mut state));
        assert!(state.turn.is_none() && state.streamed.is_empty());

        // Un turno que nunca avisó su fin no se cuela en el siguiente.
        turn_accepted(&mut state, &json!({ "turn": { "id": "viejo" } }));
        state.streamed.insert("m2".into());
        state.output_total = 50;
        turn_starting(&mut state);
        assert_eq!((state.turn.as_deref(), state.turn_open), (None, false));
        assert!(state.streamed.is_empty());
        assert_eq!(state.output_at_start, 50);
    }

    #[test]
    fn solo_se_avisa_de_los_avisos_que_no_se_conocen() {
        for method in ["item/agentMessage/delta", "item/reasoning/summaryTextDelta", "item/reasoning/textDelta", "item/started", "item/completed", "turn/plan/updated", "thread/tokenUsage/updated", "turn/completed"] {
            assert!(known_notification(method), "{method} se traduce");
        }
        assert!(known_notification("turn/started"));
        assert!(known_notification("codex/event/task_complete"));
        assert!(!known_notification("turn/finished"));
        assert!(!known_notification(""));
    }

    #[test]
    fn un_cambio_de_archivo_es_una_edicion() {
        let item = json!({ "type": "fileChange", "id": "f", "status": "completed", "changes": [
            { "path": "a.txt", "kind": { "type": "update" }, "diff": "@@ -1,2 +1,2 @@\n uno\n-dos\n+tres\n" },
        ] });
        let update = tool_call(&item).unwrap();
        assert_eq!(update["kind"], "edit");
        assert_eq!(update["content"][0]["oldText"], "uno\ndos");
        assert_eq!(update["content"][0]["newText"], "uno\ntres");
        let added = json!({ "type": "fileChange", "id": "g", "status": "completed", "changes": [
            { "path": "b.txt", "kind": { "type": "add" }, "diff": "+x\n" },
        ] });
        assert_eq!(tool_call(&added).unwrap()["content"][0]["oldText"], "");
    }
}
