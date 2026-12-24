//! La sección «Pendientes» del panel de subagentes: el trabajo de subagente que
//! terminó y espera una decisión — integrarlo, guardarlo para después (solo
//! queda su rama) o descartarlo. La lista y las acciones de git viven en
//! `worktree_pending`; aquí solo se dibuja y se lanza el trabajo en segundo
//! plano, nunca en el hilo de la interfaz.
//!
//! Nada continuo aquí: los botones se apagan mientras su fila trabaja y la
//! lista se cachea en la vista (`PendingState`), como las cuentas de carpetas
//! de `subagents_panel`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context};
use gpui_m3::{Button, ButtonSize};

use super::delegate::ChildState;
use super::child_worktree::ChildWorktree;
use super::worktree_pending::{Discarded, Merged, Pending};
use super::CodeView;
use crate::i18n::{t as tr, tf};

/// Cuántas filas se ven sin desplegarlas todas.
const ROWS_SHOWN: usize = 4;
/// La clave de `busy` mientras se deshace el último descarte.
const UNDO: &str = "deshacer";

/// La lista de pendientes y su estado, cacheado en la vista para no tocar el
/// disco al dibujar (como `sub_stats` en `mod.rs`).
#[derive(Default)]
pub(super) struct PendingState {
    /// Lo que hay, ya sin los hijos ocupados; `None` si aún no se leyó.
    pub(super) items: Option<Vec<Pending>>,
    /// Hay una lectura en curso (no se lanza otra encima).
    pub(super) loading: bool,
    /// Algo cambió durante la lectura: al terminar se lee otra vez.
    pub(super) stale: bool,
    /// Filas con una acción corriendo, por repo y rama (`clave_de`).
    pub(super) busy: HashSet<String>,
    /// Se muestran todas las filas y no solo las primeras.
    pub(super) show_all: bool,
    /// Se muestran los de los otros proyectos.
    others: bool,
    /// Los repos de cada proyecto, para mostrar primero los del que está abierto.
    repos: Vec<(u64, PathBuf)>,
    /// Lo último descartado, para deshacerlo hasta la próxima acción.
    undo: Vec<Discarded>,
}

/// La clave de una fila para su estado `busy` y los ids de sus elementos:
/// el repo manda (dos repos pueden tener la misma rama) y la rama distingue.
fn clave_de(item: &Pending) -> String {
    clave(&item.repo_root, &item.branch)
}

fn clave(repo_root: &Path, branch: &str) -> String {
    format!("{}|{}", repo_root.display(), branch)
}

/// ¿La conversación de ese worktree es la dueña de este pendiente? Es la
/// misma carpeta o la misma rama (guardado ya no tiene carpeta que comparar).
fn misma_carpeta(item_path: Option<&Path>, item_branch: &str, work_path: &Path, work_branch: &str) -> bool {
    item_branch == work_branch || item_path.is_some_and(|path| path == work_path)
}

/// La segunda línea de una fila: repo (si no es del proyecto abierto) · hace cuánto · archivos ·
/// lo que ocupa · de qué conversación salió. `ago` llega ya armado por el helper de la barra
/// (`sidebar::ago`), vacío si no se sabe cuándo cambió.
fn segunda_linea(item: &Pending, ago: &str, con_repo: bool) -> String {
    let mut partes = Vec::new();
    if con_repo {
        partes.push(item.repo_name.clone());
    }
    if !ago.is_empty() {
        partes.push(ago.to_string());
    }
    partes.push(if item.files == 1 { tr("pill.code.worktree.oneFile").to_string() } else { tf("pill.code.worktree.manyFiles", &[("n", &item.files)]) });
    partes.push(if item.path.is_some() { super::subagents_panel::format_bytes(item.bytes) } else { tr("pill.code.pending.branchOnly").to_string() });
    if let Some(from) = &item.from {
        partes.push(tf("pill.code.pending.from", &[("title", from)]));
    }
    partes.join(" · ")
}

