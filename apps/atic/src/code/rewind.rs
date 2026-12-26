//! Volver atrás y seguir al día, como en la referencia:
//!
//! - El Rewind (Agent.tsx:389-409): el código vuelve a como estaba antes de
//!   un mensaje (`rewindFiles`) y la conversación sigue en una rama nueva
//!   desde el mensaje anterior (`start` con `resumeSessionAt` y
//!   `forkSession`, `forkAt` de store.ts), con el modelo de la conversación.
//! - El resync (agent.ts:522-550): si otro cliente siguió la conversación, se
//!   vuelve a leer de su archivo y su proceso se reabre en el punto más nuevo.

use crate::i18n::{t, tf};
use gpui::{Context, Point};
use serde_json::{json, Value};

use crate::phone::ops::{OpError, OpResult};

use super::agent_menu::Sub;
use super::phone_ops::OpDone;
use super::chat::Chat;
use super::split::{ChatDrag, Zone};
use super::{CodeView, Menu};

/// Qué se rebobina.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rewind {
    Code,
    Conversation,
    Both,
}

impl Rewind {
    /// Restaura archivos: se pierde trabajo, pide confirmación.
    pub fn destructive(self) -> bool {
        self != Rewind::Conversation
    }
}

/// Por qué desde el celular no se puede volver atrás en una conversación: lo mismo que
/// en el PC, donde el menú no ofrece Rewind con otro agente.
pub(super) fn rewind_refusal(acp: Option<&str>, subagent: bool) -> Option<String> {
    if let Some(cli) = acp {
        let name = super::acp::agent(cli).map_or(cli, |a| a.name);
        return Some(tf("pill.phone.op.sessions.rewindAgent", &[("agent", &name)]));
    }
    // A un subagente solo le escribe la conversación que lo delegó.
    subagent.then(|| t("pill.phone.op.sessions.rewindSubagent").to_string())
}

/// El alcance elegido en el submenú Rewind (Código, Conversación o Ambos): una
/// preferencia de la interfaz, igual para todas las conversaciones, así que vive
/// aquí y no en cada vista.
static REWIND_SCOPE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// El alcance de ahora.
pub(super) fn rewind_scope() -> Rewind {
    match REWIND_SCOPE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Rewind::Conversation,
        2 => Rewind::Both,
        _ => Rewind::Code,
    }
}

/// Guarda el alcance elegido en el submenú.
pub(super) fn set_rewind_scope(scope: Rewind) {
    let value = match scope {
        Rewind::Code => 0,
        Rewind::Conversation => 1,
        Rewind::Both => 2,
    };
    REWIND_SCOPE.store(value, std::sync::atomic::Ordering::Relaxed);
}

impl CodeView {
    /// Esc Esc o «Rewind» del menú: el submenú con los mensajes.
    pub(super) fn open_rewind(&mut self, cx: &mut Context<Self>) {
        self.pop = None;
        self.menu = Some((Menu::Actions, Point::default()));
        self.menu_sub = Some(Sub::Rewind);
        cx.notify();
    }

    pub(super) fn rewind(&mut self, uuid: String, text: String, what: Rewind, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.close_menus(cx);
        let Some(chat) = self.active_chat() else {
            return;
        };
        let key = chat.key.clone();
        let session = chat.session_id.clone();
        let before = chat.uuid_before(&uuid);
        if what != Rewind::Conversation {
            // Los puntos de restauración son del proceso: si estaba cerrado, se reabre.
            self.ensure_live(&key, cx);
            self.request("rewindFiles", json!({ "key": key, "messageId": uuid }), cx, |view, reply, cx| match reply {
                Ok(result) => {
                    if result.get("canRewind").and_then(Value::as_bool).unwrap_or(false) {
                        let files = result.get("filesChanged").and_then(Value::as_array).map_or(0, Vec::len);
                        let detail = if files > 0 { tf("pill.code.rewind.filesDetail", &[("files", &files)]) } else { String::new() };
                        view.show_toast(tf("pill.code.rewind.restored", &[("detail", &detail)]), cx);
                    } else {
                        let error = result.get("error").and_then(Value::as_str).unwrap_or(t("pill.code.rewind.nothingToRestore"));
                        view.show_toast(error.to_string(), cx);
                    }
                }
                Err(error) => view.show_toast(error, cx),
            });
        }
        if what == Rewind::Code {
            return;
        }
        match (session, before) {
            (Some(session), Some(before)) => self.fork_at(&key, session, before, window, cx),
            // El primer mensaje: no hay nada antes, es una conversación nueva.
            _ => self.new_conversation(window, cx),
        }
        self.prefill(&text, window, cx);
    }

