//! Lo de una conversación que el celular pide y vive en la ventana: mandar un mensaje sabiendo
//! qué pasó con él, la cola, lo anterior de lo que se mira y la salida de una herramienta.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use base64::Engine;
use gpui::{Context, Window};
use serde::Deserialize;
use serde_json::{json, Value};

use super::OpDone;
use crate::code::chat::{self, Item};
use crate::code::link::{self, Outside};
use crate::code::{compose_message_with, image_type, relative_to, split_attached_files, CodeView, SessionInfo, LOOSE, MAX_IMAGES};
use crate::phone::ops::{parse, OpError, OpResult};

/// Lo que atiende este módulo. `chat.send`, `chat.page` y `chat.tool` solo se los pide la pill
/// (`phone/ops/chat.rs`, `phone/watch.rs`): al celular no se le anuncian.
pub(super) const OPS: &[&str] = &["chat.send", "chat.page", "chat.tool", "chat.queue.remove", "chat.queue.edit"];

pub(super) fn run(view: &mut CodeView, op: &str, input: Value, done: OpDone, _window: &mut Window, cx: &mut Context<CodeView>) {
    done(match op {
        "chat.send" => parse(input).and_then(|input| send(view, input, cx)),
        "chat.page" => parse(input).and_then(|input| page(view, input)),
        "chat.tool" => parse(input).and_then(|input| tool(view, input)),
        "chat.queue.remove" => parse(input).and_then(|input| remove_queued(view, input, cx)),
        "chat.queue.edit" => parse(input).and_then(|input| edit_queued(view, input, cx)),
        _ => Err(OpError::bad_request()),
    });
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    session: String,
    text: String,
    #[serde(default)]
    steer: bool,
    /// Quién y qué mensaje: un reintento no lo manda dos veces.
    client_key: String,
    /// Rutas de los adjuntos, ya en este PC.
    #[serde(default)]
    images: Vec<PathBuf>,
    #[serde(default)]
    files: Vec<PathBuf>,
    /// Imágenes del historial del portapapeles: tipo y base64.
    #[serde(default)]
    clips: Vec<(String, String)>,
    /// La conversación guardada que se retoma, si no está abierta.
    #[serde(default)]
    saved: Option<Saved>,
}

#[derive(Deserialize)]
struct Saved {
    workspace: u64,
    title: String,
}

/// Los últimos mensajes que ya entraron, con lo que se contestó.
static SENT: Mutex<VecDeque<(String, Value)>> = Mutex::new(VecDeque::new());
const SENT_KEPT: usize = 200;

/// El mensaje armado como lo arma la caja: las imágenes van como imagen y el resto nombrado
/// con @ (`compose_draft`).
fn compose(input: &Message, roots: &[PathBuf]) -> (String, Vec<Value>, Vec<std::sync::Arc<gpui::Image>>) {
    let mut images: Vec<(String, Vec<u8>)> = Vec::new();
    let mut files: Vec<&Path> = input.files.iter().map(PathBuf::as_path).collect();
    for path in &input.images {
        let image = (images.len() < MAX_IMAGES)
            .then(|| image_type(path))
            .flatten()
            .and_then(|mime| Some((mime, std::fs::read(path).ok()?)))
            // La que no se puede mostrar (dañada) va como archivo, no se pierde.
            .filter(|(mime, bytes)| chat::image_from(mime, bytes.clone()).is_some());
        match image {
            Some((mime, bytes)) => images.push((mime.to_string(), bytes)),
            None => files.push(path),
        }
    }
    images.extend(input.clips.iter().filter_map(|(mime, data)| Some((mime.clone(), base64::engine::general_purpose::STANDARD.decode(data).ok()?))));
    let (blocks, thumbs) = link::image_blocks(images);
    let files: Vec<String> = files.into_iter().map(|path| relative_to(path, roots)).collect();
    let text = compose_message_with(input.text.trim(), None, &files, !blocks.is_empty(), &[]);
    (text, blocks, thumbs)
}

fn state(outcome: Outside) -> Value {
    match outcome {
        Outside::Sent => json!({ "state": "sent" }),
        Outside::Steered => json!({ "state": "steered" }),
        Outside::Queued(id) => json!({ "state": "queued", "queueId": id.to_string() }),
    }
}

