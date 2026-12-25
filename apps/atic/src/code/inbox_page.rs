//! La página «Por revisar»: todo lo que espera a la persona en un solo lugar. Primero los trabajos
//! que dejaron los subagentes en sus copias (integrarlos, mirar qué cambian o descartarlos) y
//! después lo que un agente terminó y solo la persona puede probar.
//!
//! Se llega desde la barra lateral, con su contador, y desde «Revisar» en el resultado de cada
//! subagente. Solo dibuja: las acciones viven en `pending_panel` y `to_test_panel`, y todo el git
//! va en segundo plano.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, SharedString};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use gpui_m3::{corner, Badge, Button, ButtonSize, Diff, DiffView, EmptyState, Icon, IconButton, Scheme, ShapeName, Tone};

use super::pending_panel::{clave_de, repartir, UNDO};
use super::worktree_pending::{FileChange, Pending};
use super::{CodeView, Page};
use crate::i18n::{t as tr, tf};

/// Cuántos trabajos se ven sin desplegarlos todos.
const WORKS_SHOWN: usize = 8;
/// Cuántos archivos de un trabajo se listan.
const FILES_SHOWN: usize = 60;
/// Un diff más largo no se dibuja aquí.
const PATCH_MAX: usize = 400_000;
/// El ancho de lectura de la página.
const PAGE_W: f32 = 760.;

/// Los cambios de un trabajo, leídos al abrir «Ver cambios».
enum Changes {
    Loading,
    Ready(Vec<FileView>),
    Failed(String),
}

struct FileView {
    path: String,
    added: usize,
    removed: usize,
    /// `None`: es binario, muy largo o solo cambió de nombre.
    diff: Option<Rc<Diff>>,
}

#[derive(Default)]
pub(super) struct InboxState {
    /// Por trabajo (`clave_de`). Se releen cada vez que se abren.
    changes: HashMap<String, Changes>,
    /// El trabajo por el que se entró: va primero.
    focus: Option<String>,
}

fn changes_id(key: &str) -> String {
    format!("inbox-changes:{key}")
}

/// «hace 5 min», o «ahora».
fn hace(unix: i64) -> Option<String> {
    if unix <= 0 {
        return None;
    }
    let ago = super::sidebar::ago(unix as f64);
    Some(if ago == tr("pill.code.sidebar.now") { ago } else { tf("pill.code.inbox.ago", &[("time", &ago)]) })
}

/// De dónde salió un trabajo: proyecto (si no es el abierto) · qué conversación lo pidió · cuándo.
fn origen(item: &Pending, cuando: Option<String>, con_repo: bool) -> String {
    let repo = con_repo.then(|| item.repo_name.clone());
    let from = item.from.as_ref().map(|from| tf("pill.code.inbox.requestedBy", &[("title", from)]));
    [repo, from, cuando].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

fn cuantos_archivos(n: usize) -> String {
    if n == 1 { tr("pill.code.worktree.oneFile").to_string() } else { tf("pill.code.worktree.manyFiles", &[("n", &n)]) }
}

/// Un texto con su botón a la derecha, en una franja.
pub(super) fn notice(text: String, button: Button, scheme: Scheme) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .pl(px(16.))
        .pr(px(8.))
        .py(px(8.))
        .rounded(corner::LI)
        .bg(scheme.surface_container_low)
        .child(div().flex_1().min_w(px(0.)).type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface_variant).child(text))
        .child(button.text())
        .into_any_element()
}

/// El título de una parte de la página y, debajo, qué es.
fn heading(title: &'static str, about: &'static str, scheme: Scheme) -> AnyElement {
    div()
        .pt(px(12.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().type_emphasized(type_scale::TITLE_LARGE).text_color(scheme.on_surface).child(title))
        .child(div().type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface_variant).child(about))
        .into_any_element()
}

impl CodeView {
    /// Cuánto espera a la persona: los trabajos del proyecto abierto y lo «Por probar».
    pub(super) fn inbox_count(&self) -> usize {
        let trabajos = self.pending.items.as_ref().map_or(0, |items| repartir(items, &self.pending.repos, self.workspaces.active().map(|w| w.id)).1.len());
        trabajos + self.to_test.items.len()
    }

