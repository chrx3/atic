//! Las tarjetas de herramienta de Expressive, como las de la referencia: un verbo, el
//! objetivo y su meta en la cabecera, y al abrir el detalle de cada una.

use crate::i18n::tf;
use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use gpui_m3::{Badge, Button, CodeOutput, ExpandableCard, HiddenContent, Icon, Status, StatusMark, Tone};
use serde_json::Value;

use super::chat::{artifact_is_publish, artifact_title, artifact_url, artifact_verb, Chat, Item, ToolCall};
use super::style::t;
use super::CodeView;

/// Cuántas herramientas hijas se ven bajo un subagente que trabaja.
const RECENT_CHILDREN: usize = 5;
/// Lo que se ve de un resultado antes de «Mostrar todo».
const REMINDER: &str = "<system-reminder>";

/// El resultado sin los recordatorios internos de Claude Code.
fn clean(text: &str) -> &str {
    text.split(REMINDER).next().unwrap_or(text).trim_end()
}

fn base_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn line_count(text: &str) -> usize {
    text.lines().count()
}

/// Verbo, objetivo, si abre sola y si va con tono (subagente, tareas, plan).
fn describe(tool: &ToolCall) -> (String, String, bool, bool) {
    let input = tool.input.clone().unwrap_or(Value::Null);
    let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let name = tool.name.as_str();
    match name {
        "Read" => (crate::i18n::t("pill.code.tools.read").into(), base_name(&field("file_path")), false, false),
        "Edit" | "MultiEdit" => (crate::i18n::t("pill.code.tools.edit").into(), base_name(&field("file_path")), true, false),
        "Write" => {
            let created = tool.result.as_deref().is_some_and(|r| r.to_lowercase().contains("created"));
            let content = field("content");
            (if created { crate::i18n::t("pill.code.tools.create") } else { crate::i18n::t("pill.code.tools.write") }.into(), base_name(&field("file_path")), line_count(&content) <= 40, false)
        }
        "NotebookEdit" => (crate::i18n::t("pill.code.tools.editNotebook").into(), base_name(&field("notebook_path")), false, false),
        "Bash" | "PowerShell" => {
            let description = field("description");
            let target = if description.is_empty() { field("command").lines().next().unwrap_or_default().to_string() } else { description };
            (crate::i18n::t("pill.code.tools.run").into(), target, false, false)
        }
        "Grep" => (crate::i18n::t("pill.code.tools.search").into(), field("pattern"), false, false),
        "Glob" => (crate::i18n::t("pill.code.tools.searchFiles").into(), field("pattern"), false, false),
        "WebFetch" => {
            let url = field("url");
            let host = url.split("://").nth(1).and_then(|rest| rest.split('/').next()).unwrap_or(&url).to_string();
            (crate::i18n::t("pill.code.tools.open").into(), host, false, false)
        }
        "WebSearch" => (crate::i18n::t("pill.code.tools.searchWeb").into(), field("query"), false, false),
        "Task" | "Agent" => {
            let kind = field("subagent_type");
            (crate::i18n::t("pill.code.tools.subagent").into(), if kind.is_empty() { crate::i18n::t("pill.code.tools.generalKind").into() } else { kind }, false, true)
        }
        "Artifact" => {
            let input = tool.input.as_ref();
            (artifact_verb(input), if artifact_is_publish(input) { artifact_title(input) } else { String::new() }, false, false)
        }
        "TodoWrite" => (crate::i18n::t("pill.code.tools.tasks").into(), String::new(), true, true),
        "ListAgents" => (crate::i18n::t("pill.code.tools.listSessions").into(), String::new(), false, false),
        "SendMessage" => (crate::i18n::t("pill.code.peer.messageTo").into(), super::peers::recipient(&field("to"), &[]), false, false),
        "ExitPlanMode" => (crate::i18n::t("pill.code.tools.plan").into(), String::new(), true, true),
        "AskUserQuestion" => {
            let questions = input
                .get("questions")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|q| q.get("question").and_then(Value::as_str)).collect::<Vec<_>>().join(" · "))
                .unwrap_or_default();
            (crate::i18n::t("pill.code.tools.question").into(), questions, true, false)
        }
        _ => {
            if let Some(rest) = name.strip_prefix("mcp__") {
                let mut parts = rest.splitn(2, "__");
                let server = parts.next().unwrap_or_default();
                let action = parts.next().unwrap_or_default();
                (format!("{server} · {action}"), String::new(), false, false)
            } else {
                (if name.is_empty() { crate::i18n::t("pill.code.tools.tool").into() } else { name.to_string() }, String::new(), false, false)
            }
        }
    }
}

/// Un número del input (el SDK a veces manda decimales o texto).
fn number(input: &Value, name: &str) -> u64 {
    match input.get(name) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.).max(0.) as u64,
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.).max(0.) as u64,
        _ => 0,
    }
}

/// Las líneas que lee un `Read`, como `ReadCard` de la referencia: `offset` es la
/// primera (1 si falta) y `limit` cuántas, así que la última es
/// `desde + limit - 1`. Con solo `limit`, desde la 1.
pub(super) fn read_range(input: &Value) -> Option<String> {
    let (offset, limit) = (number(input, "offset"), number(input, "limit"));
    if offset == 0 && limit == 0 {
        return None;
    }
    let from = offset.max(1);
    Some(if limit > 0 { format!("L{from}\u{2013}{}", from + limit - 1) } else { format!("L{from}+") })
}