    /// `chat.rewind`: lo mismo que `rewind` en la conversación `key`, pedido desde el
    /// celular. No le quita la vista ni la caja al PC: el texto del mensaje vuelve al
    /// celular. La rama se crea al tiro (`forkSession`) para que el celular la tenga con
    /// su id y pueda escribirle; en el PC queda en la barra junto a la original.
    pub(super) fn rewind_for_phone(&mut self, key: String, point: String, what: Rewind, done: OpDone, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return done(Err(OpError::not_found(t("pill.phone.code.gone"))));
        };
        if let Some(reason) = rewind_refusal(chat.acp, chat.delegation.is_some()) {
            return done(Err(OpError::not_allowed(reason)));
        }
        let Some(text) = chat.user_turns().into_iter().find(|(uuid, _)| *uuid == point).map(|(_, text)| text) else {
            return done(Err(OpError::not_found(t("pill.phone.op.sessions.pointGone"))));
        };
        // Devolver archivos bajo un agente que los está escribiendo los deja a medias.
        if what != Rewind::Conversation && chat.in_use() {
            return done(Err(OpError::new("conflict", t("pill.phone.op.sessions.rewindBusy"))));
        }
        if what == Rewind::Conversation {
            return self.branch_for_phone(key, point, text, done, cx);
        }
        // Los puntos de restauración son del proceso: si estaba cerrado, se reabre.
        self.ensure_live(&key, cx);
        self.request("rewindFiles", json!({ "key": key, "messageId": point }), cx, move |view, reply, cx| {
            let restored = match reply {
                Ok(result) if result.get("canRewind").and_then(Value::as_bool).unwrap_or(false) => Ok(result),
                Ok(result) => Err(result.get("error").and_then(Value::as_str).unwrap_or(t("pill.code.rewind.nothingToRestore")).to_string()),
                Err(error) => Err(error),
            };
            match restored {
                Ok(result) => {
                    let files = result.get("filesChanged").and_then(Value::as_array).map_or(0, Vec::len);
                    let detail = if files > 0 { tf("pill.code.rewind.filesDetail", &[("files", &files)]) } else { String::new() };
                    view.show_toast(tf("pill.code.rewind.restored", &[("detail", &detail)]), cx);
                    if what == Rewind::Code {
                        done(Ok(json!({ "text": text })));
                    } else {
                        view.branch_for_phone(key, point, text, done, cx);
                    }
                }
                Err(error) => done(Err(OpError::failed(tf("pill.phone.op.sessions.filesFailed", &[("error", &error)])))),
            }
        });
    }

    /// La conversación sigue en una rama nueva desde el mensaje anterior a `point`. Antes
    /// del primero no hay nada: el celular parte una conversación nueva (`newChat`).
    fn branch_for_phone(&mut self, source: String, point: String, text: String, done: OpDone, cx: &mut Context<Self>) {
        let Some(from) = self.chats.iter().find(|c| c.key == source) else {
            return done(Err(OpError::not_found(t("pill.phone.code.gone"))));
        };
        let (Some(session), Some(before)) = (from.session_id.clone(), from.uuid_before(&point)) else {
            return done(Ok(json!({ "text": text, "projectId": from.workspace.to_string(), "newChat": true })));
        };
        let config_dir = self.config_dir_for_key(&source);
        let params = json!({ "sessionId": session, "upToMessageId": before, "dir": from.cwd, "title": from.title, "configDir": config_dir });
        self.request("forkSession", params, cx, move |view, reply, cx| {
            let forked = reply.and_then(|result| {
                result.get("sessionId").and_then(Value::as_str).map(str::to_string).ok_or_else(|| t("pill.code.mod.noAnswer").to_string())
            });
            match forked {
                Ok(forked) => view.adopt_branch(source, forked, text, done, cx),
                Err(error) => done(Err(OpError::failed(tf("pill.phone.op.sessions.forkFailed", &[("error", &error)])))),
            }
        });
    }

    /// La rama ya guardada entra a la barra con lo de la conversación de la que sale. Se
    /// contesta con su historial cargado: antes, un mensaje del celular se perdía al
    /// cargarlo.
    fn adopt_branch(&mut self, source: String, session: String, text: String, done: OpDone, cx: &mut Context<Self>) {
        let key = self.new_key();
        let Some(from) = self.chats.iter().find(|c| c.key == source) else {
            return done(Err(OpError::not_found(t("pill.phone.code.gone"))));
        };
        let mut chat = Chat::new(key.clone(), from.workspace, from.cwd.clone());
        chat.title = from.title.clone();
        chat.want_model = from.want_model.clone();
        chat.want_effort = from.want_effort.clone();
        chat.sent_model = from.sent_model.clone();
        chat.session_id = Some(session.clone());
        // Sigue en la cuenta de la original: en otra carpeta su sesión no existe.
        chat.account = Some(self.effective_account(from));
        let (workspace, dir) = (chat.workspace, chat.cwd.clone());
        self.chats.push(chat);
        let params = json!({ "sessionId": session, "dir": dir, "key": key.clone() });
        self.request("sessionMessages", params, cx, move |view, reply, cx| {
            if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                match reply {
                    Ok(messages) => {
                        let title = chat.title.clone();
                        chat.load_history(&view.models, messages.as_array().map(Vec::as_slice).unwrap_or_default(), None);
                        chat.title = title;
                    }
                    Err(error) => chat.notice(tf("pill.code.rewind.readFailed", &[("error", &error)]), true),
                }
            }
            view.load_history_for(workspace, cx);
            cx.notify();
            done(Ok::<Value, OpError>(json!({ "text": text, "agentId": session, "chatKey": key })) as OpResult);
        });
    }

    /// «Preguntar al margen»: una rama de la conversación de ahora, con todo su contexto,
    /// en un panel a la derecha. Lo que se pregunta ahí no entra en la conversación
    /// principal, que sigue a la izquierda como estaba. Al cerrar el panel, la rama queda
    /// en la barra (se puede borrar desde ahí). Solo con Claude y con el turno terminado:
    /// la rama sale de lo ya guardado en la sesión.
    pub(super) fn side_chat(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.close_menus(cx);
        let info = self.active_chat().map(|c| (c.key.clone(), c.workspace, c.title.clone(), c.session_id.clone(), c.last_uuid(), c.busy, c.acp.is_some()));
        let Some((main_key, workspace, title, session, last, busy, acp)) = info else {
            return;
        };
        if acp {
            self.show_toast(t("pill.code.side.acp"), cx);
            return;
        }
        if busy {
            self.show_toast(t("pill.code.side.busy"), cx);
            return;
        }
        let (Some(session), Some(last)) = (session, last) else {
            self.show_toast(t("pill.code.side.needsMessage"), cx);
            return;
        };
        let drag = ChatDrag { key: Some(main_key.clone()), session: None, workspace, title: title.clone().into() };
        let pane = self.panes.focused;
        // La rama toma el panel de la principal; la principal vuelve a su izquierda.
        self.fork_at(&main_key, session, last, window, cx);
        let Some(side_key) = self.active.clone() else {
            return;
        };
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == side_key) {
            chat.title = tf("pill.code.side.title", &[("title", &title)]);
        }
        self.drop_chat(&drag, pane, Zone::Left, window, cx);
        if let Some(side_pane) = self.panes.pane_of(side_key) {
            self.focus_pane(side_pane, window, cx);
        }
    }

    /// Una rama de la conversación `source` que sigue desde el mensaje `at`.
    pub(super) fn fork_at(&mut self, source: &str, session: String, at: String, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if !self.chats.iter().any(|c| c.key == source) {
            return;
        }
        let key = self.new_key();
        let Some(from) = self.chats.iter().find(|c| c.key == source) else {
            return;
        };
        let mut chat = Chat::new(key.clone(), from.workspace, from.cwd.clone());
        chat.title = from.title.clone();
        // Hereda el modelo y el esfuerzo de la conversación de la que sale.
        chat.want_model = from.want_model.clone();
        chat.want_effort = from.want_effort.clone();
        chat.sent_model = from.sent_model.clone();
        chat.fork = Some((session.clone(), at.clone()));
        // Sigue en la cuenta de la original: en otra carpeta su sesión no existe.
        chat.account = Some(self.effective_account(from));
        let dir = chat.cwd.clone();
        self.chats.push(chat);
        self.page = super::Page::Chat;
        self.select_chat(key.clone(), window, cx);
        self.ensure_live(&key, cx);
        self.request("sessionMessages", json!({ "sessionId": session, "dir": dir, "key": key.clone() }), cx, move |view, reply, _| {
            let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) else {
                return;
            };
            match reply {
                Ok(messages) => {
                    let messages = messages.as_array().map(Vec::as_slice).unwrap_or_default();
                    // El título de la rama (el de la original o «al margen») gana al primer mensaje.
                    let title = chat.title.clone();
                    chat.load_history(&view.models, messages, Some(&at));
                    chat.title = title;
                    if messages.is_empty() {
                        chat.notice(tf("pill.code.rewind.readFailed", &[("error", &t("pill.code.rewind.noMessages"))]), true);
                    }
                }
                Err(error) => chat.notice(tf("pill.code.rewind.readFailed", &[("error", &error)]), true),
            }
            if view.panes.pane_of(key.clone()).is_some() {
                view.scroll_to_end(&key);
            }
        });
    }

    /// Otro cliente (VS Code, la terminal, el móvil) siguió la conversación:
    /// se cierra su proceso y se recarga desde el archivo. Si es la que se ve,
    /// se reabre ya; si no, queda como no leída. Así nunca sigue desde un
    /// punto viejo (lo que partiría la conversación en dos ramas).
    pub(super) fn resync(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        let Some(session) = chat.session_id.clone() else {
            return;
        };
        // Trabajando (también una tarea en segundo plano, o con un mensaje de aquí que Claude
        // Code aún no toma): cerrar su proceso lo mataría. Al terminar el turno el sidecar
        // vuelve a mirar el archivo.
        if chat.in_use() || chat.awaiting_echo() {
            return;
        }
        let was_live = chat.live;
        chat.live = false;
        chat.starting = false;
        chat.applied = None;
        // Lo que se ve se queda hasta tener lo nuevo: si la lectura falla no hay con qué rehacerlo.
        let (dir, workspace) = (chat.cwd.clone(), chat.workspace);
        if was_live {
            self.fire("close", json!({ "key": key }), cx);
        }
        let seen = self.active.as_deref() == Some(key);
        let key = key.to_string();
        self.request("sessionMessages", json!({ "sessionId": session.clone(), "dir": dir, "key": key.clone() }), cx, move |view, reply, cx| {
            // Mientras se leía pudo cambiar de sesión (un traspaso): eso ya no es de este chat.
            let Some(chat) = view.chats.iter_mut().find(|c| c.key == key && c.session_id.as_deref() == Some(session.as_str())) else {
                return;
            };
            let failed = match reply {
                Ok(messages) => (!chat.reload_history(&view.models, messages.as_array().map(Vec::as_slice).unwrap_or_default()))
                    .then(|| t("pill.code.rewind.noMessages").to_string()),
                Err(error) => Some(error),
            };
            if let Some(error) = failed {
                chat.notice(tf("pill.code.rewind.readFailed", &[("error", &error)]), true);
            }
            if seen {
                view.ensure_live(&key, cx);
                view.scroll_to_end(&key);
            } else {
                chat.unread = true;
            }
        });
        self.load_history_for(workspace, cx);
    }
}