    /// ¿Va la entrada en la barra? Con algo que mirar, aunque sea de otro proyecto o por deshacer.
    pub(super) fn inbox_listed(&self) -> bool {
        self.page == Page::Inbox || !self.to_test.items.is_empty() || !self.pending.undo.is_empty() || self.pending.items.as_ref().is_some_and(|items| !items.is_empty())
    }

    /// Abre la página, releyendo lo que muestra.
    pub(super) fn open_inbox(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.pop = None;
        self.inbox.focus = None;
        self.page = Page::Inbox;
        self.ensure_pending(cx);
        self.opened_to_test(cx);
        cx.notify();
    }

    /// Abre la página en lo que dejó un hijo: primero en la lista y con sus cambios a la vista.
    pub(super) fn review_child(&mut self, key: &str, cx: &mut Context<Self>) {
        let item = self.pending_of_child(key).cloned();
        self.open_inbox(cx);
        if let Some(item) = item {
            let clave = clave_de(&item);
            let (_, _, otros) = repartir(self.pending.items.as_deref().unwrap_or_default(), &self.pending.repos, self.workspaces.active().map(|w| w.id));
            if otros.iter().any(|otro| clave_de(otro) == clave) {
                self.pending.others = true;
            }
            self.inbox.focus = Some(clave.clone());
            if self.expanded.insert(changes_id(&clave)) {
                self.read_work_changes(item, cx);
            }
        }
    }