/// El texto completo del objetivo para el globito: la ruta, el comando o la URL.
pub(super) fn target_tip(tool: &ToolCall) -> Option<String> {
    let input = tool.input.as_ref()?;
    let field = |name: &str| input.get(name).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
    match tool.name.as_str() {
        "Read" | "Edit" | "MultiEdit" | "Write" => field("file_path"),
        "NotebookEdit" => field("notebook_path"),
        "Bash" | "PowerShell" => field("command"),
        "WebFetch" => field("url"),
        _ => None,
    }
}

/// Recorta el texto del globito: a lo más 8 líneas y 600 caracteres, con «…» si se cortó.
pub(super) fn clip_tip(text: &str) -> String {
    const MAX_LINES: usize = 8;
    const MAX_CHARS: usize = 600;
    let mut out = String::new();
    let mut cut = false;
    for (i, line) in text.lines().enumerate() {
        if i == MAX_LINES {
            cut = true;
            break;
        }
        if i > 0 {
            out.push('\n');
        }
        // Con una línea que llenó el tope justo, el salto de línea lo pasa:
        // sin `saturating_sub` la resta se desbordaba y la pill se caía.
        let room = MAX_CHARS.saturating_sub(out.chars().count());
        if line.chars().count() > room {
            out.extend(line.chars().take(room));
            cut = true;
            break;
        }
        out.push_str(line);
    }
    if cut {
        out.push('\u{2026}');
    }
    out
}

/// El archivo que abre un clic en el objetivo (el visor del panel derecho).
pub(super) fn target_file(tool: &ToolCall) -> Option<std::path::PathBuf> {
    match tool.name.as_str() {
        "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => target_tip(tool).map(std::path::PathBuf::from),
        _ => None,
    }
}

/// La salida (o la entrada) de una herramienta: el `CodeOutput` de gpui-m3, que muestra
/// `max` líneas y «Mostrar todo (N líneas más)»; `prefix` pone un `$`, `error` la pinta
/// en rojo.
pub(super) fn output(id: String, text: &str, max: usize, prefix: Option<&str>, error: bool) -> CodeOutput {
    CodeOutput::new(SharedString::from(id), clean(text).to_string())
        .max_lines(max)
        .error(error)
        .show_all_label(show_all)
        .when_some(prefix, |out, prefix| out.prefix(prefix.to_string()))
}

/// El texto de «Mostrar todo» de `CodeOutput` y `DiffView` (gpui-m3 lo trae en inglés).
pub(super) fn show_all(hidden: HiddenContent) -> SharedString {
    match hidden {
        HiddenContent::Lines(n) => tf("pill.code.tools.showAllLines", &[("n", &n)]).into(),
        HiddenContent::Chars(n) => tf("pill.code.tools.showAllChars", &[("n", &n)]).into(),
        _ => crate::i18n::t("pill.code.tools.showAll").into(),
    }
}

/// El texto de los tramos plegados del diff («⋯ N líneas sin cambios»).
pub(super) fn folded(n: usize) -> SharedString {
    tf("pill.code.tools.foldedLines", &[("n", &n)]).into()
}

/// ¿Esta herramienta puede plegarse en una tanda? Solo las terminadas, y no las que tienen
/// presencia propia en la conversación: subagentes (también los de Atic, `atic_delegate`),
/// plan, preguntas, tareas y artefactos.
/// Cuánto se ve abierta una tanda que se cierra en vivo antes de plegarse, y cuánto conserva
/// su contenido mientras se encoge (lo que tarda el resorte espacial en asentarse).
const FOLD_HOLD: f32 = 0.45;
const FOLD_RUN: f32 = 0.7;

pub(super) fn is_groupable(tool: &ToolCall) -> bool {
    tool.result.is_some()
        && !matches!(tool.name.as_str(), "Task" | "Agent" | "ExitPlanMode" | "AskUserQuestion" | "TodoWrite" | "Artifact" | "SendMessage")
        && super::delegate::DelegateTool::of(&tool.name).is_none()
}

/// En qué categoría cuenta una herramienta dentro del resumen de una tanda.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Command,
    Edit,
    Read,
    Web,
    Other,
}

/// El orden en que se nombran las categorías: lo que cambia cosas va antes que lo que mira.
const KINDS: [Kind; 5] = [Kind::Command, Kind::Edit, Kind::Read, Kind::Web, Kind::Other];

fn kind_of(name: &str) -> Kind {
    match name {
        "Bash" | "PowerShell" | "BashOutput" | "KillShell" => Kind::Command,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Kind::Edit,
        "Read" | "Grep" | "Glob" | "LS" => Kind::Read,
        "WebFetch" | "WebSearch" => Kind::Web,
        _ => Kind::Other,
    }
}

/// Cuántas herramientas hay de cada categoría, en el orden de `KINDS`.
fn group_counts(tools: &[&ToolCall]) -> [usize; 5] {
    let mut counts = [0; 5];
    for tool in tools {
        let kind = kind_of(&tool.name);
        if let Some(place) = KINDS.iter().position(|k| *k == kind) {
            counts[place] += 1;
        }
    }
    counts
}

fn kind_label(kind: Kind, n: usize) -> String {
    let (one, many) = match kind {
        Kind::Command => ("pill.code.tools.groupCommand", "pill.code.tools.groupCommands"),
        Kind::Edit => ("pill.code.tools.groupEdit", "pill.code.tools.groupEdits"),
        Kind::Read => ("pill.code.tools.groupRead", "pill.code.tools.groupReads"),
        Kind::Web => ("pill.code.tools.groupWeb", "pill.code.tools.groupWebs"),
        Kind::Other => ("pill.code.tools.groupOther", "pill.code.tools.groupOthers"),
    };
    tf(if n == 1 { one } else { many }, &[("n", &n)])
}

