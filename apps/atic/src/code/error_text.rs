//! El formato legible de los errores de herramientas y subagentes (`tools.rs`,
//! `subagents.rs`, `peers.rs`): el volcado crudo (con `\n` literales y el esquema
//! JSON en una sola línea) se muestra como título rojo, párrafos secundarios y,
//! si hay esquema o es largo, un plegable «Ver detalles» con «Copiar error»
//! (copia el texto original, sin formatear).

use std::ops::Range;

use gpui::{AnyElement, ClickEvent, Context, FontWeight, HighlightStyle, SharedString, StyledText, div, prelude::*, px};
use gpui_m3::{Button, ButtonSize, ButtonVariant};

use super::CodeView;
use super::style::t;
use crate::i18n::t as tr;

/// Desde cuántos caracteres un objeto o arreglo incrustado cuenta como
/// «esquema/datos» para el bloque de detalles.
const JSON_MIN: usize = 200;
/// El título se corta aquí, con «…», y lo que sobra va a los detalles.
const TITLE_MAX: usize = 160;
/// Cuántos párrafos se ven sin abrir «Ver detalles».
const VISIBLE_PARAS: usize = 7;
/// El ancho al que se parte un esquema que no parsea como JSON.
const WRAP_WIDTH: usize = 100;

/// Un error ya formateado: título, párrafos visibles y, detrás del plegable, el
/// resto del texto (`overflow`) y el esquema o los datos (`schema`).
pub struct FormattedError {
    pub title: String,
    pub body: Vec<String>,
    pub overflow: Option<String>,
    pub schema: Option<String>,
}

impl FormattedError {
    pub fn needs_details(&self) -> bool {
        self.overflow.is_some() || self.schema.is_some()
    }
}

/// El error `raw` en su forma legible, en este orden: des-escapar, título,
/// esquema JSON y párrafos (ver el encargo).
pub fn format_error(raw: &str) -> FormattedError {
    let text = maybe_unescape(raw);
    let (body_text, schema) = extract_schema(&text);
    let mut lines = body_text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect::<Vec<_>>();
    // Sin texto (un JSON puro, por ejemplo): el título sale de lo primero que haya.
    if lines.is_empty() {
        let first = schema.as_deref().and_then(|s| s.lines().next()).unwrap_or_else(|| text.lines().next().unwrap_or_default());
        lines.push(first.trim().to_string());
    }
    let (title, cut) = clip_title(&lines[0]);
    let mut body = lines[1..].to_vec();
    let overflow_body = (body.len() > VISIBLE_PARAS).then(|| body.split_off(VISIBLE_PARAS).join("\n"));
    // Lo que se cortó del título no se pierde: abre los detalles.
    let overflow = match (cut, overflow_body) {
        (Some(tail), Some(rest)) => Some(format!("{tail}\n{rest}")),
        (Some(tail), None) => Some(tail),
        (None, rest) => rest,
    };
    FormattedError { title, body, overflow, schema }
}

/// Si el texto trae secuencias literales de dos caracteres (`\n`, `\"`, `\t`,
/// `\\`) y casi ningún salto real, las convierte en sus caracteres; si no, lo
/// deja como está (un texto con saltos reales no se toca).
fn maybe_unescape(raw: &str) -> String {
    // El marcador para no confundir `\\` (barra escapada) con `\n` (salto).
    const ESC: char = '\u{E000}';
    let literal = raw.matches("\\n").count();
    if literal == 0 {
        return raw.to_string();
    }
    let real = raw.matches('\n').count();
    if real > 0 && literal <= real {
        return raw.to_string();
    }
    raw.replace("\\\\", &ESC.to_string()).replace("\\n", "\n").replace("\\t", "\t").replace("\\\"", "\"").replace(ESC, "\\")
}

/// El primer objeto o arreglo largo del texto sale del cuerpo y va a los
/// detalles: indentado si parsea como JSON, partido en líneas si no.
fn extract_schema(text: &str) -> (String, Option<String>) {
    let mut cursor = 0;
    while let Some((start, end)) = next_balanced(text, cursor) {
        let span = &text[start..end];
        if span.chars().count() > JSON_MIN {
            let detail = match serde_json::from_str::<serde_json::Value>(span) {
                Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| span.to_string()),
                Err(_) => wrap_text(span, WRAP_WIDTH),
            };
            let mut body = text[..start].trim_end().to_string();
            let tail = text[end..].trim_start();
            if !tail.is_empty() {
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(tail);
            }
            return (body, Some(detail));
        }
        cursor = end;
    }
    (text.to_string(), None)
}

