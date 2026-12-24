//! Una conversación de Claude tiene un solo dueño aunque haya dos Atic abiertos (la instalada y
//! la de desarrollo): el proceso del agente de cada una se la pasa (`sidecar/owners.mjs`). Libre,
//! cambia de Atic sin decir nada; si trabaja en el otro, aquí no arranca: lo escrito espera y el
//! aviso sobre la caja ofrece «Reintentar» y «Traer aquí». Los agentes ACP quedan fuera por ahora.

use gpui::Context;
use serde_json::{json, Value};

use super::CodeView;

/// Lo que se sabe de una conversación que está, o estuvo, en otro Atic. Mientras exista, el hilo
/// de aquí puede ir atrasado: se relee al volver a mirarla.
#[derive(Debug, Default)]
pub(super) struct Elsewhere {
    /// Lo que no llegó: los `send` tal como salieron, en orden. Sus burbujas ya están en el hilo.
    held: Vec<Value>,
    /// El aviso sobre la caja: a la vista, yéndose o (`None`) nunca mostrado.
    pub(super) notice: Option<bool>,
    /// Falta confirmar «Traer aquí».
    pub(super) confirming: bool,
    /// El próximo `start` la trae aunque allá esté trabajando.
    take_over: bool,
}

impl Elsewhere {
    /// El aviso está sobre la caja.
    pub(super) fn showing(&self) -> bool {
        self.notice == Some(true)
    }

    /// Hay mensajes esperando.
    pub(super) fn holding(&self) -> bool {
        !self.held.is_empty()
    }

    /// Allá trabaja: se avisa y, si era un mensaje, espera su turno.
    pub(super) fn block(&mut self, send: Option<Value>) {
        self.notice = Some(true);
        self.held.extend(send);
    }

    /// Se vuelve a intentar; con `take_over`, quitándosela.
    fn retry(&mut self, take_over: bool) {
        self.notice = self.notice.map(|_| false);
        self.confirming = false;
        self.take_over |= take_over;
    }

    /// Lo que pide el próximo `start`, una sola vez.
    pub(super) fn claim_take_over(&mut self) -> bool {
        std::mem::take(&mut self.take_over)
    }

    fn release(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.held)
    }
}

/// ¿El `closed` es porque se la llevó el otro Atic? `Some(true)` si además cortó lo que hacía.
pub(super) fn handed_over(closed: &Value) -> Option<bool> {
    let flag = |name: &str| closed.get(name).and_then(Value::as_bool) == Some(true);
    (flag("elsewhere") || flag("takenOver")).then(|| flag("takenOver"))
}

impl CodeView {
    /// El proceso del agente no abrió la sesión, o no recibió `send`, porque trabaja en otro Atic.
    pub(super) fn blocked_elsewhere(&mut self, key: &str, send: Option<Value>, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        chat.live = false;
        chat.starting = false;
        chat.applied = None;
        chat.busy = false;
        self.elsewhere.entry(key.to_string()).or_default().block(send);
        cx.notify();
    }

    /// «Reintentar» y, ya confirmado, «Traer aquí» (`take_over`): primero lo que se hizo allá y
    /// después lo que esperaba.
    pub(super) fn retry_elsewhere(&mut self, key: &str, take_over: bool, cx: &mut Context<Self>) {
        let Some(entry) = self.elsewhere.get_mut(key) else {
            return;
        };
        entry.retry(take_over);
        let holding = entry.holding();
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.busy |= holding;
        }
        self.reread(key, cx, |view, key, cx| {
            view.ensure_live(key, cx);
            let held = view.elsewhere.get_mut(key).map(|entry| {
                // Si ya había un `start` en camino, que no quede para uno posterior.
                entry.claim_take_over();
                entry.release()
            });
            for params in held.unwrap_or_default() {
                view.request_send(key.to_string(), params, cx);
            }
        });
        cx.notify();
    }

    /// Al volver a mirar una conversación que estuvo en otro Atic: lo que allá se hizo.
    pub(super) fn refresh_elsewhere(&mut self, key: &str, cx: &mut Context<Self>) {
        let idle = self.chats.iter().any(|c| c.key == key && !c.live && !c.busy);
        if idle && self.elsewhere.contains_key(key) {
            self.reread(key, cx, |_, _, _| {});
        }
    }

    /// Vuelve a armar el hilo desde su archivo y después hace `then`.
    fn reread(&mut self, key: &str, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, &str, &mut Context<Self>) + 'static) {
        let found = self.chats.iter().find(|c| c.key == key).and_then(|c| Some((c.session_id.clone()?, c.cwd.clone())));
        let Some((session, dir)) = found else {
            return then(self, key, cx);
        };
        let key = key.to_string();
        let params = json!({ "sessionId": session.clone(), "dir": dir, "key": key.clone() });
        self.request("sessionMessages", params, cx, move |view, reply, cx| {
            let chat = view.chats.iter_mut().find(|c| c.key == key && c.session_id.as_deref() == Some(session.as_str()));
            if let (Ok(messages), Some(chat)) = (reply, chat) {
                // Con un turno corriendo aquí no se rehace: lo que va llegando ya es de ahora.
                if !chat.live || chat.starting {
                    chat.reload_after_transfers(&view.models, messages.as_array().map(Vec::as_slice).unwrap_or_default());
                }
            }
            then(view, &key, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::chat::{Chat, Item};

    #[test]
    fn lo_que_no_llego_espera_en_orden_y_sale_una_vez() {
        let mut entry = Elsewhere::default();
        entry.block(None);
        assert!(entry.showing() && !entry.holding(), "solo abrir no deja nada esperando");
        entry.block(Some(json!({ "text": "uno" })));
        entry.block(Some(json!({ "text": "dos" })));
        entry.retry(false);
        assert!(!entry.showing() && entry.holding());
        assert_eq!(entry.release(), vec![json!({ "text": "uno" }), json!({ "text": "dos" })]);
        assert!(entry.release().is_empty());
    }

    #[test]
    fn solo_traer_aqui_la_quita_y_una_vez() {
        let mut entry = Elsewhere::default();
        entry.block(None);
        entry.retry(false);
        assert!(!entry.claim_take_over());
        entry.confirming = true;
        entry.retry(true);
        assert!(!entry.confirming);
        assert!(entry.claim_take_over());
        assert!(!entry.claim_take_over());
    }

    #[test]
    fn distingue_la_entrega_de_un_cierre_cualquiera() {
        assert_eq!(handed_over(&json!({})), None);
        assert_eq!(handed_over(&json!({ "error": "se cayó" })), None);
        assert_eq!(handed_over(&json!({ "elsewhere": true })), Some(false));
        assert_eq!(handed_over(&json!({ "takenOver": true })), Some(true));
    }

    #[test]
    fn al_releer_lo_que_espera_queda_despues_de_lo_de_alla() {
        let mut chat = Chat::new("c1".into(), 1, std::path::PathBuf::from("/tmp/proyecto"));
        chat.push_user("mi mensaje", Vec::new());
        let message = |kind: &str, uuid: &str, text: &str| json!({ "type": kind, "uuid": uuid, "message": { "role": kind, "content": [{ "type": "text", "text": text }] } });
        assert!(chat.reload_history(&[], &[message("user", "u1", "lo de allá"), message("assistant", "a1", "hecho")]));
        let users: Vec<&str> = chat
            .items
            .iter()
            .filter_map(|item| match item {
                Item::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["lo de allá", "mi mensaje"]);
    }
}
