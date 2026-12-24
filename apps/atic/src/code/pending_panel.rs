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
const ROWS_SHOWN: usize = 6;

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
    /// Lo último descartado, para deshacerlo hasta la próxima acción.
    pub(super) undo: Option<Discarded>,
}

/// La clave de una fila para su estado `busy` y los ids de sus elementos:
/// el repo manda (dos repos pueden tener la misma rama) y la rama distingue.
fn clave_de(item: &Pending) -> String {
    clave(&item.repo_root, &item.branch)
}

fn clave(repo_root: &Path, branch: &str) -> String {
    format!("{}|{}", repo_root.display(), branch)
}

/// La rama corta para leerla: `atic/<padre>/<hijo>-<tema>` se ve como
/// `<hijo>-<tema>`; sin ese prefijo, tal cual.
fn rama_corta(branch: &str) -> &str {
    let rest = branch.splitn(3, '/').nth(2).filter(|s| !s.is_empty());
    rest.unwrap_or(branch)
}

/// ¿La conversación de ese worktree es la dueña de este pendiente? Es la
/// misma carpeta o la misma rama (guardado ya no tiene carpeta que comparar).
fn misma_carpeta(item_path: Option<&Path>, item_branch: &str, work_path: &Path, work_branch: &str) -> bool {
    item_branch == work_branch || item_path.is_some_and(|path| path == work_path)
}