/// Lo que espera una decisión, repartido como se muestra: las copias que ya están en su proyecto,
/// lo del proyecto abierto y lo de los demás. Sin un proyecto abierto con repo, todo va junto.
fn repartir<'a>(items: &'a [Pending], repos: &[(u64, PathBuf)], active: Option<u64>) -> (Vec<&'a Pending>, Vec<&'a Pending>, Vec<&'a Pending>) {
    let aqui: Vec<&PathBuf> = repos.iter().filter(|(id, _)| Some(*id) == active).map(|(_, repo)| repo).collect();
    let (listos, faltan): (Vec<_>, Vec<_>) = items.iter().partition(|item| item.incorporated);
    let (propios, otros) = faltan.into_iter().partition(|item| aqui.is_empty() || aqui.contains(&&item.repo_root));
    (listos, propios, otros)
}

impl CodeView {
    /// Lee los pendientes en segundo plano y los cachea (sin lanzar dos
    /// lecturas a la vez). Al llegar, se quedan fuera los hijos que están
    /// trabajando ahora en su carpeta: su trabajo todavía no terminó.
    pub(super) fn ensure_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending.loading {
            self.pending.stale = true;
            return;
        }
        self.pending.loading = true;
        let folders: Vec<(u64, PathBuf)> = self.workspaces.list().iter().flat_map(|w| w.folders.iter().map(|dir| (w.id, dir.clone()))).collect();
        let scan = cx.background_executor().spawn(async move {
            let repos = folders.iter().filter_map(|(id, dir)| Some((*id, super::worktrees::repo_root(dir).ok()?))).collect::<Vec<_>>();
            let dirs = folders.into_iter().map(|(_, dir)| dir).collect::<Vec<_>>();
            (super::worktree_pending::list_pending(&dirs), repos)
        });
        cx.spawn(async move |this, cx| {
            let (leidos, repos) = scan.await;
            let _ = this.update(cx, |view, cx| {
                let items = leidos.into_iter().filter(|item| !view.ocupado_por_hijo(item)).collect::<Vec<_>>();
                view.pending.items = Some(items);
                view.pending.repos = repos;
                view.pending.loading = false;
                if std::mem::take(&mut view.pending.stale) {
                    view.ensure_pending(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// ¿Un hijo ocupado trabaja ahora en la carpeta (o la rama) de este pendiente?
    fn ocupado_por_hijo(&self, item: &Pending) -> bool {
        self.chats.iter().any(|chat| {
            if !matches!(self.child_state_of(Some(chat)), ChildState::Working | ChildState::Checking | ChildState::Permission(_) | ChildState::Queued | ChildState::Starting) {
                return false;
            }
            let Some(work) = chat.delegation.as_ref().and_then(|d| d.worktree.as_ref()) else {
                return false;
            };
            misma_carpeta(item.path.as_deref(), &item.branch, &work.path, &work.branch)
        })
    }

    /// Retiene la carpeta del hijo mientras se toca (como `discard_worktree`):
    /// `Err` si tiene git suyo corriendo, y ahí no se toca nada.
    fn retener_carpeta(&mut self, item: &Pending) -> Result<Option<String>, ()> {
        // Pudo recibir otro turno desde que se leyó la lista.
        if self.ocupado_por_hijo(item) {
            return Err(());
        }
        match item.path.as_deref() {
            Some(path) => self.begin_cleaning_of(path),
            None => Ok(None),
        }
    }

    /// «Integrar»: fusiona la rama en el checkout principal, en segundo plano.
    pub(super) fn integrate_pending(&mut self, item: Pending, cx: &mut Context<Self>) {
        let key = clave_de(&item);
        if self.pending.busy.contains(&key) {
            return;
        }
        let child = match self.retener_carpeta(&item) {
            Ok(child) => child,
            Err(()) => {
                self.show_toast(tr("pill.code.pending.folderBusy"), cx);
                return;
            }
        };
        self.pending.undo.clear();
        self.pending.busy.insert(key.clone());
        let title = item.title.clone();
        let scan = cx.background_executor().spawn(async move { super::worktree_pending::integrate(&item) });
        cx.spawn(async move |this, cx| {
            let resultado = scan.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(child) = child {
                    view.end_cleaning(&child, cx);
                }
                view.pending.busy.remove(&key);
                let texto = match resultado {
                    Ok(Merged::Done(None)) => tf("pill.code.pending.integrated", &[("title", &title)]),
                    Ok(Merged::Already(None)) => tf("pill.code.pending.alreadyIntegrated", &[("title", &title)]),
                    Ok(Merged::Done(Some(motivo)) | Merged::Already(Some(motivo))) => tf("pill.code.pending.integratedKept", &[("reason", &motivo)]),
                    Ok(Merged::Conflict(files)) if files.is_empty() => tf("pill.code.pending.conflictPlain", &[("title", &title)]),
                    Ok(Merged::Conflict(files)) => {
                        let nombres = files.iter().take(4).map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
                        tf("pill.code.pending.conflict", &[("title", &title), ("files", &nombres)])
                    }
                    Err(error) => error,
                };
                super::worktree_card::forget_summaries();
                view.show_toast_for(texto, 7000, cx);
                view.ensure_pending(cx);
                view.sub_stats = None;
                view.ensure_subagent_stats(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// «Guardar para después»: quita la carpeta y conserva la rama, en segundo plano.
    fn save_pending(&mut self, item: Pending, cx: &mut Context<Self>) {
        if item.path.is_none() {
            return;
        }
        let key = clave_de(&item);
        if self.pending.busy.contains(&key) {
            return;
        }
        let child = match self.retener_carpeta(&item) {
            Ok(child) => child,
            Err(()) => {
                self.show_toast(tr("pill.code.pending.folderBusy"), cx);
                return;
            }
        };
        self.pending.undo.clear();
        self.pending.busy.insert(key.clone());
        let title = item.title.clone();
        let scan = cx.background_executor().spawn(async move { super::worktree_pending::save_for_later(&item) });
        cx.spawn(async move |this, cx| {
            let resultado = scan.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(child) = child {
                    view.end_cleaning(&child, cx);
                }
                view.pending.busy.remove(&key);
                let texto = match resultado {
                    Ok(()) => tf("pill.code.pending.saved", &[("title", &title)]),
                    Err(error) => error,
                };
                super::worktree_card::forget_summaries();
                view.show_toast_for(texto, 7000, cx);
                view.ensure_pending(cx);
                view.sub_stats = None;
                view.ensure_subagent_stats(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// «Descartar» ya confirmado en la fila: quita carpeta y rama, con
    /// respaldo para deshacerlo desde la fila de arriba de la sección.
    fn discard_pending(&mut self, item: Pending, cx: &mut Context<Self>) {
        let key = clave_de(&item);
        if self.pending.busy.contains(&key) {
            return;
        }
        let child = match self.retener_carpeta(&item) {
            Ok(child) => child,
            Err(()) => {
                self.show_toast(tr("pill.code.pending.folderBusy"), cx);
                return;
            }
        };
        self.pending.undo.clear();
        self.pending.busy.insert(key.clone());
        let title = item.title.clone();
        let scan = cx.background_executor().spawn(async move { super::worktree_pending::discard(&item) });
        cx.spawn(async move |this, cx| {
            let resultado = scan.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(child) = child {
                    view.end_cleaning(&child, cx);
                }
                view.pending.busy.remove(&key);
                let texto = match resultado {
                    Ok(gone) => {
                        view.pending.undo = vec![gone];
                        tf("pill.code.pending.discarded", &[("title", &title)])
                    }
                    Err(error) => error,
                };
                super::worktree_card::forget_summaries();
                view.show_toast_for(texto, 7000, cx);
                view.ensure_pending(cx);
                view.sub_stats = None;
                view.ensure_subagent_stats(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// «Limpiar»: descarta de una vez las copias que ya están en su proyecto. Es el mismo descarte
    /// con respaldo, así que se puede deshacer; la que tenga algo que se perdería se queda.
    fn clean_incorporated(&mut self, cx: &mut Context<Self>) {
        let listos: Vec<Pending> = self.pending.items.iter().flatten().filter(|item| item.incorporated && !self.pending.busy.contains(&clave_de(item))).cloned().collect();
        let mut retenidos = Vec::new();
        for item in listos {
            if let Ok(child) = self.retener_carpeta(&item) {
                self.pending.busy.insert(clave_de(&item));
                retenidos.push((item, child));
            }
        }
        if retenidos.is_empty() {
            self.show_toast(tr("pill.code.pending.folderBusy"), cx);
            return;
        }
        self.pending.undo.clear();
        let scan = cx.background_executor().spawn(async move {
            retenidos.into_iter().map(|(item, child)| (clave_de(&item), child, super::worktree_pending::discard(&item))).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let resultados = scan.await;
            let _ = this.update(cx, |view, cx| {
                let mut quedan = Vec::new();
                for (key, child, resultado) in resultados {
                    if let Some(child) = child {
                        view.end_cleaning(&child, cx);
                    }
                    view.pending.busy.remove(&key);
                    match resultado {
                        Ok(gone) => view.pending.undo.push(gone),
                        Err(error) => quedan.push(error),
                    }
                }
                let texto = match quedan.first() {
                    None => tf("pill.code.pending.cleaned", &[("n", &view.pending.undo.len())]),
                    Some(error) => tf("pill.code.pending.cleanedSome", &[("n", &view.pending.undo.len()), ("left", &quedan.len()), ("reason", error)]),
                };
                super::worktree_card::forget_summaries();
                view.show_toast_for(texto, 7000, cx);
                view.ensure_pending(cx);
                view.sub_stats = None;
                view.ensure_subagent_stats(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// «Deshacer» el último descarte: recrea sus ramas en el commit que tenían.
    /// Lo que falle vuelve a su fila para intentarlo de nuevo.
    fn undo_pending_discard(&mut self, cx: &mut Context<Self>) {
        if self.pending.undo.is_empty() || !self.pending.busy.insert(UNDO.to_string()) {
            return;
        }
        let descartados = std::mem::take(&mut self.pending.undo);
        let scan = cx.background_executor().spawn(async move {
            descartados.into_iter().map(|gone| (super::worktree_pending::undo_discard(&gone), gone)).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let resultados = scan.await;
            let _ = this.update(cx, |view, cx| {
                view.pending.busy.remove(UNDO);
                let (mut vueltos, mut fallo) = (Vec::new(), None);
                for (resultado, gone) in resultados {
                    match resultado {
                        Ok(()) => vueltos.push(gone.title),
                        Err(error) => {
                            fallo = Some(error);
                            view.pending.undo.push(gone);
                        }
                    }
                }
                let texto = match (fallo, vueltos.as_slice()) {
                    (Some(error), _) => error,
                    (None, [title]) => tf("pill.code.pending.undone", &[("title", title)]),
                    (None, _) => tf("pill.code.pending.undoneMany", &[("n", &vueltos.len())]),
                };
                super::worktree_card::forget_summaries();
                view.show_toast_for(texto, 7000, cx);
                view.ensure_pending(cx);
                view.sub_stats = None;
                view.ensure_subagent_stats(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Guardar o descartar desde la tarjeta de un hijo: las mismas acciones de «Pendientes». Sin
    /// nada que decidir, descartar solo limpia su carpeta.
    pub(super) fn decide_from_card(&mut self, work: ChildWorktree, save: bool, cx: &mut Context<Self>) {
        let scan = cx.background_executor().spawn(async move { (super::worktree_pending::pending_of(&work), work) });
        cx.spawn(async move |this, cx| {
            let (item, work) = scan.await;
            let _ = this.update(cx, |view, cx| match item {
                Some(item) if save => view.save_pending(item, cx),
                Some(item) => view.discard_pending(item, cx),
                None if save => view.show_toast(tr("pill.code.pending.nothingToSave"), cx),
                None => super::worktree_card::discard_worktree(view, work, cx),
            });
        })
        .detach();
    }

    /// La sección «Pendientes» para el panel de subagentes: qué es, lo recién descartado, las
    /// copias que ya están integradas (una fila para limpiarlas), lo del proyecto abierto y, plegado,
    /// lo de los demás. Solo dibuja: lo que se leyó va cacheado en `self.pending` y las acciones
    /// corren en segundo plano.
    pub(super) fn pending_section(&self, menu: gpui_m3::Menu, cx: &mut Context<Self>) -> gpui_m3::Menu {
        let scheme = *gpui_m3::Theme::of(cx);
        let mut menu = menu.section(tr("pill.code.pending.title"));
        let nota = |text: String| div().px(px(12.)).py(px(6.)).text_size(px(12.5)).line_height(px(17.)).text_color(scheme.on_surface_variant).child(text).into_any_element();
        // Un texto con su botón a la derecha.
        let aviso = |text: String, button: Button| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .child(div().flex_1().min_w(px(0.)).text_size(px(12.5)).line_height(px(17.)).text_color(scheme.on_surface_variant).child(text))
                .child(button.text().size(ButtonSize::Small))
                .into_any_element()
        };
        let deshaciendo = self.pending.busy.contains(UNDO);
        let descartado = match self.pending.undo.as_slice() {
            [] => None,
            [gone] => Some(tf("pill.code.pending.discardedRow", &[("title", &gone.title)])),
            varios => Some(tf("pill.code.pending.cleaned", &[("n", &varios.len())])),
        };
        if let Some(text) = descartado {
            let undo = Button::new("pending-undo-discard", tr("pill.code.pending.undo"))
                .disabled(deshaciendo)
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.undo_pending_discard(cx)));
            menu = menu.item(aviso(text, undo));
        }
        let Some(items) = &self.pending.items else {
            return menu.item(nota(tr("pill.code.pending.loading").to_string()));
        };
        let (listos, propios, otros) = repartir(items, &self.pending.repos, self.workspaces.active().map(|w| w.id));
        if !listos.is_empty() {
            let text = if listos.len() == 1 { tr("pill.code.pending.doneOne").to_string() } else { tf("pill.code.pending.doneMany", &[("n", &listos.len())]) };
            let clean = Button::new("pending-clean", tr("pill.code.pending.clean"))
                .disabled(listos.iter().any(|item| self.pending.busy.contains(&clave_de(item))))
                .tooltip(listos.iter().take(8).map(|item| item.title.clone()).collect::<Vec<_>>().join("\n"))
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.clean_incorporated(cx)));
            menu = menu.item(aviso(text, clean));
        }
        if propios.is_empty() {
            menu = menu.item(nota(tr("pill.code.pending.empty").to_string()));
        } else {
            menu = menu.item(nota(tr("pill.code.pending.intro").to_string()));
        }
        let total = propios.len();
        let visibles = if self.pending.show_all { total } else { total.min(ROWS_SHOWN) };
        for item in propios.iter().take(visibles) {
            menu = menu.item(self.pending_row(item, false, scheme, cx));
        }
        let plegable = |button: Button| div().px(px(12.)).py(px(4.)).flex().child(button.text().size(ButtonSize::Small)).into_any_element();
        if total > ROWS_SHOWN {
            let label = if self.pending.show_all { tr("pill.code.pending.showLess").to_string() } else { tf("pill.code.pending.showAll", &[("n", &total)]) };
            menu = menu.item(plegable(Button::new("pending-toggle-all", label).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.pending.show_all = !view.pending.show_all;
                cx.notify();
            }))));
        }
        if !otros.is_empty() {
            let label = if self.pending.others { tr("pill.code.pending.othersHide").to_string() } else { tf("pill.code.pending.others", &[("n", &otros.len())]) };
            menu = menu.item(plegable(Button::new("pending-toggle-others", label).on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.pending.others = !view.pending.others;
                cx.notify();
            }))));
            if self.pending.others {
                for item in otros {
                    menu = menu.item(self.pending_row(item, true, scheme, cx));
                }
            }
        }
        menu
    }

    /// ¿Atic comprobó este trabajo y falló? Solo se sabe si su conversación sigue abierta aquí.
    fn fallo_su_comprobacion(&self, item: &Pending) -> bool {
        self.chats.iter().filter_map(|chat| chat.delegation.as_ref()).any(|delegation| {
            delegation.worktree.as_ref().is_some_and(|work| work.repo_root == item.repo_root && work.branch == item.branch)
                && delegation.last.as_ref().is_some_and(super::gate::checks_failed)
        })
    }

    /// Una fila de pendiente: título (con la rama completa al pasar el mouse),
    /// su línea de datos, los avisos y sus acciones: integrar y descartar a la vista, guardar y
    /// pedir revisión tras «Más». Lo delicado se confirma en la misma fila (`self.expanded`).
    fn pending_row(&self, item: &Pending, con_repo: bool, scheme: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        let key = clave_de(item);
        let busy = self.pending.busy.contains(&key);
        let confirm_id = format!("pending-confirm:{key}");
        let confirming = self.expanded.contains(&confirm_id);
        let force_id = format!("pending-force:{key}");
        let forcing = self.expanded.contains(&force_id);
        let more_id = format!("pending-more:{key}");
        let more = self.expanded.contains(&more_id);
        let failed = self.fallo_su_comprobacion(item);
        let ago = if item.changed_at > 0 { super::sidebar::ago(item.changed_at as f64) } else { String::new() };

        let mut col = div().px(px(12.)).py(px(8.)).flex().flex_col().gap(px(4.));
        col = col.child(
            div()
                .id(gpui::SharedString::from(format!("pending-title:{key}")))
                .w_full()
                .min_w(px(0.))
                .truncate()
                .text_size(px(13.))
                .text_color(scheme.on_surface)
                .tooltip(crate::hover::tip_text(gpui::SharedString::from(item.branch.clone())))
                .child(item.title.clone()),
        );
        col = col.child(
            div()
                .w_full()
                .min_w(px(0.))
                .truncate()
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(scheme.on_surface_variant)
                .child(segunda_linea(item, &ago, con_repo)),
        );
        if failed {
            col = col.child(div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.error).child(tr("pill.code.pending.checksFailed")));
        }
        if !item.unique_ignored.is_empty() {
            let mut nombres = item.unique_ignored.iter().take(2).map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ");
            if item.unique_ignored.len() > 2 {
                nombres.push('…');
            }
            col = col.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(scheme.warning)
                    .child(tf("pill.code.pending.ignoredWarn", &[("files", &nombres)])),
            );
            if let Some(dir) = item.path.clone() {
                col = col.child(
                    div().flex().child(
                        Button::new(gpui::SharedString::from(format!("pending-folder:{key}")), tr("pill.code.subagents.openFolder"))
                            .text()
                            .size(ButtonSize::Small)
                            .on_click(move |_, _, _| {
                                let _ = crate::paths::open(&dir);
                            }),
                    ),
                );
            }
        }

        let mut buttons = div().flex().flex_wrap().items_center().gap(px(4.));
        if let Some(destino) = &item.destino {
            let para_integrar = item.clone();
            let rama = super::worktree_card::elide_middle(&destino.branch, 24);
            let arm_id = force_id.clone();
            buttons = buttons.child(
                Button::new(gpui::SharedString::from(format!("pending-integrate:{key}")), tf("pill.code.pending.integrate", &[("branch", &rama)]))
                    .tonal()
                    .tooltip(destino.path.display().to_string())
                    .size(ButtonSize::Small)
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
        if !confirming {
            let arm_id = confirm_id.clone();
            buttons = buttons.child(
                Button::new(gpui::SharedString::from(format!("pending-discard:{key}")), tr("pill.code.pending.discard"))
                    .text()
                    .size(ButtonSize::Small)
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.expanded.insert(arm_id.clone());
                        cx.notify();
                    })),
            );
        }
        let toggle_id = more_id;
        buttons = buttons.child(
            Button::new(gpui::SharedString::from(format!("pending-more:{key}")), if more { tr("pill.code.pending.less") } else { tr("pill.code.pending.more") })
                .text()
                .size(ButtonSize::Small)
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    if !view.expanded.remove(&toggle_id) {
                        view.expanded.insert(toggle_id.clone());
                    }
                    cx.notify();
                })),
        );
        if more && item.path.is_some() {
            let para_guardar = item.clone();
            buttons = buttons.child(
                Button::new(gpui::SharedString::from(format!("pending-save:{key}")), tr("pill.code.pending.save"))
                    .text()
                    .size(ButtonSize::Small)
                    .disabled(busy)
                    .tooltip(tr("pill.code.pending.saveTip"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.save_pending(para_guardar.clone(), cx))),
            );
        }
        col = col.child(buttons);
        // La revisión independiente de la rama, igual que en la tarjeta del hijo.
        let target = super::review_ui::Target {
            repo_root: item.repo_root.clone(),
            branch: item.branch.clone(),
            base: item.base.clone().or_else(|| item.destino.as_ref().map(|d| d.branch.clone())).unwrap_or_else(|| "HEAD".into()),
            path: item.path.clone(),
            title: item.title.clone(),
        };
        let merge = item.destino.is_some().then(|| super::review_ui::Merge::Pending(Box::new(item.clone())));
        if more || self.review_of(&item.repo_root, &item.branch, cx).is_some() {
            col = col.child(self.review_block(&format!("pending:{key}"), target, busy, merge, cx));
        }

        // Una pregunta con su sí y su no, en la misma fila.
        let pregunta = |text: &'static str, yes: Button, no: Button| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .rounded(px(12.))
                .bg(scheme.surface_container_high)
                .px(px(10.))
                .py(px(8.))
                .text_size(px(12.5))
                .text_color(scheme.on_surface)
                .child(text)
                .child(div().flex().flex_wrap().items_center().gap(px(4.)).child(yes.text().size(ButtonSize::Small)).child(no.text().size(ButtonSize::Small)))
        };
        let cancelar = |name: &str, id: String| {
            Button::new(gpui::SharedString::from(format!("{name}:{key}")), tr("pill.code.pending.discardCancel")).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.expanded.remove(&id);
                cx.notify();
            }))
        };
        if forcing {
            let (para_integrar, yes_id) = (item.clone(), force_id.clone());
            let yes = Button::new(gpui::SharedString::from(format!("pending-force-yes:{key}")), tr("pill.code.pending.mergeYes")).disabled(busy).on_click(cx.listener(
                move |view, _: &ClickEvent, _, cx| {
                    view.expanded.remove(&yes_id);
                    view.integrate_pending(para_integrar.clone(), cx);
                },
            ));
            col = col.child(pregunta(tr("pill.code.pending.mergeAnyway"), yes, cancelar("pending-force-no", force_id)));
        }
        if confirming {
            let (para_descartar, yes_id) = (item.clone(), confirm_id.clone());
            let yes = Button::new(gpui::SharedString::from(format!("pending-discard-yes:{key}")), tr("pill.code.pending.discardYes")).disabled(busy).on_click(cx.listener(
                move |view, _: &ClickEvent, _, cx| {
                    view.expanded.remove(&yes_id);
                    view.discard_pending(para_descartar.clone(), cx);
                },
            ));
            col = col.child(pregunta(tr("pill.code.pending.discardConfirm"), yes, cancelar("pending-discard-no", confirm_id)));
        }
        col.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(repo: &str, branch: &str, path: Option<PathBuf>, files: usize, added: usize, removed: usize, bytes: u64) -> Pending {
        Pending {
            repo_root: PathBuf::from(format!("/repos/{repo}")),
            repo_name: repo.to_string(),
            key: None,
            path,
            branch: branch.to_string(),
            destino: None,
            base: None,
            title: "Arreglar la barra".to_string(),
            from: None,
            incorporated: false,
            ahead: 1,
            files,
            added,
            removed,
            uncommitted: 0,
            changed_at: 0,
            bytes,
            unique_ignored: Vec::new(),
        }
    }

    #[test]
    fn la_segunda_linea_dice_el_repo_solo_si_es_de_otro_proyecto() {
        let mut tres = item("atic", "atic/c1/c2-tema", Some(PathBuf::from("/wt/c2")), 3, 10, 2, 2048);
        assert_eq!(segunda_linea(&tres, "2 h", true), "atic · 2 h · 3 archivos · 2 KB");
        tres.from = Some("Mejorar Atic".into());
        assert_eq!(segunda_linea(&tres, "2 h", false), "2 h · 3 archivos · 2 KB · de «Mejorar Atic»");
        let guardado = item("atic", "atic/c1/c2-tema", None, 1, 7, 1, 0);
        assert_eq!(segunda_linea(&guardado, "", false), "1 archivo · guardado para después");
    }

    #[test]
    fn primero_lo_del_proyecto_abierto_y_aparte_lo_que_ya_esta() {
        let aqui = item("atic", "atic/c1/c2-a", None, 1, 0, 0, 0);
        let otro = item("tienda", "atic/c1/c3-b", None, 1, 0, 0, 0);
        let mut lista = item("tienda", "atic/c1/c4-c", None, 1, 0, 0, 0);
        lista.incorporated = true;
        let items = [aqui.clone(), otro.clone(), lista.clone()];
        let repos = [(7, PathBuf::from("/repos/atic")), (8, PathBuf::from("/repos/tienda"))];
        assert_eq!(repartir(&items, &repos, Some(7)), (vec![&lista], vec![&aqui], vec![&otro]));
        assert_eq!(repartir(&items, &repos, None), (vec![&lista], vec![&aqui, &otro], vec![]), "sin proyecto abierto no hay «otros»");
    }

    #[test]
    fn la_clave_distingue_repo_y_rama() {
        let a = item("atic", "atic/c1/c2-tema", None, 0, 0, 0, 0);
        let mismo_repo_otra_rama = item("atic", "atic/c1/c3-otro", None, 0, 0, 0, 0);
        let otro_repo = item("otro", "atic/c1/c2-tema", None, 0, 0, 0, 0);
        assert_eq!(clave_de(&a), "/repos/atic|atic/c1/c2-tema");
        assert_ne!(clave_de(&a), clave_de(&mismo_repo_otra_rama));
        assert_ne!(clave_de(&a), clave_de(&otro_repo));
    }

    #[test]
    fn la_carpeta_manda_y_sin_carpeta_manda_la_rama() {
        let path = Path::new("/wt/c2");
        assert!(misma_carpeta(Some(path), "atic/c1/c2-tema", path, "otra/rama"));
        assert!(misma_carpeta(None, "atic/c1/c2-tema", path, "atic/c1/c2-tema"));
        assert!(!misma_carpeta(Some(path), "atic/c1/c2-tema", Path::new("/wt/c3"), "atic/c1/c3-otro"));
        assert!(!misma_carpeta(None, "atic/c1/c2-tema", path, "atic/c1/c3-otro"));
    }
}
