//! La sección «Por probar» del panel de subagentes: lo que un agente terminó y falta que la
//! persona pruebe. La lista y su guardado viven en `to_test`; aquí se dibuja, se atiende
//! `atic_request_test` y se contesta a la conversación que lo pidió. El disco va siempre en
//! segundo plano y nada se redibuja solo.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

use futures::channel::oneshot;
use gpui::{canvas, div, point, prelude::*, px, AnyElement, ClickEvent, ClipboardItem, Context, Entity, ScrollHandle, SharedString, Window};
use gpui_m3::{Button, ButtonSize, Icon};
use serde_json::{json, Value};

use super::hub::{Caller, HubFault, HubReply};
use super::to_test::{self, Item, Snapshot};
use super::{CodeView, SessionInfo, LOOSE};
use crate::i18n::{t as tr, tf};

/// Cuántas filas se ven sin desplegarlas todas.
const ROWS_SHOWN: usize = 6;

/// La caja de «Falló» de una fila.
struct Failing {
    field: Entity<gpui_m3::TextArea>,
    /// Se está buscando su conversación: no se manda dos veces.
    sending: bool,
    /// Su conversación ya no existe: solo queda copiar el texto.
    gone: bool,
}

#[derive(Default)]
pub(super) struct ToTestState {
    /// Lo que hay, ya leído: el chip y la sección no tocan el disco al dibujar.
    pub(super) items: Vec<Item>,
    rev: u64,
    /// Filas desplegadas.
    open: HashSet<String>,
    failing: HashMap<String, Failing>,
    /// Lo último marcado como «Funciona», para deshacerlo.
    undo: Option<Item>,
    /// Avisa cuando termina el último cambio pedido: el siguiente lo espera.
    written: Option<oneshot::Receiver<()>>,
    show_all: bool,
    /// El scroll del panel, para llevarlo a la sección al entrar por su chip.
    scroll: ScrollHandle,
    pub(super) reveal: Rc<Cell<bool>>,
    /// Ya se avisó que el archivo estaba dañado.
    warned: bool,
}

/// El mensaje de «Falló»: el título de la prueba citado y lo escrito, tal cual.
fn failure_message(title: &str, text: &str) -> String {
    format!("{}\n\n{text}", tf("pill.code.toTest.failMessage", &[("title", &title)]))
}