fn send(view: &mut CodeView, input: Message, cx: &mut Context<CodeView>) -> OpResult {
    let mut sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, before)) = sent.iter().find(|(key, _)| *key == input.client_key) {
        return Ok(before.clone());
    }
    let gone = || OpError::not_found(crate::i18n::t("pill.phone.code.noChat"));
    let open = view.chat_of_session(&input.session).map(|chat| (chat.key.clone(), chat.workspace, chat.delegation.is_some()));
    let roots = |view: &CodeView, workspace: u64| {
        if workspace == LOOSE {
            Vec::new()
        } else {
            view.workspaces.get(workspace).map(|w| w.folders.clone()).unwrap_or_default()
        }
    };
    let result = match open {
        // Un subagente solo recibe mensajes de la conversación que lo delegó.
        Some((_, _, true)) => return Err(OpError::not_allowed(crate::i18n::t("pill.phone.op.chat.subagent"))),
        Some((key, workspace, false)) => {
            let (text, blocks, thumbs) = compose(&input, &roots(view, workspace));
            if blocks.is_empty() && text.trim().is_empty() {
                return Err(OpError::bad_request());
            }
            state(view.send_from_outside(&key, text, blocks, thumbs, input.steer, cx).ok_or_else(gone)?)
        }
        None => {
            let Some(saved) = &input.saved else {
                return Err(gone());
            };
            let no_project = || OpError::not_found(crate::i18n::t("pill.phone.code.noProject"));
            if view.workspaces.get(saved.workspace).is_none() {
                return Err(no_project());
            }
            let (text, blocks, thumbs) = compose(&input, &roots(view, saved.workspace));
            if blocks.is_empty() && text.trim().is_empty() {
                return Err(OpError::bad_request());
            }
            let session = link::followed_session(&input.session);
            let wanted = session.clone();
            // Sale cuando el historial ya cargó, como al retomarla desde el PC.
            let after: Box<dyn FnOnce(&mut CodeView, &mut Context<CodeView>)> = Box::new(move |view, cx| {
                let key = view.chats.iter().find(|c| c.listed_session() == Some(wanted.as_str())).map(|c| c.key.clone());
                if let Some(key) = key {
                    view.send_from_outside(&key, text, blocks, thumbs, false, cx);
                }
            });
            let agent = link::saved_agent(&session);
            let info = SessionInfo { session_id: session, title: saved.title.clone(), modified: None, branch: None, agent };
            view.attach_session(saved.workspace, info, Some(after), cx).ok_or_else(no_project)?;
            state(Outside::Sent)
        }
    };
    sent.push_back((input.client_key, result.clone()));
    if sent.len() > SENT_KEPT {
        sent.pop_front();
    }
    Ok(result)
}

#[derive(Deserialize)]
struct Page {
    session: String,
    #[serde(default)]
    before: Option<(usize, usize)>,
    limit: usize,
}

fn page(view: &mut CodeView, input: Page) -> OpResult {
    let chat = view.chat_of_session(&input.session).ok_or_else(|| OpError::not_found(crate::i18n::t("pill.phone.code.gone")))?;
    let found = link::watched(chat, crate::agents::chat_page(&chat.items, input.before, input.limit));
    serde_json::to_value(found).map_err(|error| OpError::failed(error.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tool {
    session: String,
    tool_id: String,
}

fn tool(view: &mut CodeView, input: Tool) -> OpResult {
    let chat = view.chat_of_session(&input.session).ok_or_else(|| OpError::not_found(crate::i18n::t("pill.phone.code.gone")))?;
    let call = chat
        .items
        .iter()
        .find_map(|item| match item {
            Item::Tool(tool) if tool.id == input.tool_id => Some(crate::agents::chat_tool_full(tool)),
            _ => None,
        })
        .ok_or_else(|| OpError::not_found(crate::i18n::t("pill.phone.op.chat.noTool")))?;
    serde_json::to_value(call).map_err(|error| OpError::failed(error.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueItem {
    agent_id: String,
    id: String,
    #[serde(default)]
    text: String,
}

/// La conversación del mensaje en cola que se quiere tocar, y su número.
fn queued_in<'a>(view: &'a mut CodeView, input: &QueueItem) -> Result<(&'a mut chat::Chat, u64), OpError> {
    let gone = || OpError::not_found(crate::i18n::t("pill.phone.op.chat.queueGone"));
    let key = view.chat_of_session(&input.agent_id).filter(|c| c.delegation.is_none()).map(|c| c.key.clone()).ok_or_else(gone)?;
    let id = input.id.parse::<u64>().map_err(|_| OpError::bad_request())?;
    let chat = view.chats.iter_mut().find(|c| c.key == key).filter(|c| c.queued.iter().any(|m| m.id == id)).ok_or_else(gone)?;
    Ok((chat, id))
}

fn remove_queued(view: &mut CodeView, input: QueueItem, cx: &mut Context<CodeView>) -> OpResult {
    let (chat, id) = queued_in(view, &input)?;
    chat.remove_queued(id);
    cx.notify();
    Ok(json!({}))
}

fn edit_queued(view: &mut CodeView, input: QueueItem, cx: &mut Context<CodeView>) -> OpResult {
    let (chat, id) = queued_in(view, &input)?;
    if let Some(message) = chat.queued.iter_mut().find(|m| m.id == id) {
        message.text = edited(&message.text, &input.text, !message.images.is_empty()).ok_or_else(OpError::bad_request)?;
    }
    cx.notify();
    Ok(json!({}))
}

/// El mensaje en cola con otro texto y los mismos adjuntos. `None`: quedaría vacío.
fn edited(before: &str, text: &str, images: bool) -> Option<String> {
    let (_, files) = split_attached_files(before);
    let text = compose_message_with(text.trim(), None, &files, images, &[]);
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editar_un_mensaje_en_cola_conserva_sus_archivos() {
        let files = vec!["docs/Informe final.pdf".to_string(), "src/a.rs".to_string()];
        let before = compose_message_with("mira esto", None, &files, false, &[]);
        let after = edited(&before, "revisa solo el PDF", false).unwrap();
        assert_eq!(split_attached_files(&after), ("revisa solo el PDF", files.clone()));
        // Sin texto sigue siendo un mensaje si lleva archivos; sin nada, no.
        assert_eq!(split_attached_files(&edited(&before, "  ", false).unwrap()), ("", files));
        assert_eq!(edited("hola", "", false), None);
        assert!(edited("hola", "", true).is_some());
    }
}