/// «2 comandos · 3 ediciones · 4 lecturas»: las tres primeras categorías con algo y un «…»
/// si quedan más.
fn group_summary(tools: &[&ToolCall]) -> String {
    let counts = group_counts(tools);
    let mut parts: Vec<String> = KINDS.iter().zip(counts).filter(|(_, n)| *n > 0).map(|(kind, n)| kind_label(*kind, n)).collect();
    let more = parts.len() > 3;
    parts.truncate(3);
    let mut text = parts.join(" \u{b7} ");
    if more {
        text.push_str(" \u{b7} \u{2026}");
    }
    text
}

/// Desde cuándo corre el plegado de una tanda que se formó en vivo. Si el turno ya terminó,
/// desde ese momento (`finished_at`, un dato del chat y no de cuándo se dibujó: abrir la
/// conversación a mitad del plegado lo muestra en su punto). Si el agente sigue trabajando,
/// la tanda se acaba de cerrar a la vista: desde ahora.
fn fold_start(busy: bool, finished_at: Option<std::time::Instant>, now: std::time::Instant) -> std::time::Instant {
    match finished_at {
        Some(at) if !busy => at,
        _ => now,
    }
}

impl CodeView {
    /// Una tanda cerrada de herramientas, plegada en una tarjeta («8 acciones · 2 comandos ·
    /// 3 ediciones…») que al abrirse muestra cada herramienta con su propia tarjeta. Se abre
    /// sola si la coincidencia actual de la búsqueda (Ctrl+F) está dentro.
    pub(super) fn tool_group(&self, chat: &Chat, first: usize, last: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let m3 = super::view::expressive();
        let tools: Vec<&ToolCall> = (first..=last)
            .filter_map(|index| match chat.items.get(index) {
                Some(Item::Tool(tool)) => Some(tool),
                _ => None,
            })
            .collect();
        let errors = tools.iter().filter(|tool| tool.is_error).count();
        let id = format!("tools-{}-{first}", chat.key);
        let hit = self.find.as_ref().and_then(|find| find.matches.get(find.current)).is_some_and(|index| (first..=last).contains(index));
        // El cierre del turno: una tanda que se forma en vivo (el agente trabaja o recién
        // terminó, y es de lo último) entra abierta, con las mismas filas que se venían viendo
        // (el relevo no se nota), y a los `FOLD_HOLD` s se pliega con el resorte de la tarjeta.
        // Mientras se encoge conserva su contenido (`FOLD_RUN`), si no se encogería vacía. Las
        // del historial, o con movimiento reducido, llegan plegadas.
        let fold_t = {
            let mut folds = self.group_folds.borrow_mut();
            let now = std::time::Instant::now();
            let live = (chat.busy || chat.finished_at.is_some_and(|at| at.elapsed().as_secs_f32() < 4.)) && last + 8 >= chat.items.len();
            let animate = live && m3 && !gpui_m3::MotionSettings::get(cx).reduced;
            let start = *folds.entry(id.clone()).or_insert_with(|| {
                if animate {
                    let start = fold_start(chat.busy, chat.finished_at, now);
                    // Un cuadro nuevo al terminar la espera, para pasar de abierta a plegada, y
                    // otro al terminar de encogerse. Solo cambia el hilo: se avisa a su sección.
                    let hold = (start + std::time::Duration::from_secs_f32(FOLD_HOLD + 0.02)).saturating_duration_since(now);
                    cx.spawn(async move |this, cx| {
                        let redraw_chat = |view: &mut CodeView, cx: &mut Context<CodeView>| match &view.sections {
                            Some(sections) => sections.chat.update(cx, |_, cx| cx.notify()),
                            None => cx.notify(),
                        };
                        cx.background_executor().timer(hold).await;
                        let _ = this.update(cx, redraw_chat);
                        cx.background_executor().timer(std::time::Duration::from_secs_f32(FOLD_RUN)).await;
                        let _ = this.update(cx, redraw_chat);
                    })
                    .detach();
                    start
                } else {
                    now - std::time::Duration::from_secs(60)
                }
            });
            now.duration_since(start).as_secs_f32()
        };
        let auto_open = fold_t < FOLD_HOLD;
        // Plegarla mientras se ve abierta sola la deja plegada (`fold_bar::is_open`).
        let open = hit || super::fold_bar::is_open(&self.expanded, &id, auto_open);
        // Abierta: la cabecera flotante la pliega desde cualquier altura (`fold_bar.rs`).
        let fold = open.then(|| {
            super::fold_bar::Fold::new(id.clone(), format!("{} \u{b7} {}", tf("pill.code.tools.group", &[("n", &tools.len())]), group_summary(&tools)))
        });
        let keep_body = fold_t < FOLD_HOLD + FOLD_RUN;
        let status: AnyElement = if m3 {
            StatusMark::new(SharedString::from(format!("{id}-mark")), if errors > 0 { Status::Failed } else { Status::Done }).size(px(16.)).into_any_element()
        } else if errors > 0 {
            Icon::new("x").size(px(13.)).color(t.bad).into_any_element()
        } else {
            Icon::new("check").size(px(13.)).color(t.ok).into_any_element()
        };
        let header = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .min_w(px(0.))
            .text_size(px(12.5))
            .child(div().size(px(16.)).flex_none().flex().items_center().justify_center().child(status))
            .child(div().flex_none().map(|el| if m3 { el.type_emphasized(type_scale::LABEL_MEDIUM) } else { el.font_weight(FontWeight::SEMIBOLD) }).child(tf("pill.code.tools.group", &[("n", &tools.len())])))
            .child(div().min_w(px(0.)).truncate().text_color(t.muted).child(group_summary(&tools)))
            .when(errors > 0, |el| el.child(div().flex_none().text_color(t.bad).child(tf("pill.code.tools.groupErrors", &[("n", &errors)]))));
        // Abrir o cerrar deja la vista quieta: la tarjeta crece y se encoge hacia abajo.
        let key = chat.key.clone();
        let toggle = move |view: &mut CodeView, id: &String, open: bool, cx: &mut Context<CodeView>| {
            view.hold_scroll(&key, first, !open);
            super::fold_bar::set_open(&mut view.expanded, id, open);
            cx.notify();
        };
        let mut body = div().flex().flex_col().gap(px(8.));
        if open || keep_body {
            // Las herramientas y el razonamiento entre ellas, en su orden.
            for index in first..=last {
                match chat.items.get(index) {
                    Some(Item::Tool(tool)) => body = body.child(self.tool_m3(tool, cx)),
                    Some(item @ Item::Thinking(_)) if !chat.hidden(index) => body = body.child(self.item(chat, index, item, false, false, cx)),
                    _ => {}
                }
            }
            // Abajo, para plegarla sin volver a subir hasta su encabezado.
            let (fold, fold_id) = (toggle.clone(), id.clone());
            body = body.child(fold_foot(SharedString::from(format!("{id}-fold")), cx.listener(move |view, _: &ClickEvent, _, cx| fold(view, &fold_id, false, cx))));
        }
        let (flip_toggle, flip_id) = (toggle.clone(), id.clone());
        let flip = cx.listener(move |view, open: &bool, _, cx| flip_toggle(view, &flip_id, *open, cx));
        if !m3 {
            let card_id = id.clone();
            let card = flat_card(&card_id, header, body, None, open, false, cx.listener(move |view, _: &ClickEvent, _, cx| toggle(view, &id, !open, cx)));
            return super::fold_bar::track(card, fold, super::fold_bar::HEAD);
        }
        let card = ExpandableCard::new(SharedString::from(format!("tool-{id}")))
            .open(open)
            .header(header)
            .on_toggle(move |open, window, cx| flip(&open, window, cx))
            .child(body)
            .into_any_element();
        super::fold_bar::track(card, fold, super::fold_bar::HEAD)
    }

