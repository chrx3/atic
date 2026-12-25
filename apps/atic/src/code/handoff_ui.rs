//! La vista del relevo (`handoff.rs`): pedir el resumen, revisarlo y abrir la conversación
//! que continúa.

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, SharedString, Window};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use crate::i18n::{t, tf};
use crate::text_area::TextArea;

use super::chat::{Chat, Item};
use super::handoff::{self, Probe, Stage};
use super::transfer::{self, TransferMark};
use super::view::{code_bg, r_card};
use super::{migrate, permissions, style, CodeView};

/// Las filas con que parte la caja de revisión y el alto en que deja de crecer.
const DRAFT_ROWS: usize = 8;
const DRAFT_MAX_H: f32 = 300.0;

impl CodeView {
    /// ¿Se le puede ofrecer el relevo a `key`? Barato: se mira al dibujar.
    pub(super) fn can_handoff(&self, key: &str) -> bool {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return false;
        };
        // Con el aviso de «otro Atic» a la vista, primero se resuelve ese.
        if self.elsewhere.get(key).is_some_and(super::elsewhere::Elsewhere::showing) {
            return false;
        }
        let children = |c: &&Chat| c.delegation.as_ref().is_some_and(|d| d.parent == key);
        handoff::can_offer(Probe {
            has_messages: chat.items.iter().any(|i| matches!(i, Item::User { .. })),
            busy: chat.busy,
            starting: chat.starting,
            permissions: !chat.permissions.is_empty(),
            waiting: chat.pending(&self.chats).any()
                || self.chats.iter().filter(children).any(|c| {
                    c.delegation.as_ref().is_some_and(|d| d.owes_delivery()) || self.queued_children.iter().any(|(queued, _)| *queued == c.key)
                }),
            queued: !chat.queued.is_empty(),
            delegated: chat.delegation.is_some(),
            unsent_context: chat.items.iter().any(|i| matches!(i, Item::Transfer(mark) if !mark.sent)),
            in_progress: !matches!(chat.handoff, None | Some(Stage::Failed)),
        })
    }

    /// Le pide al agente de `key` el resumen, en un turno normal de su conversación.
    pub(super) fn start_handoff(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.can_handoff(key) {
            return;
        }
        let request = handoff::request(t("pill.code.handoff.request"), &handoff::headings());
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.begin_handoff();
        }
        self.handoff_drafts.remove(key);
        self.send_hidden(key.to_string(), request, true, cx);
    }

    /// Terminó el turno: si trajo un resumen, pasa a la caja de revisión.
    pub(super) fn handoff_ready(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        let Some(Stage::Ready(summary)) = chat.handoff.clone() else {
            return;
        };
        chat.handoff = Some(Stage::Review { mechanical: false });
        self.put_handoff_draft(key, &summary, cx);
    }

    fn put_handoff_draft(&mut self, key: &str, text: &str, cx: &mut Context<Self>) {
        let look = style::t();
        let area = cx.new(|cx| {
            let mut area = TextArea::new(t("pill.code.handoff.placeholder"), look.text, look.muted, look.accent, cx);
            // El cursor al principio: se lee desde arriba.
            area.set_text_at(text, 0, cx);
            area
        });
        cx.subscribe(&area, |_, _, _: &crate::text_input::Changed, cx| cx.notify()).detach();
        self.handoff_drafts.insert(key.to_string(), area);
    }

    /// Al cambiar de tema, las cajas de revisión toman sus colores.
    pub(super) fn recolor_handoff_drafts(&mut self, cx: &mut Context<Self>) {
        let look = style::settled();
        for area in self.handoff_drafts.values() {
            area.update(cx, |area, cx| area.set_colors(look.text, look.muted, look.accent, cx));
        }
    }

    /// El agente no pudo escribirlo: se revisa el paquete que arma un traspaso.
    fn handoff_fallback(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let origin = self.migrate_origin_label(chat);
        let snapshot = chat.snapshot_before_handoff(&origin);
        let budget = migrate::budget_for(chat.acp.unwrap_or("claude"), "", migrate::TransferMode::Summary);
        let text = migrate::render_prompt(&migrate::build_transfer(&snapshot, &origin, budget));
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.handoff = Some(Stage::Review { mechanical: true });
        }
        self.put_handoff_draft(key, &text, cx);
        cx.notify();
    }

    fn cancel_handoff(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.handoff = None;
        }
        self.handoff_drafts.remove(key);
        cx.notify();
    }

    /// «Empezar»: la conversación nueva, con lo mismo que la anterior y el resumen pendiente
    /// para su primer mensaje. La anterior queda como está.
    fn confirm_handoff(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let summary = self.handoff_drafts.get(key).map(|area| area.read(cx).text().trim().to_string()).unwrap_or_default();
        if summary.is_empty() {
            self.show_toast(t("pill.code.handoff.empty"), cx);
            return;
        }
        let new_key = self.new_key();
        let Some(old) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let mut chat = Chat::new(new_key.clone(), old.workspace, old.cwd.clone());
        chat.acp = old.acp;
        chat.account = old.account.clone();
        match old.acp {
            None => {
                let config = self.configs.get(old.workspace);
                chat.want_model = Some(old.chosen_model(&config));
                chat.want_effort = Some(old.chosen_effort(&config));
            }
            Some(cli) => {
                chat.acp_cfg = old.acp_cfg.clone();
                if chat.acp_cfg.is_empty() {
                    // Sin saber en qué modo estaba, el del agente: el del borrador podría
                    // no preguntar.
                    chat.acp_cfg = self.acp_drafts.get(cli).cloned().unwrap_or_default();
                    chat.acp_cfg.mode = None;
                }
            }
        }
        chat.title = handoff::next_title(&old.title);
        chat.relay = true;
        let provider = old.acp.unwrap_or("claude").to_string();
        chat.items.push(Item::Transfer(TransferMark {
            from_provider: provider.clone(),
            from_label: old.title.clone(),
            to_provider: provider,
            to_label: self.migrate_origin_label(old),
            turns: old.items.iter().filter(|i| matches!(i, Item::User { .. })).count(),
            prompt: handoff::context(&tf("pill.code.handoff.contextLead", &[("titulo", &old.title)]), &summary),
            at_ms: transfer::now_ms(),
            prev_session: old.listed_session().map(str::to_string),
            prev_account: None,
            sent: false,
            handoff: true,
            unavailable: false,
            retry_budget: 0,
            retry_tries: 0,
            at: std::time::Instant::now(),
        }));
        // «Permitir todo» vale por conversación: la continuación sigue como estaba.
        if permissions::allows_all(key) {
            permissions::mark_allow_all(&new_key);
        }
        self.chats.push(chat);
        self.cancel_handoff(key, cx);
        self.page = super::Page::Chat;
        self.new_pick = false;
        self.select_chat(new_key, window, cx);
        self.focus_composer(window, cx);
    }

    /// Sobre la caja: el resumen para revisar o el aviso de que no salió.
    pub(super) fn handoff_card(&self, chat: &Chat, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_m3::{Banner, Button};
        let key = chat.key.clone();
        let cancel = {
            let key = key.clone();
            cx.listener(move |view, _: &ClickEvent, _, cx| view.cancel_handoff(&key, cx))
        };
        let mechanical = match chat.handoff.as_ref()? {
            Stage::Asking | Stage::Ready(_) => return None,
            Stage::Failed => {
                let target = key.clone();
                let fallback = cx.listener(move |view, _: &ClickEvent, _, cx| view.handoff_fallback(&target, cx));
                return Some(
                    Banner::new(SharedString::from(format!("handoff-failed-{key}")))
                        .icon("gauge")
                        .text(t("pill.code.handoff.failed"))
                        .warning()
                        .action(Button::new("handoff-fallback", t("pill.code.handoff.useFallback")).tonal().on_click(fallback))
                        .dismiss_label(t("pill.code.view.hideNotice"))
                        .on_dismiss(cancel)
                        .into_any_element(),
                );
            }
            Stage::Review { mechanical } => *mechanical,
        };
        let area = self.handoff_drafts.get(&key)?.clone();
        let height = area.read(cx).content_height(DRAFT_ROWS).min(px(DRAFT_MAX_H));
        let look = style::t();
        let start = cx.listener(move |view, _: &ClickEvent, window, cx| view.confirm_handoff(&key, window, cx));
        let hint = if mechanical { t("pill.code.handoff.reviewMechanical") } else { t("pill.code.handoff.reviewHint") };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .rounded(px(r_card()))
                .bg(look.raised)
                .border_1()
                .border_color(look.border)
                .text_color(look.text)
                .child(div().type_style(type_scale::TITLE_SMALL).child(t("pill.code.handoff.reviewTitle")))
                .child(div().text_size(px(12.5)).text_color(look.muted).child(hint))
                .child(div().p(px(10.)).rounded(px(12.)).bg(code_bg()).text_size(px(13.)).child(div().h(height).child(area)))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("handoff-cancel", t("pill.code.handoff.cancel")).text().on_click(cancel))
                        .child(Button::new("handoff-start", t("pill.code.handoff.start")).filled().on_click(start)),
                )
                .into_any_element(),
        )
    }

    /// El separador de un relevo, al principio de la conversación nueva: de cuál viene, el
    /// enlace para abrirla y el resumen plegado.
    pub(super) fn relay_mark(&self, chat: &Chat, index: usize, mark: &TransferMark, cx: &mut Context<Self>) -> AnyElement {
        let id = format!("relay-{}-{index}", chat.key);
        let open = self.expanded.contains(&id);
        let look = style::t();
        let link = mark.prev_session.is_some().then(|| {
            let key = chat.key.clone();
            gpui_m3::Button::new(SharedString::from(format!("{id}-open")), t("pill.code.handoff.openPrev"))
                .text()
                .icon("export")
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.open_prev_session(&key, index, window, cx)))
        });
        let toggle = {
            let id = id.clone();
            div()
                .id(SharedString::from(format!("{id}-toggle")))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_color(look.muted)
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    if !view.expanded.remove(&id) {
                        view.expanded.insert(id.clone());
                    }
                    cx.notify();
                }))
                .child(svg().path(if open { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" }).size(px(13.)).flex_none().text_color(look.muted))
                .child(t("pill.code.handoff.context"))
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .py(px(6.))
            .text_size(px(12.))
            .child(
                div()
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_color(look.muted)
                    .child(svg().path("icons/history.svg").size(px(14.)).flex_none().text_color(look.muted))
                    .child(div().min_w(px(0.)).truncate().child(tf("pill.code.handoff.continues", &[("titulo", &mark.from_label)]))),
            )
            .children(link)
            .child(toggle)
            .when(open, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("{id}-summary")))
                        .w_full()
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .p(px(10.))
                        .rounded(px(12.))
                        .bg(code_bg())
                        .text_color(look.muted)
                        .child(gpui_m3::SelectableText::new(SharedString::from(format!("{id}-summary-text")), mark.prompt.clone())),
                )
            })
            .into_any_element()
    }
}