/// Desde `cursor`, el primer `{…}` o `[…]` balanceado (respetando cadenas y
/// escapes), como índices de byte. `None` si no hay ninguno.
fn next_balanced(text: &str, cursor: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut start = cursor;
    while start < bytes.len() {
        while start < bytes.len() && bytes[start] != b'{' && bytes[start] != b'[' {
            start += 1;
        }
        if start >= bytes.len() {
            return None;
        }
        if let Some(end) = match_close(bytes, start) {
            return Some((start, end));
        }
        start += 1;
    }
    None
}

/// Dónde cierra lo que abre en `start` (exclusivo), o `None` si no balancea.
fn match_close(bytes: &[u8], start: usize) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    let (mut in_string, mut escaped) = (false, false);
    let mut i = start;
    while i < bytes.len() {
        let byte = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == b'{' || byte == b'[' {
            stack.push(if byte == b'{' { b'}' } else { b']' });
        } else if byte == b'}' || byte == b']' {
            if stack.pop() != Some(byte) {
                return None;
            }
            if stack.is_empty() {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// `text` en líneas de como mucho `width` caracteres, cortando por espacios,
/// comas o dos puntos (o a la fuerza en una palabra larguísima).
fn wrap_text(text: &str, width: usize) -> String {
    let mut out = String::new();
    for line in text.split('\n') {
        out.push_str(&wrap_line(line, width));
        out.push('\n');
    }
    // Sin el salto final de más.
    let _ = out.pop();
    out
}

fn wrap_line(line: &str, width: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= width {
        return line.to_string();
    }
    let mut out = String::new();
    let mut start = 0;
    while start < chars.len() {
        if chars.len() - start <= width {
            out.extend(chars[start..].iter());
            break;
        }
        let mut cut = start + width;
        while cut > start && !matches!(chars[cut], ' ' | ',' | ';' | ':') {
            cut -= 1;
        }
        if cut == start {
            cut = start + width;
        }
        let mut end = cut;
        while end > start && chars[end - 1] == ' ' {
            end -= 1;
        }
        out.extend(chars[start..end].iter());
        out.push('\n');
        start = cut;
        while start < chars.len() && chars[start] == ' ' {
            start += 1;
        }
    }
    out
}

/// El título con como mucho `TITLE_MAX` caracteres, cortado con «…»; lo
/// segundo es lo que se cortó (para los detalles), o `None` si cupo entero.
fn clip_title(title: &str) -> (String, Option<String>) {
    if title.chars().count() <= TITLE_MAX {
        return (title.to_string(), None);
    }
    let end = title.char_indices().nth(TITLE_MAX).map(|(i, _)| i).unwrap_or(title.len());
    let head = title[..end].trim_end().to_string();
    let tail = title[end..].trim().to_string();
    (format!("{head}…"), (!tail.is_empty()).then_some(tail))
}

/// El título sin sus backticks y los rangos (en bytes) de lo que iba entre
/// ellos, para resaltarlo como código en línea. Sin cierre, se deja como está.
fn strip_code_ticks(title: &str) -> (String, Vec<Range<usize>>) {
    let parts: Vec<&str> = title.split('`').collect();
    if parts.len() % 2 == 0 {
        return (title.to_string(), Vec::new());
    }
    let mut shown = String::with_capacity(title.len());
    let mut ranges = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 1 {
            let start = shown.len();
            shown.push_str(part);
            if start < shown.len() {
                ranges.push(start..shown.len());
            }
        } else {
            shown.push_str(part);
        }
    }
    (shown, ranges)
}

impl CodeView {
    /// Un error de herramienta legible: el título en rojo (con el código en
    /// línea resaltado), los párrafos en texto secundario y, si hay esquema o
    /// es largo, el plegable «Ver detalles» con «Copiar error» (copia el texto
    /// original). `muted` es el secundario de quien llama (sobre el contenedor
    /// de error si la tarjeta falló).
    pub(super) fn tool_error(&self, id: &str, raw: &str, muted: gpui::Hsla, cx: &mut Context<Self>) -> AnyElement {
        let FormattedError { title, body, overflow, schema } = format_error(raw);
        let original = raw.to_string();
        let t = t();
        let m3 = super::view::expressive();
        let error_color = if m3 { gpui_m3::Theme::of(cx).error } else { t.bad };

        // El título, con lo que iba entre backticks resaltado como código.
        let (shown, ranges) = strip_code_ticks(&title);
        let tint = error_color.opacity(0.12);
        let styled = StyledText::new(shown).with_highlights(
            ranges.into_iter().map(|range| (range, HighlightStyle { background_color: Some(tint), ..Default::default() })).collect::<Vec<_>>(),
        );
        let copy: AnyElement = if m3 {
            let copy_text = original.clone();
            Button::new(SharedString::from(format!("{id}-copy")), tr("pill.code.toolError.copy"))
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Tiny)
                .icon("copy")
                .label_on_hover(true)
                .confirm(tr("pill.code.view.copied"), std::time::Duration::from_millis(1400))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text.clone()));
                })
                .into_any_element()
        } else {
            let copy_text = original.clone();
            div()
                .id(SharedString::from(format!("{id}-copy")))
                .flex_none()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(t.accent)
                .hover(|el| el.bg(t.hover))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text.clone()));
                    view.show_toast(tr("pill.code.view.copied"), cx);
                }))
                .child(gpui::svg().path("icons/copy.svg").size(px(12.)).text_color(t.accent))
                .child(tr("pill.code.toolError.copy"))
                .into_any_element()
        };
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(error_color).child(styled))
                    .child(div().flex_none().child(copy)),
            )
            .children(body.into_iter().map(|para| div().text_size(px(12.5)).text_color(muted).child(para)));

        if overflow.is_none() && schema.is_none() {
            return card.into_any_element();
        }
        let details_id = format!("{id}-details");
        let open = self.expanded.contains(&details_id);
        let toggle = details_id.clone();
        let flip = cx.listener(move |view, _: &ClickEvent, _, cx| {
            if !view.expanded.remove(&toggle) {
                view.expanded.insert(toggle.clone());
            }
            cx.notify();
        });
        card = card.child(
            div().flex().child(
                div()
                    .id(SharedString::from(format!("{id}-more")))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(8.))
                    .ml(px(-8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(t.accent)
                    .hover(|el| el.bg(t.hover))
                    .on_click(flip)
                    .child(gpui::svg().path(if open { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" }).size(px(13.)).text_color(t.accent))
                    .child(if open { tr("pill.code.toolError.hideDetails") } else { tr("pill.code.toolError.details") }),
            ),
        );
        if open {
            if let Some(rest) = overflow {
                card = card.child(div().text_size(px(12.5)).text_color(muted).child(rest));
            }
            if let Some(schema) = schema {
                card = card
                    .child(div().text_size(px(12.)).text_color(muted).child(tr("pill.code.toolError.schemaTitle")))
                    .child(super::tools::output(format!("{id}-schema"), &schema, 30, None, true));
            }
        }
        card.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El volcado de la captura: `\n` literales y un esquema largo que NO
    /// parsea (las comillas internas quedaron sin escapar).
    fn raw_dump() -> String {
        let mut schema = String::from(r#"{"type":"object","additionalProperties":false,"properties":{"backend":{"description":"Id del harness o \"auto\" (por defecto). Usa `kind` solo con backend \"auto\".","enum":["auto","codex","cursor"]},"#);
        for n in 0..12 {
            schema.push_str(&format!(r#""opt{n}":{{"description":"Una opción larga de relleno número {n} para que el esquema supere los doscientos caracteres."}},"#));
        }
        schema.push_str(r#""text":{"type":"string"}},"required":["text"]}"#);
        format!(
            r#"failed to deserialize parameters: unknown field `agent`, expected one of `backend`, `kind`, `cwd`, `text`, `mode`, `role`, `permissionMode`, `model`, `effort`, `label`\n\nThis tool's input schema was not in your prompt when you called it. The input schema is: {schema}\nIf your input does not match this schema, correct it and call the tool again. If it matches, the error above has another cause. If the corrected call fails the same way, call ToolSearch with query "select:mcp__atic__atic_delegate" to load the tool, then call it again."#
        )
    }

    #[test]
    fn el_volcado_se_des_escapa_y_el_titulo_es_la_primera_oracion() {
        let formatted = format_error(&raw_dump());
        // La primera línea supera los 160 caracteres: se corta con «…» y la cola va a los detalles.
        assert_eq!(
            formatted.title.as_str(),
            "failed to deserialize parameters: unknown field `agent`, expected one of `backend`, `kind`, `cwd`, `text`, `mode`, `role`, `permissionMode`, `model`, `effort`,…"
        );
        assert!(!formatted.title.contains('\n'));
        assert!(!formatted.title.contains("\\n"));
        // Los párrafos ya traen saltos reales.
        assert_eq!(formatted.body.len(), 2);
        assert!(formatted.body[0].starts_with("This tool's input schema"));
        assert!(formatted.body[1].starts_with("If your input does not match"));
        assert!(!formatted.body.iter().any(|p| p.contains("\\n")));
        // El esquema va a los detalles como bloque largo (no parsea, así que partido).
        let schema = formatted.schema.as_ref().expect("el esquema va en detalles");
        assert!(schema.chars().count() > JSON_MIN);
        assert!(schema.contains('\n'));
        // Y la cola del título también.
        assert_eq!(formatted.overflow.as_deref(), Some("`label`"));
        assert!(formatted.needs_details());
    }

    #[test]
    fn un_json_valido_incrustado_se_detecta_y_se_indenta() {
        let long = "x".repeat(210);
        let raw = format!("Query failed\n{{\"key\": \"{long}\", \"list\": [1, 2, 3]}}");
        let formatted = format_error(&raw);
        assert_eq!(formatted.title.as_str(), "Query failed");
        let schema = formatted.schema.as_ref().expect("el JSON va en detalles");
        assert!(schema.contains("\n  \"key\""), "indentado con dos espacios: {schema}");
        assert!(formatted.needs_details());
    }

    #[test]
    fn un_texto_con_saltos_reales_no_se_des_escapa() {
        let raw = "línea uno\nlínea dos \\n literal";
        let formatted = format_error(raw);
        assert_eq!(formatted.title.as_str(), "línea uno");
        assert_eq!(formatted.body, vec!["línea dos \\n literal".to_string()]);
        assert!(formatted.schema.is_none());
        assert!(!formatted.needs_details());
    }

    #[test]
    fn un_texto_corto_sin_json_queda_solo_con_titulo() {
        let formatted = format_error("boom");
        assert_eq!(formatted.title.as_str(), "boom");
        assert!(formatted.body.is_empty());
        assert!(formatted.schema.is_none());
        assert!(!formatted.needs_details());
    }

    #[test]
    fn el_titulo_largo_se_corta_con_puntos_suspensivos() {
        let formatted = format_error(&"a".repeat(200));
        assert!(formatted.title.ends_with('…'));
        assert_eq!(formatted.title.chars().count(), TITLE_MAX + 1);
        // Lo cortado no se pierde: abre los detalles.
        assert_eq!(formatted.overflow, Some("a".repeat(40)));
        assert!(formatted.needs_details());
    }

    #[test]
    fn la_heuristica_solo_des_escapa_cuando_hay_mas_literales_que_reales() {
        assert_eq!(maybe_unescape("a\\nb"), "a\nb");
        assert_eq!(maybe_unescape("a\nb\\nc\nd"), "a\nb\\nc\nd");
        assert_eq!(maybe_unescape("a\\nb\\tc"), "a\nb\tc");
        assert_eq!(maybe_unescape("a\\ndi \\\"hola\\\""), "a\ndi \"hola\"");
    }

    #[test]
    fn los_ticks_sin_cierre_se_dejan_como_estan() {
        assert_eq!(strip_code_ticks("a `b` c").0.as_str(), "a b c");
        assert_eq!(strip_code_ticks("a `b` c").1, vec![2..3]);
        assert_eq!(strip_code_ticks("a `b").0.as_str(), "a `b");
        assert!(strip_code_ticks("a `b").1.is_empty());
    }
}