    /// La tarjeta de una herramienta, en los tres estilos: el mismo contenido (estado,
    /// objetivo que abre el archivo, detalle, salida) y, en Formal y Glass, su propio
    /// contenedor y etiquetas en vez de los de M3.
    pub(super) fn tool_m3(&self, tool: &ToolCall, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let m3 = super::view::expressive();
        // Una etiqueta del detalle («todas», «3 cambios», «en segundo plano»).
        let badge = |tone: Tone, text: String| -> AnyElement {
            if m3 {
                Badge::tonal(tone, text).into_any_element()
            } else {
                div().flex_none().px(px(7.)).py(px(1.)).rounded(px(8.)).bg(t.hover).text_size(px(11.)).text_color(t.muted).child(text).into_any_element()
            }
        };
        let mono = gpui_m3::theme::MONO_FONT_FAMILY;
        let (verb, target, open_by_default, tonal) = describe(tool);
        let fold_label = if target.is_empty() { verb.clone() } else { format!("{verb} {target}") };
        let input = tool.input.clone().unwrap_or(Value::Null);
        let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let todo = tool.name == "TodoWrite";

        // La herramienta espera un permiso (`toolUseID` de la solicitud).
        let waiting = self.active_chat().is_some_and(|c| c.permissions.iter().any(|p| p.tool_use_id.as_deref() == Some(tool.id.as_str())));
        // En Expressive, la marca de estado de M3 (espera, hecha, fallida). Corriendo, el hueco
        // de la capa de indicadores: la marca se desmonta mientras tanto, así que al terminar
        // aparece quieta, sin el cambio de forma (con herramientas seguidas, no se anima).
        let mark = |status: Status| StatusMark::new(SharedString::from(format!("{}-mark", tool.id)), status).size(px(16.)).into_any_element();
        let status: AnyElement = match (&tool.result, tool.is_error) {
            (None, _) if waiting && m3 => mark(Status::Waiting),
            (None, _) if waiting => Icon::new("shield").size(px(13.)).color(t.accent).into_any_element(),
            // Trabajando: la figura de M3 en Expressive; en Formal y Glass, el punto ámbar.
            // En la capa de indicadores (`spinners.rs`): girar no rehace el hilo.
            (None, _) if m3 => super::spinners::slot(14.).into_any_element(),
            (None, _) => gpui::svg().path("icons/circle-dot.svg").size(px(13.)).text_color(t.warn).into_any_element(),
            // Sin el salto al terminar: a 60 cuadros por segundo, con herramientas seguidas,
            // redibujaba la ventana entera casi sin parar.
            (Some(_), error) if m3 => mark(if error { Status::Failed } else { Status::Done }),
            (Some(_), true) => Icon::new("x").size(px(13.)).color(t.bad).into_any_element(),
            (Some(_), false) => Icon::new("check").size(px(13.)).color(t.ok).into_any_element(),
        };
        // La fallida va en el contenedor de error: lo secundario sale de su color de contenido
        // (`muted` no contrasta sobre él). Lo tenue va en `muted`: `faint` (outline) no llega a
        // 4,5:1 como texto en claro.
        let failed = m3 && tool.is_error;
        let muted = if failed { gpui_m3::Theme::of(cx).on_error_container.opacity(0.85) } else { t.muted };
        let dim = |text: String| div().min_w(px(0.)).truncate().text_color(muted).child(text);
        let mut meta = div().flex_1().min_w(px(0.)).overflow_hidden().flex().items_center().gap(px(6.));
        match tool.name.as_str() {
            "Read" => {
                if let Some(range) = read_range(&input) {
                    meta = meta.child(dim(range));
                }
            }
            "NotebookEdit" => {
                let mode = field("edit_mode");
                if !mode.is_empty() {
                    meta = meta.child(badge(Tone::Secondary, mode));
                }
            }
            "Edit" | "MultiEdit" | "Write" => {
                if input.get("replace_all").and_then(Value::as_bool).unwrap_or(false) {
                    meta = meta.child(badge(Tone::Secondary, crate::i18n::t("pill.code.tools.all").into()));
                }
                if let Some(n) = input.get("edits").and_then(Value::as_array).map(Vec::len) {
                    meta = meta.child(badge(Tone::Secondary, tf("pill.code.tools.changes", &[("n", &n)])));
                }
                if let Some(stats) = super::edits::edit_stats(&tool.name, &input) {
                    let (added, removed) = (stats.added, stats.removed);
                    meta = meta
                        .child(div().font_family(mono).text_size(px(11.5)).text_color(t.ok).child(format!("+{added}")))
                        .when(removed > 0 || tool.name != "Write", |el| {
                            el.child(div().font_family(mono).text_size(px(11.5)).text_color(t.bad).child(format!("\u{2212}{removed}")))
                        });
                }
            }
            "Bash" | "PowerShell" => {
                // Lo escribiste tú con `!` en la terminal de Claude Code.
                if super::chat::is_bang(tool) {
                    meta = meta.child(badge(Tone::Secondary, crate::i18n::t("pill.code.tools.byYou").into()));
                }
                if input.get("run_in_background").and_then(Value::as_bool).unwrap_or(false) {
                    meta = meta.child(badge(Tone::Tertiary, crate::i18n::t("pill.code.tools.background").into()));
                }
            }
            "Grep" | "Glob" => {
                let parts: Vec<String> = [base_name(&field("path")), field("glob"), field("type")].into_iter().filter(|p| !p.is_empty()).collect();
                if !parts.is_empty() {
                    meta = meta.child(dim(parts.join(" · ")));
                }
            }
            "Task" | "Agent" => {
                let description = field("description");
                if !description.is_empty() {
                    meta = meta.child(dim(description));
                }
                if tool.child_total > 0 {
                    meta = meta.child(badge(Tone::Secondary, tf("pill.code.tools.toolCount", &[("n", &tool.child_total)])));
                }
            }
            "Artifact" => {
                // Publicado: «Abrir» lo lleva al navegador sin desplegar la tarjeta.
                let url = tool.input.as_ref().filter(|i| artifact_is_publish(Some(i))).and_then(|_| tool.result.as_deref()).and_then(artifact_url);
                if let Some(url) = url {
                    meta = meta.child(div().flex_none().ml_auto().on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(
                        Button::new(SharedString::from(format!("{}-open", tool.id)), crate::i18n::t("pill.code.tools.open")).text().icon("export").on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url);
                        })),
                    ));
                }
            }
            "TodoWrite" => {
                let list = super::view::todos(tool);
                let done = list.iter().filter(|(_, s)| s == "completed").count();
                meta = meta.child(dim(format!("{done}/{}", list.len())));
            }
            _ => {}
        }
        // El objetivo lleva en su globito la ruta, el comando o la URL completos; si es
        // un archivo, un clic lo abre en el visor (sin desplegar la tarjeta).
        let file = target_file(tool);
        let has_target = !target.is_empty();
        let target_el = div()
            .id(SharedString::from(format!("{}-target", tool.id)))
            .flex_shrink(1.)
            .min_w(px(0.))
            .truncate()
            .font_family(mono)
            .text_size(px(12.))
            .text_color(muted)
            .when_some(target_tip(tool), |el, tip| el.tooltip(crate::hover::tip_text(clip_tip(&tip).into())))
            .when_some(file.clone(), |el, path| {
                el.cursor_pointer()
                    .hover(|el| el.text_color(t.accent))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.open_doc(path.clone(), false, cx);
                    }))
            })
            .child(target);
        let header = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .min_w(px(0.))
            .text_size(px(12.5))
            .child(div().size(px(16.)).flex_none().flex().items_center().justify_center().child(status))
            .child(div().flex_none().map(|el| if m3 { el.type_emphasized(type_scale::LABEL_MEDIUM) } else { el.font_weight(FontWeight::SEMIBOLD) }).child(verb))
            .when(has_target, |el| el.child(target_el))
            .child(meta);

        // El detalle de cada herramienta.
        let id = tool.id.clone();
        let result = tool.result.clone().unwrap_or_default();
        let mut body = div().flex().flex_col().gap(px(8.));
        let mut shows_result = true;
        match tool.name.as_str() {
            // Una imagen leída: la imagen misma (el resultado de texto viene vacío) y un
            // clic la abre en el panel.
            "Read" if file.as_deref().is_some_and(|p| super::editor::is_image(p) && p.is_file()) => {
                let path = file.clone().unwrap_or_default();
                let open = path.clone();
                body = body.child(
                    div()
                        .id(SharedString::from(format!("{id}-img")))
                        .h(px(220.))
                        .max_w(px(360.))
                        .rounded(px(12.))
                        .overflow_hidden()
                        .cursor_pointer()
                        .child(
                            gpui::img(path.clone())
                                .id(SharedString::from(format!("{id}-img-anim")))
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain)
                                .with_fallback(|| div().into_any_element()),
                        )
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.open_doc(open.clone(), false, cx))),
                );
                shows_result = false;
            }
            "Read" => {
                body = body.child(if tool.is_error && !result.trim().is_empty() {
                    self.tool_error(&format!("{id}-e"), &result, muted, cx)
                } else {
                    output(format!("{id}-r"), &result, 12, None, false).into_any_element()
                })
            }
            "NotebookEdit" => {
                body = body.child(output(format!("{id}-nb"), &field("new_source"), 16, None, false));
                shows_result = false;
            }
            "Edit" | "MultiEdit" | "Write" => {
                body = body.child(super::view::tool_input(tool));
                shows_result = false;
            }
            "Bash" | "PowerShell" => {
                body = body.child(output(format!("{id}-c"), &field("command"), 8, Some("$"), false));
                if !result.is_empty() {
                    body = body.child(if tool.is_error && !result.trim().is_empty() {
                        self.tool_error(&format!("{id}-e"), &result, muted, cx)
                    } else {
                        output(format!("{id}-r"), &result, 16, None, false).into_any_element()
                    });
                }
            }
            "Grep" | "Glob" => {
                body = body.child(if tool.is_error && !result.trim().is_empty() {
                    self.tool_error(&format!("{id}-e"), &result, muted, cx)
                } else {
                    output(format!("{id}-r"), &result, 20, None, tool.is_error).into_any_element()
                });
            }
            "WebFetch" => {
                let prompt = field("prompt");
                body = body
                    .when(!prompt.is_empty(), |el| el.child(div().text_color(t.muted).child(prompt)))
                    .child(if tool.is_error && !result.trim().is_empty() {
                        self.tool_error(&format!("{id}-e"), &result, muted, cx)
                    } else {
                        output(format!("{id}-r"), &result, 16, None, false).into_any_element()
                    });
            }
            "WebSearch" | "ListAgents" => {
                body = body.child(if tool.is_error && !result.trim().is_empty() {
                    self.tool_error(&format!("{id}-e"), &result, muted, cx)
                } else {
                    output(format!("{id}-r"), &result, 16, None, false).into_any_element()
                });
            }
            "Task" | "Agent" => {
                body = body.child(if tool.is_error && !result.trim().is_empty() {
                    self.tool_error(&format!("{id}-e"), &result, muted, cx)
                } else {
                    super::view::markdown(&format!("{id}-md"), clean(&result), self.path_lookup(false), cx)
                });
            }
            "TodoWrite" => {
                body = body.child(super::view::todo_rows(&super::view::todos(tool)));
                shows_result = false;
            }
            "ExitPlanMode" => {
                let plan = field("plan");
                body = body.child(super::view::markdown(&format!("{id}-plan"), &plan, self.path_lookup(false), cx));
                let (copy_plan, save_plan) = (plan.clone(), plan.clone());
                body = body.child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(plan_button(SharedString::from(format!("{id}-plan-copy")), crate::i18n::t("pill.code.permissions.planCopy"), cx.listener(move |view, _: &ClickEvent, _, cx| view.copy_plan(&copy_plan, cx))))
                        .child(plan_button(SharedString::from(format!("{id}-plan-save")), crate::i18n::t("pill.code.permissions.planSave"), cx.listener(move |view, _: &ClickEvent, _, cx| view.save_plan(save_plan.clone(), cx)))),
                );
                shows_result = false;
            }
            "Artifact" => {
                if !result.is_empty() {
                    body = body.child(if tool.is_error && !result.trim().is_empty() {
                        self.tool_error(&format!("{id}-e"), &result, muted, cx)
                    } else {
                        output(format!("{id}-r"), &result, 12, None, false).into_any_element()
                    });
                }
            }
            "AskUserQuestion" => {
                body = if tool.is_error && !result.trim().is_empty() {
                    body.child(self.tool_error(&format!("{id}-e"), &result, muted, cx))
                } else {
                    body.when(!result.is_empty(), |el| el.child(div().text_color(t.muted).child(clean(&result).to_string())))
                };
            }
            _ => {
                if !input.is_null() {
                    let json = serde_json::to_string_pretty(&input).unwrap_or_default();
                    body = body.child(output(format!("{id}-i"), &json, 16, None, false));
                }
                // La salida de un MCP suele ser un JSON de una sola línea: indentado, se
                // corta por líneas, y uno enorme sin saltos se corta por largo. Si falló,
                // el error va formateado (título rojo, párrafos y detalles).
                if !result.is_empty() {
                    body = body.child(if tool.is_error && !result.trim().is_empty() {
                        self.tool_error(&format!("{id}-e"), &result, muted, cx)
                    } else {
                        output(format!("{id}-r"), &result, 16, None, false).json(true).max_chars(2000).into_any_element()
                    });
                }
            }
        }
        if tool.is_error && !shows_result && !result.is_empty() {
            body = body.child(self.tool_error(&format!("{id}-e"), &result, muted, cx));
        }

        // Las que abren solas siguen así hasta que el usuario las pliega (`fold_bar::is_open`).
        let open = todo || super::fold_bar::is_open(&self.expanded, &id, open_by_default);
        let fold = (open && !todo).then(|| super::fold_bar::Fold::new(id.clone(), fold_label));
        // Con mucho contenido, «Plegar» también al pie, como en las tandas.
        if open && !todo && body_lines(tool) >= LONG_BODY {
            let fold_id = id.clone();
            body = body.child(fold_foot(SharedString::from(format!("{id}-fold")), cx.listener(move |view, _: &ClickEvent, _, cx| view.fold_card(&fold_id, cx))));
        }
        let toggle = id.clone();
        let flip = cx.listener(move |view, open: &bool, _, cx| {
            super::fold_bar::set_open(&mut view.expanded, &toggle, *open);
            cx.notify();
        });
        // Un subagente trabajando muestra sus últimas cinco herramientas bajo la cabecera.
        let under = (matches!(tool.name.as_str(), "Task" | "Agent") && tool.result.is_none() && !tool.children.is_empty()).then(|| {
            let skip = tool.children.len().saturating_sub(RECENT_CHILDREN);
            div().px(px(14.)).pb(px(10.)).flex().flex_wrap().gap(px(6.)).children(tool.children[skip..].iter().enumerate().map(|(n, name)| {
                div()
                    .id(SharedString::from(format!("{id}-child-{n}")))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(8.))
                    .bg(t.hover)
                    .font_family(mono)
                    .text_size(px(11.))
                    .text_color(t.muted)
                    .child(name.clone())
            }))
        });
        if !m3 {
            let card_id = id.clone();
            let card = flat_card(&card_id, header, body, under, open, todo, cx.listener(move |view, _: &ClickEvent, _, cx| {
                super::fold_bar::set_open(&mut view.expanded, &id, !open);
                cx.notify();
            }));
            return super::fold_bar::track(card, fold, super::fold_bar::HEAD);
        }
        let mut card = ExpandableCard::new(SharedString::from(format!("tool-{id}")))
            .open(open)
            .fixed(todo)
            .error(failed)
            .header(header)
            .on_toggle(move |open, window, cx| flip(&open, window, cx))
            .child(body);
        if tonal {
            card = card.tone(Tone::Secondary);
        }
        if let Some(under) = under {
            card = card.under(under);
        }
        super::fold_bar::track(card.into_any_element(), fold, super::fold_bar::HEAD)
    }
}