/// La segunda línea de una fila: proyecto · hace cuánto.
fn subtitle(project: &str, ago: &str) -> String {
    [project, ago].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

/// Cómo llegar a una conversación cerrada.
struct Closed {
    workspace: u64,
    info: SessionInfo,
    cwd: PathBuf,
}

/// Lo que se hace con la conversación una vez encontrada.
type Found = Box<dyn FnOnce(&mut CodeView, Option<Result<String, Closed>>, &mut Window, &mut Context<CodeView>)>;

impl CodeView {
    fn apply_to_test(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        if let Some(copy) = snapshot.broken.as_ref().filter(|_| !self.to_test.warned) {
            self.to_test.warned = true;
            let path = copy.display().to_string();
            self.show_toast_for(tf("pill.code.toTest.broken", &[("path", &path)]), 9000, cx);
        }
        if snapshot.rev < self.to_test.rev {
            return;
        }
        self.to_test.rev = snapshot.rev;
        self.to_test.items = snapshot.items;
        cx.notify();
    }

    /// Lee la lista en segundo plano (al abrir la ventana y al abrir el panel).
    pub(super) fn load_to_test(&mut self, cx: &mut Context<Self>) {
        let read = cx.background_executor().spawn(async move { to_test::store().snapshot() });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |view, cx| match read {
                Ok(snapshot) => view.apply_to_test(snapshot, cx),
                Err(error) => tracing::warn!(%error, "atic code: no se leyó la lista «Por probar»"),
            });
        })
        .detach();
    }

    /// Se abrió el panel: arriba del todo, sin el «Deshacer» de la vez anterior.
    pub(super) fn opened_to_test(&mut self, cx: &mut Context<Self>) {
        self.to_test.undo = None;
        self.to_test.scroll.set_offset(point(px(0.), px(0.)));
        self.load_to_test(cx);
    }

    /// Cambia la lista guardada en segundo plano, en el orden en que se pidió (un «Deshacer»
    /// que se adelantara a su «Funciona» perdería la prueba), y pone a la vista cómo quedó. Si
    /// no se pudo guardar, avisa y `failed` deshace lo que se había mostrado.
    fn change_to_test(&mut self, change: impl FnOnce(&mut Vec<Item>) + Send + 'static, failed: impl FnOnce(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        let previous = self.to_test.written.take();
        let (done, written) = oneshot::channel::<()>();
        self.to_test.written = Some(written);
        cx.spawn(async move |this, cx| {
            // Llega al soltarse el `done` del cambio anterior.
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let result = cx.background_executor().spawn(async move { to_test::store().update(change) }).await;
            drop(done);
            let _ = this.update(cx, |view, cx| match result {
                Ok((snapshot, ())) => view.apply_to_test(snapshot, cx),
                Err(error) => {
                    view.show_toast_for(tf("pill.code.toTest.saveFailed", &[("error", &error)]), 7000, cx);
                    failed(view, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `/v1/request-test`: lo que pide `atic_request_test`. La conversación sale del token.
    pub(super) fn hub_request_test(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let prepared = self.prepare_request_test(body, caller);
        let (request, origin) = match prepared {
            Ok(prepared) => prepared,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        let now = super::transfer::now_ms();
        let write = cx.background_executor().spawn(async move { to_test::store().update(|items| to_test::register(items, request, origin, now)) });
        cx.spawn(async move |this, cx| {
            let answer = match write.await {
                Ok((snapshot, done)) => {
                    let _ = this.update(cx, |view, cx| view.apply_to_test(snapshot, cx));
                    let mut answer = json!({ "id": done.id, "updated": done.updated, "note": "quedó en «Por probar»; si la persona dice que falló, te llega como mensaje" });
                    if !done.dropped.is_empty() {
                        answer["dropped"] = json!(done.dropped);
                    }
                    Ok(answer)
                }
                Err(error) => Err(HubFault::new("failed", format!("no quedó anotado: {error}"))),
            };
            let _ = reply.send(answer);
        })
        .detach();
    }

    fn prepare_request_test(&self, body: Value, caller: &Caller) -> Result<(to_test::Request, to_test::Origin), HubFault> {
        let Caller::Session(key) = caller else {
            return Err(HubFault::new("bad_request", "esto solo sirve desde una conversación de Atic Code: fuera de ella no hay a quién contestar. Dile a la persona qué probar en tu respuesta"));
        };
        let request: to_test::Request = serde_json::from_value(body).map_err(|e| HubFault::new("bad_request", format!("el cuerpo no tiene la forma esperada: {e}")))?;
        let request = to_test::validate(request).map_err(|message| HubFault::new("bad_request", message))?;
        let Some(chat) = self.chats.iter().find(|c| &c.key == key) else {
            return Err(HubFault::new("not_found", "tu conversación ya no está abierta en Atic Code"));
        };
        let origin = to_test::Origin {
            chat: chat.key.clone(),
            session: chat.listed_session().map(str::to_string),
            agent: chat.acp.map(str::to_string),
            workspace: chat.workspace,
            cwd: chat.cwd.clone(),
            chat_title: chat.title.clone(),
            project: self.workspaces.get(chat.workspace).map(|w| w.name.clone()).unwrap_or_default(),
        };
        Ok((request, origin))
    }

    /// La conversación abierta que pidió la prueba: por su clave o por su sesión.
    fn open_chat_of(&self, item: &Item) -> Option<String> {
        let by_session = || item.session.as_deref().and_then(|session| self.chats.iter().find(|c| c.listed_session() == Some(session)));
        self.chats.iter().find(|c| c.key == item.chat).or_else(by_session).map(|c| c.key.clone())
    }

    /// Busca la conversación de `item`: abierta (`Ok`), cerrada pero retomable (`Err`) o ya
    /// no existe (`None`). Mirar su archivo es disco: en segundo plano.
    fn find_chat_of(&mut self, item: Item, then: Found, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.open_chat_of(&item) {
            then(self, Some(Ok(key)), window, cx);
            return;
        }
        let Some(session) = item.session.clone() else {
            then(self, None, window, cx);
            return;
        };
        let agent = item.agent.as_deref().and_then(super::acp::agent).map(|agent| agent.cli);
        let listed = self.history.values().flatten().any(|info| info.session_id == session);
        let accounts = self.configs.accounts.clone();
        let cwd = item.cwd.clone();
        let wanted = session.clone();
        let exists = cx.background_executor().spawn(async move {
            // Sin su carpeta no hay dónde retomarla (el worktree de un subagente ya cerrado).
            cwd.is_dir()
                && (listed
                    || match agent {
                        None | Some("codex") => {
                            let provider = super::accounts::AccountProvider::from_cli(agent);
                            super::accounts::session_exists(provider, &wanted, &super::accounts::session_homes(provider, &accounts))
                        }
                        Some(_) => super::acp_sessions::entries().iter().any(|entry| entry.session_id == wanted),
                    })
        });
        cx.spawn_in(window, async move |this, cx| {
            let exists = exists.await;
            let _ = this.update_in(cx, |view, window, cx| {
                // Pudo abrirse mientras tanto.
                if let Some(key) = view.open_chat_of(&item) {
                    then(view, Some(Ok(key)), window, cx);
                    return;
                }
                let workspace = if item.workspace == LOOSE || view.workspaces.get(item.workspace).is_some() { item.workspace } else { view.workspace_for_cwd(&item.cwd) };
                let info = SessionInfo { session_id: session, title: item.chat_title.clone(), modified: None, branch: None, agent };
                let found = exists.then(|| Err(Closed { workspace, info, cwd: item.cwd.clone() }));
                then(view, found, window, cx);
            });
        })
        .detach();
    }

    /// «Ir a la conversación».
    fn go_to_tested(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let then: Found = Box::new(|view: &mut Self, found: Option<Result<String, Closed>>, window: &mut Window, cx: &mut Context<Self>| {
            let key = match found {
                Some(Ok(key)) => Some(key),
                Some(Err(closed)) => view.attach_session(closed.workspace, closed.info, None, cx),
                None => None,
            };
            let Some(key) = key else {
                view.show_toast(tr("pill.code.toTest.goneToast"), cx);
                return;
            };
            view.pop = None;
            view.history_page = false;
            view.select_chat(key, window, cx);
        });
        self.find_chat_of(item, then, window, cx);
    }

    /// Abre la caja de «Falló» con el foco puesto.
    fn open_failing(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let field = match self.to_test.failing.get(&id) {
            Some(failing) => failing.field.clone(),
            None => {
                let field = cx.new(|cx| gpui_m3::TextArea::new(cx).min_rows(2).max_height(px(140.)).placeholder(tr("pill.code.toTest.failPlaceholder")));
                let row = id.clone();
                cx.subscribe_in(&field, window, move |view, _, event: &gpui_m3::TextAreaEvent, window, cx| match event {
                    gpui_m3::TextAreaEvent::Submit(_) => view.send_failure(&row, window, cx),
                    gpui_m3::TextAreaEvent::Cancelled => {
                        view.to_test.failing.remove(&row);
                        cx.notify();
                    }
                    // El botón de enviar depende de si hay algo escrito.
                    gpui_m3::TextAreaEvent::Changed(_) => cx.notify(),
                    _ => {}
                })
                .detach();
                self.to_test.failing.insert(id, Failing { field: field.clone(), sending: false, gone: false });
                field
            }
        };
        field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    fn send_failure(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.to_test.items.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        let Some(failing) = self.to_test.failing.get_mut(id).filter(|f| !f.sending && !f.gone) else {
            return;
        };
        let text = failing.field.read(cx).text().to_string();
        if text.trim().is_empty() {
            return;
        }
        failing.sending = true;
        let message = failure_message(&item.title, &text);
        let id = id.to_string();
        let then: Found = Box::new(move |view: &mut Self, found: Option<Result<String, Closed>>, _: &mut Window, cx: &mut Context<Self>| match found {
            Some(Ok(key)) => view.deliver_failure(key, message, id, cx),
            Some(Err(Closed { workspace, info, cwd })) => {
                let row = id.clone();
                let session = info.session_id.clone();
                let after: Box<dyn FnOnce(&mut Self, &mut Context<Self>)> = Box::new(move |view: &mut Self, cx: &mut Context<Self>| {
                    let Some(chat) = view.chats.iter_mut().find(|c| c.listed_session() == Some(session.as_str())) else {
                        view.failure_gone(&row, cx);
                        return;
                    };
                    // Claude Code guarda la sesión según la carpeta donde corrió.
                    chat.cwd = cwd;
                    let key = chat.key.clone();
                    view.deliver_failure(key, message, row, cx);
                });
                if view.attach_session(workspace, info, Some(after), cx).is_none() {
                    view.failure_gone(&id, cx);
                }
            }
            None => view.failure_gone(&id, cx),
        });
        self.find_chat_of(item, then, window, cx);
        cx.notify();
    }

    fn failure_gone(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(failing) = self.to_test.failing.get_mut(id) {
            failing.sending = false;
            failing.gone = true;
        }
        cx.notify();
    }

    /// Manda el mensaje por el camino de siempre. A un subagente cuyo worktree ya se quitó
    /// se le rearma antes.
    fn deliver_failure(&mut self, key: String, message: String, id: String, cx: &mut Context<Self>) {
        let work = self
            .chats
            .iter()
            .find(|c| c.key == key && !c.busy)
            .and_then(|c| c.delegation.as_ref())
            .filter(|d| d.hold.is_none())
            .and_then(|d| d.worktree.clone())
            .filter(|work| !work.path.is_dir());
        let Some(work) = work else {
            self.send_failure_message(key, message, id, cx);
            return;
        };
        // Un proceso que siga abierto está parado en la carpeta que ya no existe.
        if self.chats.iter().any(|c| c.key == key && c.live) {
            self.retire(&key, cx);
        }
        let restore = cx.background_executor().spawn(async move { super::child_worktree::restore_blocking(&work) });
        cx.spawn(async move |this, cx| {
            let restored = restore.await;
            let _ = this.update(cx, |view, cx| match restored {
                Ok(restored) => {
                    if let Some(chat) = view.chats.iter_mut().find(|c| c.key == key) {
                        // La subcarpeta donde trabajaba puede no estar en el commit: queda en la raíz.
                        if !chat.cwd.is_dir() {
                            chat.cwd = restored.work.path.clone();
                        }
                        if let Some(delegation) = chat.delegation.as_mut() {
                            delegation.worktree = Some(restored.work);
                        }
                    }
                    view.send_failure_message(key, message, id, cx);
                }
                Err(error) => {
                    if let Some(failing) = view.to_test.failing.get_mut(&id) {
                        failing.sending = false;
                    }
                    view.show_toast_for(error, 7000, cx);
                }
            });
        })
        .detach();
    }

    /// Ocupada (o guardando su turno), a la cola; si no, sale ya y retoma la sesión si hace
    /// falta. Con eso la prueba sale de la lista: vuelve cuando el agente la anote de nuevo.
    fn send_failure_message(&mut self, key: String, message: String, id: String, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            self.failure_gone(&id, cx);
            return;
        };
        let held = chat.delegation.as_ref().is_some_and(|d| d.hold.is_some());
        let queued = chat.busy || held;
        if queued {
            chat.enqueue(message, Vec::new(), Vec::new());
            if held {
                self.delegate_defers_queue(&key, false);
            }
        } else {
            // `push_user` puede ponerle de título este mensaje: queda el que tenía.
            let title = chat.title.clone();
            self.dispatch_message(key.clone(), message, Vec::new(), Vec::new(), cx);
            if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
                chat.title = title;
            }
        }
        self.to_test.failing.remove(&id);
        self.to_test.open.remove(&id);
        self.show_toast(tr(if queued { "pill.code.toTest.queued" } else { "pill.code.toTest.sent" }), cx);
        // Si no se guarda, la fila sigue a la vista.
        self.change_to_test(move |items| drop(to_test::take(items, &id)), |_, _| {}, cx);
        cx.notify();
    }

    /// «Funciona»: sale de la lista, con «Deshacer».
    fn works(&mut self, item: Item, cx: &mut Context<Self>) {
        let id = item.id.clone();
        self.to_test.failing.remove(&id);
        self.to_test.open.remove(&id);
        self.to_test.items.retain(|other| other.id != id);
        self.to_test.undo = Some(item.clone());
        let failed = move |view: &mut Self, cx: &mut Context<Self>| {
            if view.to_test.undo.as_ref().is_some_and(|undo| undo.id == item.id) {
                view.to_test.undo = None;
            }
            // Sigue guardada: vuelve a la vista, aunque tampoco se pueda releer.
            to_test::restore(&mut view.to_test.items, item);
            view.load_to_test(cx);
        };
        self.change_to_test(move |items| drop(to_test::take(items, &id)), failed, cx);
        cx.notify();
    }

    fn undo_works(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.to_test.undo.take() {
            let kept = item.clone();
            // Sin guardar, el «Deshacer» vuelve para reintentarlo.
            let failed = move |view: &mut Self, _: &mut Context<Self>| view.to_test.undo = Some(kept);
            self.change_to_test(move |items| to_test::restore(items, item), failed, cx);
            cx.notify();
        }
    }

    /// La sección «Por probar» del panel. Sin nada que probar (ni que deshacer), no se dibuja.
    pub(super) fn to_test_section(&self, menu: gpui_m3::Menu, cx: &mut Context<Self>) -> gpui_m3::Menu {
        let mut menu = menu.scroll_handle(self.to_test.scroll.clone());
        let total = self.to_test.items.len();
        if total == 0 && self.to_test.undo.is_none() {
            return menu;
        }
        let scheme = *gpui_m3::Theme::of(cx);
        // Una marca sin alto: al entrar por el chip, el panel baja hasta aquí una sola vez, ya con
        // «Pendientes» cargado: antes no hay contenido abajo y se quedaría a medio camino.
        let settled = self.pending.items.is_some();
        let reveal = self.to_test.reveal.clone();
        let scroll = self.to_test.scroll.clone();
        menu = menu.item(
            div().relative().h(px(0.)).child(
                canvas(
                    move |bounds, window, _| {
                        if reveal.get() {
                            reveal.set(!settled);
                            let offset = scroll.offset();
                            scroll.set_offset(point(offset.x, offset.y - (bounds.top() - scroll.bounds().top())));
                            window.on_next_frame(|window, _| window.refresh());
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            ),
        );
        menu = menu.section(tr("pill.code.toTest.title"));
        if let Some(gone) = &self.to_test.undo {
            menu = menu.item(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(6.))
                    .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(12.5)).text_color(scheme.on_surface_variant).child(tf("pill.code.toTest.marked", &[("title", &gone.title)])))
                    .child(
                        Button::new("to-test-undo", tr("pill.code.toTest.undo"))
                            .text()
                            .size(ButtonSize::Small)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.undo_works(cx))),
                    )
                    .into_any_element(),
            );
        }
        let shown = if self.to_test.show_all { total } else { total.min(ROWS_SHOWN) };
        for item in self.to_test.items.iter().take(shown) {
            menu = menu.item(self.to_test_row(item, scheme, cx));
        }
        if total > ROWS_SHOWN {
            let label = if self.to_test.show_all { tr("pill.code.toTest.showLess").to_string() } else { tf("pill.code.toTest.showAll", &[("n", &total)]) };
            menu = menu.item(
                div()
                    .px(px(12.))
                    .py(px(4.))
                    .child(Button::new("to-test-toggle-all", label).text().size(ButtonSize::Small).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.to_test.show_all = !view.to_test.show_all;
                        cx.notify();
                    })))
                    .into_any_element(),
            );
        }
        menu
    }

    /// Una fila: título, proyecto y hace cuánto; desplegada, los pasos, lo esperado y el
    /// comando. Las acciones están siempre.
    fn to_test_row(&self, item: &Item, scheme: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        let id = item.id.clone();
        let open = self.to_test.open.contains(&id);
        let named = |part: &str| SharedString::from(format!("to-test-{part}:{id}"));
        let project = self.workspaces.get(item.workspace).map(|w| w.name.clone()).unwrap_or_else(|| item.project.clone());
        let project = if item.workspace == LOOSE || project.is_empty() { tr("pill.code.sidebar.noProject").to_string() } else { project };
        let toggle = id.clone();
        let header = div()
            .id(named("head"))
            .flex()
            .items_start()
            .gap(px(6.))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                if !view.to_test.open.remove(&toggle) {
                    view.to_test.open.insert(toggle.clone());
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(div().w_full().min_w(px(0.)).when(!open, |el| el.truncate()).text_size(px(13.)).text_color(scheme.on_surface).child(item.title.clone()))
                    .child(div().w_full().min_w(px(0.)).truncate().text_size(px(12.)).line_height(px(16.)).text_color(scheme.on_surface_variant).child(subtitle(&project, &super::sidebar::ago(item.updated_ms as f64)))),
            )
            .child(Icon::new("chevron-right").size(px(16.)).color(scheme.on_surface_variant).when(open, |icon| icon.rotate(std::f32::consts::FRAC_PI_2)));
        let mut col = div().px(px(12.)).py(px(8.)).flex().flex_col().gap(px(6.)).child(header);

        if open {
            let mut detail = div().flex().flex_col().gap(px(4.)).text_size(px(12.5)).line_height(px(17.)).text_color(scheme.on_surface);
            for (number, step) in item.steps.iter().enumerate() {
                detail = detail.child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(div().flex_none().w(px(14.)).text_color(scheme.on_surface_variant).child(format!("{}.", number + 1)))
                        .child(div().flex_1().min_w(px(0.)).child(step.clone())),
                );
            }
            if let Some(expected) = &item.expected {
                detail = detail
                    .child(div().pt(px(2.)).text_size(px(12.)).text_color(scheme.on_surface_variant).child(tr("pill.code.toTest.expected")))
                    .child(div().child(expected.clone()));
            }
            if let Some(command) = &item.command {
                let copy = command.clone();
                detail = detail.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(12.))
                        .bg(scheme.surface_container_high)
                        .px(px(10.))
                        .py(px(6.))
                        // Entero, sin recortar: lo que se copia tiene que verse.
                        .child(div().flex_1().min_w(px(0.)).font_family(super::style::t().mono).text_size(px(11.5)).child(command.clone()))
                        .child(Button::new(named("copy"), tr("pill.code.toTest.copy")).text().size(ButtonSize::Small).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            view.show_toast(tr("pill.code.toTest.copied"), cx);
                        }))),
                );
            }
            col = col.child(detail);
        }

        let failing = self.to_test.failing.get(&id);
        let (works, go, fail) = (item.clone(), item.clone(), id.clone());
        col = col.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .child(Button::new(named("works"), tr("pill.code.toTest.works")).tonal().size(ButtonSize::Small).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.works(works.clone(), cx))))
                .when(failing.is_none(), |el| {
                    el.child(Button::new(named("failed"), tr("pill.code.toTest.failed")).text().size(ButtonSize::Small).on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.open_failing(fail.clone(), window, cx))))
                })
                .child(Button::new(named("go"), tr("pill.code.toTest.goTo")).text().size(ButtonSize::Small).on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.go_to_tested(go.clone(), window, cx)))),
        );

        if let Some(failing) = failing {
            let empty = failing.field.read(cx).text().trim().is_empty();
            let (send, cancel) = (id.clone(), id.clone());
            let mut buttons = div().flex().flex_wrap().items_center().gap(px(4.));
            if failing.gone {
                let message = failure_message(&item.title, &failing.field.read(cx).text());
                buttons = buttons.child(Button::new(named("copy-text"), tr("pill.code.toTest.copyText")).tonal().size(ButtonSize::Small).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(message.clone()));
                    view.show_toast(tr("pill.code.toTest.copied"), cx);
                })));
            } else {
                buttons = buttons.child(
                    Button::new(named("send"), tr(if failing.sending { "pill.code.toTest.sending" } else { "pill.code.toTest.send" }))
                        .tonal()
                        .size(ButtonSize::Small)
                        .disabled(empty || failing.sending)
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.send_failure(&send, window, cx))),
                );
            }
            buttons = buttons.child(Button::new(named("cancel"), tr("pill.code.toTest.cancel")).text().size(ButtonSize::Small).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.to_test.failing.remove(&cancel);
                cx.notify();
            })));
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().rounded(px(12.)).border_1().border_color(scheme.outline_variant).px(px(10.)).py(px(8.)).text_size(px(13.)).text_color(scheme.on_surface).child(failing.field.clone()))
                    .when(failing.gone, |el| el.child(div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.warning).child(tr("pill.code.toTest.gone"))))
                    .child(buttons),
            );
        }
        col.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_fallo_cita_la_prueba_y_deja_lo_escrito_tal_cual() {
        let message = failure_message("Arrastrar {title}", "no queda fija\n  al soltar {n}");
        assert!(message.contains("«Arrastrar {title}»") || message.contains("“Arrastrar {title}”"), "{message}");
        assert!(message.ends_with("\n\nno queda fija\n  al soltar {n}"), "{message}");
    }

    #[test]
    fn la_segunda_linea_omite_lo_que_falta() {
        assert_eq!(subtitle("atic", "5 min"), "atic · 5 min");
        assert_eq!(subtitle("", "5 min"), "5 min");
    }
}