/// La segunda línea de una fila: repo · hace cuánto · archivos +a −b ·
/// tamaño (o «solo la rama» si está guardado). `ago` llega ya armado por el
/// helper de la barra (`sidebar::ago`), vacío si no se sabe cuándo cambió.
fn segunda_linea(item: &Pending, ago: &str) -> String {
    let files = if item.files == 1 {
        tr("pill.code.worktree.oneFile").to_string()
    } else {
        tf("pill.code.worktree.manyFiles", &[("n", &item.files)])
    };
    let size = if item.path.is_some() {
        super::subagents_panel::format_bytes(item.bytes)
    } else {
        tr("pill.code.pending.branchOnly").to_string()
    };
    let mut partes = vec![item.repo_name.clone()];
    if !ago.is_empty() {
        partes.push(ago.to_string());
    }
    partes.push(format!("{files} +{} −{}", item.added, item.removed));
    partes.push(size);
    partes.join(" · ")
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
        let folders: Vec<PathBuf> = self.workspaces.list().iter().flat_map(|w| w.folders.iter().cloned()).collect();
        let scan = cx.background_executor().spawn(async move { super::worktree_pending::list_pending(&folders) });
        cx.spawn(async move |this, cx| {
            let leidos = scan.await;
            let _ = this.update(cx, |view, cx| {
                let items = leidos.into_iter().filter(|item| !view.ocupado_por_hijo(item)).collect::<Vec<_>>();
                view.pending.items = Some(items);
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
        self.pending.undo = None;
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
        self.pending.undo = None;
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
        self.pending.undo = None;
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
                        view.pending.undo = Some(gone);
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

    /// «Deshacer» el último descarte: recrea su rama en el commit que tenía.
    /// Si falla, el respaldo vuelve a su fila para intentarlo de nuevo.
    fn undo_pending_discard(&mut self, cx: &mut Context<Self>) {
        let key = match self.pending.undo.as_ref() {
            Some(gone) => clave(&gone.repo_root, &gone.branch),
            None => return,
        };
        if self.pending.busy.contains(&key) {
            return;
        }
        let Some(gone) = self.pending.undo.take() else {
            return;
        };
        self.pending.busy.insert(key.clone());
        let branch = rama_corta(&gone.branch).to_string();
        let scan = cx.background_executor().spawn(async move {
            let resultado = super::worktree_pending::undo_discard(&gone);
            (gone, resultado)
        });
        cx.spawn(async move |this, cx| {
            let (gone, resultado) = scan.await;
            let _ = this.update(cx, |view, cx| {
                view.pending.busy.remove(&key);
                let texto = match resultado {
                    Ok(()) => tf("pill.code.pending.undone", &[("branch", &branch)]),
                    Err(error) => {
                        view.pending.undo = Some(gone);
                        error
                    }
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

    /// La sección «Pendientes» para el panel de subagentes: el aviso de lo
    /// descartado arriba, una fila por pendiente (6, o todas) y el botón
    /// para desplegar el resto. Solo dibuja: lo que se leyó va cacheado en
    /// `self.pending` y las acciones corren en segundo plano.
    pub(super) fn pending_section(&self, menu: gpui_m3::Menu, cx: &mut Context<Self>) -> gpui_m3::Menu {
        let scheme = *gpui_m3::Theme::of(cx);
        let mut menu = menu.section(tr("pill.code.pending.title"));
        if let Some(gone) = self.pending.undo.as_ref() {
            let busy = self.pending.busy.contains(&clave(&gone.repo_root, &gone.branch));
            menu = menu.item(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(6.))
                    .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(12.5)).text_color(scheme.on_surface_variant).child(tf("pill.code.pending.discardedRow", &[("branch", &rama_corta(&gone.branch))])))
                    .child(
                        Button::new("pending-undo-discard", tr("pill.code.pending.undo"))
                            .text()
                            .size(ButtonSize::Small)
                            .disabled(busy)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.undo_pending_discard(cx))),
                    )
                    .into_any_element(),
            );
        }
        match &self.pending.items {
            None => {
                menu = menu.item(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .text_size(px(12.5))
                        .text_color(scheme.on_surface_variant)
                        .child(tr("pill.code.pending.loading"))
                        .into_any_element(),
                );
            }
            Some(items) if items.is_empty() => {
                menu = menu.item(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .text_size(px(12.5))
                        .text_color(scheme.on_surface_variant)
                        .child(tr("pill.code.pending.empty"))
                        .into_any_element(),
                );
            }
            Some(items) => {
                let total = items.len();
                let visibles = if self.pending.show_all { total } else { total.min(ROWS_SHOWN) };
                for item in items.iter().take(visibles) {
                    menu = menu.item(self.pending_row(item, scheme, cx));
                }
                if total > ROWS_SHOWN {
                    let label = if self.pending.show_all {
                        tr("pill.code.pending.showLess").to_string()
                    } else {
                        tf("pill.code.pending.showAll", &[("n", &total)])
                    };
                    menu = menu.item(
                        div()
                            .px(px(12.))
                            .py(px(4.))
                            .child(
                                Button::new("pending-toggle-all", label)
                                    .text()
                                    .size(ButtonSize::Small)
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.pending.show_all = !view.pending.show_all;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        menu
    }

    /// Una fila de pendiente: título (con la rama completa al pasar el mouse),
    /// su línea de datos, el aviso de ignorados que se perderían y sus tres
    /// acciones; descartar se confirma en la misma fila (`self.expanded`).
    fn pending_row(&self, item: &Pending, scheme: gpui_m3::Scheme, cx: &mut Context<Self>) -> AnyElement {
        let key = clave_de(item);
        let busy = self.pending.busy.contains(&key);
        let confirm_id = format!("pending-confirm:{key}");
        let confirming = self.expanded.contains(&confirm_id);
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
                .child(segunda_linea(item, &ago)),
        );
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
            buttons = buttons.child(
                Button::new(gpui::SharedString::from(format!("pending-integrate:{key}")), tf("pill.code.pending.integrate", &[("branch", &rama)]))
                    .tonal()
                    .tooltip(destino.path.display().to_string())
                    .size(ButtonSize::Small)
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        // Con cambios pedidos por el revisor, primero se confirma.
                        if !view.review_arms_merge(&para_integrar.repo_root, &para_integrar.branch, cx) {
                            view.integrate_pending(para_integrar.clone(), cx)
                        }
                    })),
            );
        }
        if item.path.is_some() {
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
        col = col.child(self.review_block(&format!("pending:{key}"), target, busy, merge, cx));

        if confirming {
            let para_descartar = item.clone();
            let yes_id = confirm_id.clone();
            let no_id = confirm_id.clone();
            col = col.child(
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
                    .child(tr("pill.code.pending.discardConfirm"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                Button::new(gpui::SharedString::from(format!("pending-discard-yes:{key}")), tr("pill.code.pending.discardYes"))
                                    .text()
                                    .size(ButtonSize::Small)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                        view.expanded.remove(&yes_id);
                                        view.discard_pending(para_descartar.clone(), cx);
                                    })),
                            )
                            .child(
                                Button::new(gpui::SharedString::from(format!("pending-discard-no:{key}")), tr("pill.code.pending.discardCancel"))
                                    .text()
                                    .size(ButtonSize::Small)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                        view.expanded.remove(&no_id);
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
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
    fn la_segunda_linea_lleva_repo_hora_archivos_y_tamanio() {
        let tres = item("atic", "atic/c1/c2-tema", Some(PathBuf::from("/wt/c2")), 3, 10, 2, 2048);
        assert_eq!(segunda_linea(&tres, "hace 2 h"), "atic · hace 2 h · 3 archivos +10 −2 · 2 KB");
        let uno = item("atic", "atic/c1/c2-tema", Some(PathBuf::from("/wt/c2")), 1, 0, 5, 512);
        assert_eq!(segunda_linea(&uno, "hace 2 h"), "atic · hace 2 h · 1 archivo +0 −5 · 512 B");
    }

    #[test]
    fn la_segunda_linea_guardada_dice_solo_la_rama_y_omite_la_hora() {
        let tres = item("atic", "atic/c1/c2-tema", None, 2, 7, 1, 0);
        assert_eq!(segunda_linea(&tres, ""), "atic · 2 archivos +7 −1 · solo la rama");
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
    fn la_rama_corta_quita_el_prefijo_del_padre() {
        assert_eq!(rama_corta("atic/c1/c2-tema"), "c2-tema");
        assert_eq!(rama_corta("dev"), "dev");
        assert_eq!(rama_corta("a/b"), "a/b");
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