/// Un botón de texto dentro de una tarjeta de herramienta (copiar o guardar el plan). En
/// Formal y Glass lleva el acento: sobre el fondo de la tarjeta es el color que ya
/// contrasta en cada modo.
fn plan_button(id: SharedString, label: &'static str, on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static) -> AnyElement {
    if super::view::expressive() {
        return Button::new(id, label).text().on_click(on_click).into_any_element();
    }
    let tokens = t();
    div()
        .id(id)
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(tokens.r_btn.min(14.)))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(tokens.accent)
        .hover(|el| el.bg(tokens.hover))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}

/// «Plegar» al pie de una tarjeta abierta (una tanda, una herramienta o un razonamiento
/// largos): se pliega sin volver a subir hasta la cabecera.
pub(super) fn fold_foot(id: SharedString, on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static) -> AnyElement {
    let t = t();
    div()
        .flex()
        .child(
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(26.))
                .px(px(8.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(t.muted)
                .hover(|el| el.bg(t.hover).text_color(t.text))
                .on_click(on_click)
                .child(gpui::svg().path("icons/chevron-up.svg").size(px(13.)).text_color(t.muted))
                .child(crate::i18n::t("pill.code.view.collapse")),
        )
        .into_any_element()
}

/// Desde cuántas líneas una tarjeta abierta lleva «Plegar» al pie.
pub(super) const LONG_BODY: usize = 12;

/// Cuántas líneas muestra, más o menos, el detalle abierto de una herramienta, con el tope de
/// cada salida antes de «Mostrar todo».
fn body_lines(tool: &ToolCall) -> usize {
    let input = tool.input.clone().unwrap_or(Value::Null);
    let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let result = clean(tool.result.as_deref().unwrap_or_default());
    let lines = |text: &str, max: usize| line_count(text).min(max);
    match tool.name.as_str() {
        "Read" => lines(result, 12),
        "NotebookEdit" => lines(&field("new_source"), 16),
        "Edit" | "MultiEdit" | "Write" => super::edits::edit_stats(&tool.name, &input).map_or(0, |stats| stats.added + stats.removed),
        "Bash" | "PowerShell" => lines(&field("command"), 8) + lines(result, 16),
        "Grep" | "Glob" => lines(result, 20),
        "Task" | "Agent" | "AskUserQuestion" => line_count(result),
        "ExitPlanMode" => line_count(&field("plan")),
        "TodoWrite" => 0,
        _ => {
            let json = if input.is_null() { String::new() } else { serde_json::to_string_pretty(&input).unwrap_or_default() };
            lines(&json, 16) + lines(result, 16)
        }
    }
}

/// La tarjeta de una herramienta en Formal y Glass: con borde, la cabecera se toca para
/// abrirla o cerrarla (la lista de tareas queda siempre abierta) y el detalle va debajo.
pub(super) fn flat_card(
    id: &str,
    header: gpui::Div,
    body: gpui::Div,
    under: Option<gpui::Div>,
    open: bool,
    fixed: bool,
    toggle: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let t = t();
    let radius = t.r_ctl.max(8.).min(14.);
    let inner = px(radius - 1.);
    let alone = !open && under.is_none();
    div()
        .rounded(px(radius))
        .border_1()
        .border_color(t.border)
        .bg(t.raised)
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .id(SharedString::from(format!("tool-{id}")))
                .map(|el| if alone { el.rounded(inner) } else { el.rounded_t(inner) })
                .min_h(px(40.))
                .px(px(14.))
                .py(px(9.))
                .flex()
                .items_center()
                .gap(px(10.))
                .when(!fixed, |el| el.cursor_pointer().hover(|el| el.bg(t.hover)).on_click(toggle))
                .child(div().flex_1().min_w(px(0.)).child(header))
                .when(!fixed, |el| {
                    el.child(
                        gpui::svg()
                            .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                            .size(px(13.))
                            .flex_none()
                            .text_color(t.faint),
                    )
                }),
        )
        .children(under)
        .when(open, |el| el.child(div().px(px(12.)).pb(px(12.)).pt(px(2.)).child(body)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clip_tip_recorta_lineas_y_caracteres() {
        assert_eq!(clip_tip("ls -la"), "ls -la");
        let largo = (1..=20).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        assert_eq!(clip_tip(&largo), "1\n2\n3\n4\n5\n6\n7\n8\u{2026}");
        let ancho = "x".repeat(1000);
        let r = clip_tip(&ancho);
        assert_eq!(r.chars().count(), 601);
        assert!(r.ends_with('\u{2026}'));
        let ocho = (0..8).map(|_| "a").collect::<Vec<_>>().join("\n");
        assert_eq!(clip_tip(&ocho), ocho);
        // Una línea que llena el tope justo y otra después: antes la pill se caía.
        let lleno = format!("{}\nsigue", "x".repeat(600));
        assert!(clip_tip(&lleno).ends_with('\u{2026}'));
    }

    #[test]
    fn el_rango_de_read_cuenta_desde_el_offset_inclusive() {
        // Antes decía L10–60 para 50 líneas: la última es offset + limit - 1.
        assert_eq!(read_range(&json!({ "offset": 10, "limit": 50 })).as_deref(), Some("L10\u{2013}59"));
        // Solo `limit`: desde la primera.
        assert_eq!(read_range(&json!({ "limit": 100 })).as_deref(), Some("L1\u{2013}100"));
        assert_eq!(read_range(&json!({ "offset": 25 })).as_deref(), Some("L25+"));
        assert_eq!(read_range(&json!({ "offset": 0, "limit": 0 })), None);
        assert_eq!(read_range(&json!({ "file_path": "a.rs" })), None);
        // Números como texto o con decimales.
        assert_eq!(read_range(&json!({ "offset": "3", "limit": 2.0 })).as_deref(), Some("L3\u{2013}4"));
    }

    #[test]
    fn el_globito_y_el_clic_del_objetivo() {
        let tool = |name: &str, input: Value| ToolCall::new("t".into(), name.into(), Some(input));
        let read = tool("Read", json!({ "file_path": r"C:\repo\src\main.rs" }));
        assert_eq!(target_tip(&read).as_deref(), Some(r"C:\repo\src\main.rs"));
        assert_eq!(target_file(&read), Some(std::path::PathBuf::from(r"C:\repo\src\main.rs")));
        let bash = tool("Bash", json!({ "command": "cargo test", "description": "Corre los tests" }));
        assert_eq!(target_tip(&bash).as_deref(), Some("cargo test"));
        assert_eq!(target_file(&bash), None);
        let fetch = tool("WebFetch", json!({ "url": "https://example.com/a" }));
        assert_eq!(target_tip(&fetch).as_deref(), Some("https://example.com/a"));
        assert_eq!(target_file(&fetch), None);
        assert_eq!(target_tip(&tool("NotebookEdit", json!({ "notebook_path": "n.ipynb" }))).as_deref(), Some("n.ipynb"));
        assert_eq!(target_tip(&tool("Grep", json!({ "pattern": "x" }))), None);
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn el_plegado_corre_desde_el_fin_del_turno_y_no_desde_que_se_dibujo() {
        let now = std::time::Instant::now();
        let finished = now - std::time::Duration::from_millis(300);
        // Terminó el turno hace 0,3 s y la tanda se dibuja recién ahora (se abrió la
        // conversación): el plegado va en su punto, no empieza de nuevo.
        assert_eq!(fold_start(false, Some(finished), now), finished);
        // Con el agente trabajando, `finished_at` es del turno anterior: la tanda se cerró ahora.
        assert_eq!(fold_start(true, Some(finished), now), now);
        assert_eq!(fold_start(true, None, now), now);
    }

    fn done(name: &str) -> ToolCall {
        let mut tool = ToolCall::new("t".into(), name.into(), Some(json!({})));
        tool.result = Some(String::new());
        tool
    }

    #[test]
    fn solo_se_pliegan_las_terminadas_y_comunes() {
        assert!(is_groupable(&done("Bash")));
        assert!(is_groupable(&done("mcp__atic__capture")));
        let running = ToolCall::new("t".into(), "Bash".into(), None);
        assert!(!is_groupable(&running));
        for name in ["Task", "Agent", "ExitPlanMode", "AskUserQuestion", "TodoWrite", "Artifact", "mcp__atic__atic_delegate", "atic · atic_prompt"] {
            assert!(!is_groupable(&done(name)), "{name} va suelta");
        }
    }

    #[test]
    fn plegar_al_pie_solo_con_mucho_contenido() {
        let mut short = done("Bash");
        short.input = Some(json!({ "command": "ls" }));
        short.result = Some("a\nb".into());
        assert!(body_lines(&short) < LONG_BODY);
        // Un comando con 40 líneas de salida: se ven 16 antes de «Mostrar todo», con «Plegar» al pie.
        let mut long = short.clone();
        long.result = Some((0..40).map(|n| n.to_string()).collect::<Vec<_>>().join("\n"));
        assert_eq!(body_lines(&long), 17);
        assert!(body_lines(&long) >= LONG_BODY);
        assert_eq!(body_lines(&done("TodoWrite")), 0);
    }

    #[test]
    fn el_resumen_cuenta_por_categoria_en_orden() {
        let tools = [done("Read"), done("Bash"), done("Edit"), done("Grep"), done("Write"), done("WebFetch"), done("Extra")];
        let refs: Vec<&ToolCall> = tools.iter().collect();
        // comandos, ediciones, lecturas, web, otras
        assert_eq!(group_counts(&refs), [1, 2, 2, 1, 1]);
        assert_eq!(kind_of("PowerShell"), Kind::Command);
        assert_eq!(kind_of("mcp__x__y"), Kind::Other);
    }
}
