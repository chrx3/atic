//! El trabajo de subagentes que terminó y espera una decisión: su estado en la vista y las
//! acciones de integrarlo, guardarlo para después (solo queda su rama) o descartarlo. La lista y
//! el git viven en `worktree_pending`; se dibuja en la página «Por revisar» (`inbox_page`).
//!
//! El git va siempre en segundo plano: aquí se lanza y, al volver, se avisa y se relee la lista.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui::Context;

use super::delegate::ChildState;
use super::child_worktree::ChildWorktree;
use super::worktree_pending::{Discarded, Merged, Pending};
use super::CodeView;
use crate::i18n::{t as tr, tf};

/// La clave de `busy` mientras se deshace el último descarte.
pub(super) const UNDO: &str = "deshacer";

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
    pub(super) others: bool,
    /// Los repos de cada proyecto, para mostrar primero los del que está abierto.
    pub(super) repos: Vec<(u64, PathBuf)>,
    /// Lo último descartado, para deshacerlo hasta la próxima acción.
    pub(super) undo: Vec<Discarded>,
    /// El aviso que ofrece «Deshacer» (su `toast_gen`).
    pub(super) undo_toast: Option<u64>,
}

/// La clave de una fila para su estado `busy` y los ids de sus elementos:
/// el repo manda (dos repos pueden tener la misma rama) y la rama distingue.
pub(super) fn clave_de(item: &Pending) -> String {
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

/// Lo que espera una decisión, repartido como se muestra: las copias que ya están en su proyecto,
/// lo del proyecto abierto y lo de los demás. Sin un proyecto abierto con repo, todo va junto.
pub(super) fn repartir<'a>(items: &'a [Pending], repos: &[(u64, PathBuf)], active: Option<u64>) -> (Vec<&'a Pending>, Vec<&'a Pending>, Vec<&'a Pending>) {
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

    /// La primera lectura, para el contador de la barra: unos segundos después de abrir, así no
    /// compite con lo que se está mostrando.
    pub(super) fn watch_pending(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
            let _ = this.update(cx, |view, cx| {
                if view.pending.items.is_none() {
                    view.ensure_pending(cx);
                }
            });
        })
        .detach();
    }

    /// Lo que dejó por decidir el hijo `key`, si ya terminó y todavía no está en su proyecto.
    pub(super) fn pending_of_child(&self, key: &str) -> Option<&Pending> {
        let work = self.chats.iter().find(|chat| chat.key == key)?.delegation.as_ref()?.worktree.as_ref()?;
        self.pending.items.iter().flatten().find(|item| !item.incorporated && item.repo_root == work.repo_root && misma_carpeta(item.path.as_deref(), &item.branch, &work.path, &work.branch))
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
    pub(super) fn save_pending(&mut self, item: Pending, cx: &mut Context<Self>) {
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
    /// respaldo para deshacerlo desde el aviso o desde arriba de la página.
    pub(super) fn discard_pending(&mut self, item: Pending, cx: &mut Context<Self>) {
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
                        tf("pill.code.pending.discardedRow", &[("title", &title)])
                    }
                    Err(error) => error,
                };
                super::worktree_card::forget_summaries();
                view.show_toast_for(texto, 7000, cx);
                view.pending.undo_toast = (!view.pending.undo.is_empty()).then_some(view.toast_gen);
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
    pub(super) fn clean_incorporated(&mut self, cx: &mut Context<Self>) {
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
                view.pending.undo_toast = (!view.pending.undo.is_empty()).then_some(view.toast_gen);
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
    pub(super) fn undo_pending_discard(&mut self, cx: &mut Context<Self>) {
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

    /// Guardar o descartar desde la tarjeta de un hijo: las mismas acciones de «Por revisar». Sin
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

    /// ¿Atic comprobó este trabajo y falló? Solo se sabe si su conversación sigue abierta aquí.
    pub(super) fn fallo_su_comprobacion(&self, item: &Pending) -> bool {
        self.chats.iter().filter_map(|chat| chat.delegation.as_ref()).any(|delegation| {
            delegation.worktree.as_ref().is_some_and(|work| work.repo_root == item.repo_root && work.branch == item.branch)
                && delegation.last.as_ref().is_some_and(super::gate::checks_failed)
        })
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