    /// `CODE_OPEN=inbox:open` (o `inbox:end`, desde el final): la página con sus estados abiertos, para una captura: los cambios del
    /// primer trabajo, la pregunta al descartar el segundo y «Más» en el resto y en los otros proyectos.
    pub(super) fn open_inbox_for_capture(&mut self, end: bool, cx: &mut Context<Self>) {
        self.open_inbox(cx);
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
            let done = this.update(cx, |view, cx| {
                let Some(items) = view.pending.items.clone() else {
                    return false;
                };
                let (_, propios, otros) = repartir(&items, &view.pending.repos, view.workspaces.active().map(|w| w.id));
                view.expanded.extend(otros.into_iter().map(|item| format!("pending-more:{}", clave_de(item))));
                for (index, item) in propios.into_iter().enumerate() {
                    let key = clave_de(item);
                    match index {
                        0 => {
                            view.expanded.insert(changes_id(&key));
                            view.read_work_changes(item.clone(), cx);
                        }
                        1 => drop(view.expanded.insert(format!("pending-confirm:{key}"))),
                        _ => drop(view.expanded.insert(format!("pending-more:{key}"))),
                    }
                }
                view.pending.others = true;
                if end {
                    view.scroll_for("inbox").scroll_to_bottom();
                }
                cx.notify();
                true
            });
            if !matches!(done, Ok(false)) {
                break;
            }
        })
        .detach();
    }

    fn read_work_changes(&mut self, item: Pending, cx: &mut Context<Self>) {
        let key = clave_de(&item);
        self.inbox.changes.insert(key.clone(), Changes::Loading);
        let read = cx.background_executor().spawn(async move {
            let files = super::worktree_pending::changes(&item)?;
            let diff = |file: &FileChange| (!file.patch.is_empty() && file.patch.len() <= PATCH_MAX).then(|| Diff::from_unified(&file.patch));
            Ok::<_, String>(files.into_iter().map(|file| (diff(&file), file)).collect::<Vec<_>>())
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |view, cx| {
                let changes = match read {
                    Ok(files) => {
                        // Con un solo archivo, su diff va abierto.
                        if let [(_, only)] = files.as_slice() {
                            view.expanded.insert(format!("inbox-file:{key}:{}", only.path));
                        }
                        Changes::Ready(files.into_iter().map(|(diff, file)| FileView { path: file.path, added: file.added, removed: file.removed, diff: diff.map(Rc::new) }).collect())
                    }
                    Err(error) => Changes::Failed(error),
                };
                view.inbox.changes.insert(key, changes);
                cx.notify();
            });
        })
        .detach();
    }

    /// La página entera.
    pub(super) fn inbox_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let mut col = div().w_full().max_w(px(PAGE_W)).mx_auto().px(px(24.)).pt(px(4.)).pb(px(40.)).flex().flex_col().gap(px(12.));

        let descartado = match self.pending.undo.as_slice() {
            [] => None,
            [gone] => Some(tf("pill.code.pending.discardedRow", &[("title", &gone.title)])),
            varios => Some(tf("pill.code.pending.cleaned", &[("n", &varios.len())])),
        };
        let hay_deshacer = descartado.is_some();
        if let Some(text) = descartado {
            let undo = Button::new("pending-undo-discard", tr("pill.code.pending.undo"))
                .disabled(self.pending.busy.contains(UNDO))
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.undo_pending_discard(cx)));
            col = col.child(notice(text, undo, scheme));
        }

        let pruebas = self.to_test_cards(scheme, cx);
        let leido = self.pending.items.is_some();
        let (listos, mut propios, otros) = repartir(self.pending.items.as_deref().unwrap_or_default(), &self.pending.repos, self.workspaces.active().map(|w| w.id));
        if leido && !hay_deshacer && listos.is_empty() && propios.is_empty() && otros.is_empty() && pruebas.is_empty() {
            col = col.child(
                div().pt(px(72.)).flex().justify_center().child(
                    EmptyState::new("inbox-empty").shape(ShapeName::Cookie9).icon("check").title(tr("pill.code.inbox.emptyTitle")).text(tr("pill.code.inbox.emptyText")),
                ),
            );
            return self.inbox_scroll(col.into_any_element());
        }

        let nota = |text: &'static str| div().type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface_variant).child(text);
        if !leido {
            col = col.child(nota(tr("pill.code.pending.loading")));
        } else if !propios.is_empty() || !otros.is_empty() {
            col = col.child(heading(tr("pill.code.inbox.workTitle"), tr("pill.code.inbox.workAbout"), scheme));
            if propios.is_empty() {
                col = col.child(nota(tr("pill.code.pending.empty")));
            }
        }
        // Se entró por uno: va primero, y no queda fuera por el tope.
        let focus = self.inbox.focus.as_deref();
        propios.sort_by_key(|item| focus != Some(clave_de(item).as_str()));
        let total = propios.len();
        let shown = if self.pending.show_all { total } else { total.min(WORKS_SHOWN) };
        for item in propios.iter().take(shown) {
            col = col.child(self.work_card(item, false, scheme, cx));
        }
        if total > WORKS_SHOWN {
            let label = if self.pending.show_all { tr("pill.code.pending.showLess").to_string() } else { tf("pill.code.pending.showAll", &[("n", &total)]) };
            col = col.child(div().flex().child(Button::new("pending-toggle-all", label).text().on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.pending.show_all = !view.pending.show_all;
                cx.notify();
            }))));
        }

        if !pruebas.is_empty() {
            col = col.child(heading(tr("pill.code.toTest.title"), tr("pill.code.inbox.testAbout"), scheme)).children(pruebas);
        }

        if !listos.is_empty() {
            let text = if listos.len() == 1 { tr("pill.code.pending.doneOne").to_string() } else { tf("pill.code.pending.doneMany", &[("n", &listos.len())]) };
            let clean = Button::new("pending-clean", tr("pill.code.pending.clean"))
                .disabled(listos.iter().any(|item| self.pending.busy.contains(&clave_de(item))))
                .tooltip(listos.iter().take(8).map(|item| item.title.clone()).collect::<Vec<_>>().join("\n"))
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.clean_incorporated(cx)));
            col = col.child(notice(text, clean, scheme));
        }
        if !otros.is_empty() {
            let open = self.pending.others;
            let label = if open { tr("pill.code.pending.othersHide").to_string() } else { tf("pill.code.pending.others", &[("n", &otros.len())]) };
            col = col.child(div().flex().child(
                Button::new("pending-toggle-others", label).text().icon(if open { "chevron-down" } else { "chevron-right" }).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                    view.pending.others = !view.pending.others;
                    cx.notify();
                })),
            ));
            if open {
                for item in otros {
                    col = col.child(self.work_card(item, true, scheme, cx));
                }
            }
        }
        self.inbox_scroll(col.into_any_element())
    }

    fn inbox_scroll(&self, content: AnyElement) -> AnyElement {
        let scroll = self.scroll_for("inbox");
        let page = div().id("inbox").track_scroll(&scroll).flex_1().min_h(px(0.)).overflow_y_scroll().child(content);
        super::view::with_scrollbar(page, "inbox-bar", scroll).into_any_element()
    }

    /// Un trabajo: qué es y de dónde salió, cuánto cambia y qué hacer con él. Lo técnico y lo que
    /// se usa poco va en «Más»; lo delicado se confirma en la misma tarjeta (`self.expanded`).
    fn work_card(&self, item: &Pending, con_repo: bool, scheme: Scheme, cx: &mut Context<Self>) -> AnyElement {
        let key = clave_de(item);
        let named = |part: &str| SharedString::from(format!("pending-{part}:{key}"));
        let busy = self.pending.busy.contains(&key);
        let confirm_id = format!("pending-confirm:{key}");
        let confirming = self.expanded.contains(&confirm_id);
        let force_id = format!("pending-force:{key}");
        let forcing = self.expanded.contains(&force_id);
        let more_id = format!("pending-more:{key}");
        let more = self.expanded.contains(&more_id);
        let showing = self.expanded.contains(&changes_id(&key));

        // Lo secundario, tras «Más».
        let toggle_id = more_id;
        let more_button = IconButton::new(named("more"), "more")
            .size(px(32.))
            .selected(more)
            .tooltip(if more { tr("pill.code.pending.less") } else { tr("pill.code.pending.more") })
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                if !view.expanded.remove(&toggle_id) {
                    view.expanded.insert(toggle_id.clone());
                }
                cx.notify();
            }));
        let from = origen(item, hace(item.changed_at), con_repo);
        let mut col = div().p(px(16.)).rounded(corner::LI).bg(scheme.surface_container).flex().flex_col().gap(px(10.)).child(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().type_emphasized(type_scale::TITLE_MEDIUM).text_color(scheme.on_surface).child(item.title.clone()))
                        .when(!from.is_empty(), |el| el.child(div().type_style(type_scale::BODY_SMALL).text_color(scheme.on_surface_variant).child(from))),
                )
                .child(more_button),
        );

        // Cuánto cambia y los avisos.
        let failed = self.fallo_su_comprobacion(item);
        col = col.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .type_style(type_scale::BODY_MEDIUM)
                .text_color(scheme.on_surface_variant)
                .child(cuantos_archivos(item.files))
                .child(cuenta(item.added, item.removed, scheme))
                .when(item.path.is_none(), |el| el.child(Badge::tonal(Tone::Secondary, tr("pill.code.pending.branchOnly")).height(px(20.))))
                .when(failed, |el| el.child(div().text_color(scheme.error).child(tr("pill.code.pending.checksFailed")))),
        );
        if !item.unique_ignored.is_empty() {
            let mut nombres = item.unique_ignored.iter().take(2).map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ");
            if item.unique_ignored.len() > 2 {
                nombres.push('…');
            }
            col = col.child(div().type_style(type_scale::BODY_SMALL).text_color(scheme.warning).child(tf("pill.code.pending.ignoredWarn", &[("files", &nombres)])));
        }
        // La revisión independiente, si la hay (o para pedirla, en «Más»).
        if more || self.review_of(&item.repo_root, &item.branch, cx).is_some() {
            let target = super::review_ui::Target {
                repo_root: item.repo_root.clone(),
                branch: item.branch.clone(),
                base: item.base.clone().or_else(|| item.destino.as_ref().map(|d| d.branch.clone())).unwrap_or_else(|| "HEAD".into()),
                path: item.path.clone(),
                title: item.title.clone(),
            };
            let merge = item.destino.is_some().then(|| super::review_ui::Merge::Pending(Box::new(item.clone())));
            col = col.child(self.review_block(&format!("pending:{key}"), target, busy, merge, cx));
        }

        let mut buttons = div().flex().flex_wrap().items_center().gap(px(8.));
        if let Some(destino) = &item.destino {
            let para_integrar = item.clone();
            let rama = super::worktree_card::elide_middle(&destino.branch, 24);
            let arm_id = force_id.clone();
            buttons = buttons.child(
                Button::new(named("integrate"), tf("pill.code.pending.integrate", &[("branch", &rama)]))
                    .tonal()
                    .icon("branch")
                    .tooltip(destino.path.display().to_string())
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        // Con cambios pedidos por el revisor o la comprobación fallida, primero se confirma.
                        if view.fallo_su_comprobacion(&para_integrar) {
                            view.expanded.insert(arm_id.clone());
                            cx.notify();
                        } else if !view.review_arms_merge(&para_integrar.repo_root, &para_integrar.branch, cx) {
                            view.integrate_pending(para_integrar.clone(), cx)
                        }
                    })),
            );
        }
        let (show_id, para_mirar) = (changes_id(&key), item.clone());
        buttons = buttons.child(
            Button::new(named("changes"), if showing { tr("pill.code.inbox.hideChanges") } else { tr("pill.code.worktree.viewChanges") }).outlined().on_click(cx.listener(
                move |view, _: &ClickEvent, _, cx| {
                    if !view.expanded.remove(&show_id) {
                        view.expanded.insert(show_id.clone());
                        view.read_work_changes(para_mirar.clone(), cx);
                    }
                    cx.notify();
                },
            )),
        );
        if !confirming {
            let arm_id = confirm_id.clone();
            buttons = buttons.child(Button::new(named("discard"), tr("pill.code.pending.discard")).text().disabled(busy).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.expanded.insert(arm_id.clone());
                cx.notify();
            })));
        }
        col = col.child(buttons);

        // Una pregunta con su sí y su no.
        let pregunta = |text: &'static str, yes: Button, no: Button| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .rounded(corner::L)
                .bg(scheme.surface_container_highest)
                .pl(px(14.))
                .pr(px(8.))
                .py(px(8.))
                .type_style(type_scale::BODY_MEDIUM)
                .text_color(scheme.on_surface)
                .child(div().flex_1().min_w(px(220.)).child(text))
                .child(yes.filled().size(ButtonSize::Compact))
                .child(no.text().size(ButtonSize::Compact))
        };
        let cancelar = |name: &str, id: String| {
            Button::new(named(name), tr("pill.code.pending.discardCancel")).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.expanded.remove(&id);
                cx.notify();
            }))
        };
        if forcing {
            let (para_integrar, yes_id) = (item.clone(), force_id.clone());
            let yes = Button::new(named("force-yes"), tr("pill.code.pending.mergeYes")).disabled(busy).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.expanded.remove(&yes_id);
                view.integrate_pending(para_integrar.clone(), cx);
            }));
            col = col.child(pregunta(tr("pill.code.pending.mergeAnyway"), yes, cancelar("force-no", force_id)));
        }
        if confirming {
            let (para_descartar, yes_id) = (item.clone(), confirm_id.clone());
            let yes = Button::new(named("discard-yes"), tr("pill.code.pending.discardYes")).disabled(busy).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.expanded.remove(&yes_id);
                view.discard_pending(para_descartar.clone(), cx);
            }));
            col = col.child(pregunta(tr("pill.code.pending.discardConfirm"), yes, cancelar("discard-no", confirm_id)));
        }

        if more {
            let mut detail = div().flex().flex_wrap().items_center().gap(px(4.));
            if let Some(dir) = item.path.clone() {
                let para_guardar = item.clone();
                detail = detail
                    .child(
                        Button::new(named("save"), tr("pill.code.pending.save"))
                            .text()
                            .size(ButtonSize::Compact)
                            .disabled(busy)
                            .tooltip(tr("pill.code.pending.saveTip"))
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.save_pending(para_guardar.clone(), cx))),
                    )
                    .child(Button::new(named("folder"), tr("pill.code.subagents.openFolder")).text().size(ButtonSize::Compact).on_click(move |_, _, _| {
                        let _ = crate::paths::open(&dir);
                    }));
            }
            let branch = if item.path.is_some() {
                tf("pill.code.inbox.branchAndSize", &[("branch", &item.branch), ("size", &super::subagents_panel::format_bytes(item.bytes))])
            } else {
                tf("pill.code.inbox.branch", &[("branch", &item.branch)])
            };
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(detail)
                    .child(div().type_style(type_scale::BODY_SMALL).text_color(scheme.on_surface_variant).child(branch)),
            );
        }
        if showing {
            col = col.child(self.work_changes(&key, scheme, cx));
        }
        col.into_any_element()
    }

    /// Los archivos de un trabajo; al tocar uno se abre su diff.
    fn work_changes(&self, key: &str, scheme: Scheme, cx: &mut Context<Self>) -> AnyElement {
        let nota = |text: String| div().type_style(type_scale::BODY_SMALL).text_color(scheme.on_surface_variant).child(text).into_any_element();
        let files = match self.inbox.changes.get(key) {
            None | Some(Changes::Loading) => return nota(tr("pill.code.inbox.readingChanges").to_string()),
            Some(Changes::Failed(error)) => return nota(error.clone()),
            Some(Changes::Ready(files)) if files.is_empty() => return nota(tr("pill.code.worktree.noChanges").to_string()),
            Some(Changes::Ready(files)) => files,
        };
        let mut list = div().flex().flex_col().gap(px(2.));
        for file in files.iter().take(FILES_SHOWN) {
            let id = format!("inbox-file:{key}:{}", file.path);
            let open = self.expanded.contains(&id);
            let (dir, name) = file.path.rsplit_once('/').map_or(("", file.path.as_str()), |(dir, name)| (dir, name));
            let toggle = id.clone();
            list = list.child(
                div()
                    .id(SharedString::from(id.clone()))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(36.))
                    .px(px(8.))
                    .rounded(corner::M)
                    .cursor_pointer()
                    .hover(|el| el.bg(scheme.surface_container_high))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if !view.expanded.remove(&toggle) {
                            view.expanded.insert(toggle.clone());
                        }
                        cx.notify();
                    }))
                    .child(Icon::new(if open { "chevron-down" } else { "chevron-right" }).size(px(16.)).color(scheme.on_surface_variant))
                    .child(div().flex_none().max_w(px(360.)).truncate().type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface).child(name.to_string()))
                    .child(div().flex_1().min_w(px(0.)).truncate().type_style(type_scale::BODY_SMALL).text_color(scheme.on_surface_variant).child(dir.to_string()))
                    .child(cuenta(file.added, file.removed, scheme)),
            );
            if open {
                list = list.child(match &file.diff {
                    Some(diff) => div()
                        .rounded(corner::M)
                        .overflow_hidden()
                        .child(
                            DiffView::from_diff(SharedString::from(format!("{id}-diff")), diff.clone())
                                .max_rows(120)
                                .show_all_label(super::tools::show_all)
                                .fold_label(super::tools::folded),
                        )
                        .into_any_element(),
                    None => div().px(px(32.)).py(px(4.)).child(nota(tr("pill.code.inbox.noPreview").to_string())).into_any_element(),
                });
            }
        }
        if files.len() > FILES_SHOWN {
            list = list.child(div().px(px(8.)).py(px(4.)).child(nota(tf("pill.code.inbox.moreFiles", &[("n", &(files.len() - FILES_SHOWN))]))));
        }
        list.into_any_element()
    }
}

/// «+120 −14», en verde y rojo; sin lo que es cero.
fn cuenta(added: usize, removed: usize, scheme: Scheme) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .gap(px(6.))
        .font_family(super::style::t().mono)
        .text_size(px(12.))
        .when(added > 0, |el| el.child(div().text_color(scheme.success).child(format!("+{added}"))))
        .when(removed > 0, |el| el.child(div().text_color(scheme.error).child(format!("−{removed}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_origen_dice_el_proyecto_solo_si_es_otro() {
        let mut item = Pending {
            repo_root: "/repos/atic".into(),
            repo_name: "atic".into(),
            key: None,
            path: None,
            branch: "atic/c1/c2-tema".into(),
            destino: None,
            base: None,
            title: "Arreglar la barra".into(),
            from: None,
            incorporated: false,
            ahead: 1,
            files: 1,
            added: 1,
            removed: 0,
            uncommitted: 0,
            changed_at: 0,
            bytes: 0,
            unique_ignored: Vec::new(),
        };
        assert_eq!(origen(&item, None, false), "");
        assert_eq!(origen(&item, Some("hace 2 h".into()), true), "atic · hace 2 h");
        item.from = Some("Mejorar Atic".into());
        let texto = origen(&item, Some("hace 2 h".into()), false);
        assert!(texto.contains("Mejorar Atic") && texto.ends_with(" · hace 2 h"), "{texto}");
    }
}
