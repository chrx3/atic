//! La fila git de cada subagente con worktree (la dibuja `subagents.rs`): su rama
//! y su carpeta, cuánto cambió (+/− y archivos), su chip de estado y qué hacer
//! con él.
//!
//! Es vista y caché, sin git en el hilo de la interfaz: el estado se lee en
//! segundo plano (`ensure_fresh`, nunca en `render`) y se cachea con un TTL
//! corto. Sirve para cualquier proyecto git: no supone nada del lenguaje ni
//! del repo.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, AnyElement, Context};

use super::child_worktree::ChildWorktree;
use super::delegate::ChildState;
use super::worktree_env::SetupCmd;
use super::worktrees;
use super::CodeView;
use crate::i18n::{t as tr, tf};

/// Cada cuánto se relee el estado git de un worktree.
const TTL: Duration = Duration::from_secs(10);

/// La línea de rama y carpeta se elide por el medio a partir de estos
/// caracteres (además del `truncate` del layout, que garantiza que el texto no
/// se salga de la tarjeta).
pub const BRANCH_LINE_MAX: usize = 72;

/// Lo que la tarjeta necesita del estado git, ya resumido.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeSummary {
    /// Lo que suma y quita respecto de la base (el trabajo commiteado del hijo).
    pub added: usize,
    pub removed: usize,
    /// Archivos que cambió respecto de la base.
    pub files: usize,
    /// El primero, para «Ver cambios» (abrir su diff en el visor).
    pub first: Option<PathBuf>,
    /// Tiene cambios sin commitear.
    pub dirty: bool,
    /// Archivos sin commitear (pueden no estar en `files`, que solo mira commits).
    pub uncommitted: usize,
    /// Commits suyos por encima de la base.
    pub ahead: usize,
    /// Su carpeta ya no está; dice si queda su rama (guardado) o tampoco (integrado, descartado).
    pub gone: Option<bool>,
    /// No se pudo leer (el texto que dio git).
    pub error: Option<String>,
}

/// El estado de integración que escribe la fase de fusión. Hoy llega vacío
/// (`None`: se pinta lo que se deriva del hijo y su git); cuando la fusión lo
/// informe, el chip lo pinta sin más cambios.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegrateState {
    Merged,
    Conflict,
    Discarded,
}

/// Lo que se sabe del ± de un worktree para pintarlo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counts {
    /// Aún no se leyó (va en camino en segundo plano).
    Loading,
    /// Git no se pudo leer.
    Error,
    /// Sin carpeta; `true` si queda su rama.
    Gone(bool),
    /// Sin cambios respecto de la base.
    Clean,
    /// Con cambios: lo que suma y quita, y cuántos archivos.
    Changed { added: usize, removed: usize, files: usize },
}

struct Entry {
    at: Instant,
    base: String,
    loading: bool,
    summary: WorktreeSummary,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// El resumen puro de un `Status` de git: suma +/−, cuenta archivos y guarda el
/// primero para «Ver cambios».
pub fn summarize(status: &worktrees::Status) -> WorktreeSummary {
    WorktreeSummary {
        added: status.changed.iter().map(|file| file.added).sum(),
        removed: status.changed.iter().map(|file| file.removed).sum(),
        files: status.changed.len(),
        first: status.changed.first().map(|file| file.path.clone()),
        dirty: status.dirty,
        uncommitted: status.uncommitted.len(),
        ahead: status.ahead,
        gone: None,
        error: None,
    }
}

/// Cómo pintar el ± con un resumen cacheado (o sin él, mientras carga).
pub fn counts(summary: Option<&WorktreeSummary>) -> Counts {
    let Some(summary) = summary else {
        return Counts::Loading;
    };
    if let Some(branch_left) = summary.gone {
        return Counts::Gone(branch_left);
    }
    if summary.error.is_some() {
        return Counts::Error;
    }
    if summary.files == 0 && !summary.dirty {
        return Counts::Clean;
    }
    // Solo sin commitear (archivos nuevos sin commit): se cuentan esos.
    let files = if summary.files > 0 { summary.files } else { summary.uncommitted };
    Counts::Changed { added: summary.added, removed: summary.removed, files }
}

/// La carpeta abreviada: los últimos tres tramos con «…/» delante
/// (`…/worktrees/repo-1a2b3c4d/c2-r1`).
pub fn short_dir(path: &Path) -> String {
    let mut parts: Vec<String> = path
        .components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            Component::Prefix(_) | Component::RootDir | Component::CurDir | Component::ParentDir => None,
        })
        .take(3)
        .collect();
    if parts.is_empty() {
        return "…".to_string();
    }
    parts.reverse();
    format!("…/{}", parts.join("/"))
}

/// Elisión por el medio: si no cabe en `max` caracteres, se queda con el
/// principio y el final (la rama y el nombre de la carpeta se siguen leyendo).
pub fn elide_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    if max <= 2 {
        return chars.into_iter().take(max).collect();
    }
    let back = max / 3;
    let front = max - 1 - back;
    let head: String = chars[..front].iter().collect();
    let tail: String = chars[chars.len() - back..].iter().collect();
    format!("{head}…{tail}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chip {
    Working,
    Unmerged,
    Merged,
    Conflict,
    Discarded,
}

/// El chip que toca: lo que dice la integración si ya lo dijo; si no, lo que
/// se deriva del hijo y su git. `None`: hijo quieto sin cambios, nada que decir.
fn pick_chip(state: &ChildState, summary: Option<&WorktreeSummary>, integrate: Option<IntegrateState>) -> Option<Chip> {
    match integrate {
        Some(IntegrateState::Merged) => return Some(Chip::Merged),
        Some(IntegrateState::Conflict) => return Some(Chip::Conflict),
        Some(IntegrateState::Discarded) => return Some(Chip::Discarded),
        None => {}
    }
    match state {
        ChildState::Starting | ChildState::Working | ChildState::Checking | ChildState::Permission(_) | ChildState::Queued => Some(Chip::Working),
        ChildState::Done | ChildState::Failed | ChildState::Stopped | ChildState::Idle | ChildState::Gone => {
            summary.filter(|summary| summary.error.is_none() && (summary.dirty || summary.ahead > 0)).map(|_| Chip::Unmerged)
        }
    }
}

/// El chip de estado del worktree (`None`: no hay nada que decir).
pub fn state_chip(state: &ChildState, summary: Option<&WorktreeSummary>, integrate: Option<IntegrateState>) -> Option<AnyElement> {
    let chip = pick_chip(state, summary, integrate)?;
    let tokens = super::style::t();
    let (label, color) = match chip {
        Chip::Working => (tr("pill.code.worktree.stateWorking").to_string(), tokens.muted),
        Chip::Unmerged => (tr("pill.code.worktree.stateUnmerged").to_string(), tokens.warn),
        Chip::Merged => (tr("pill.code.worktree.stateMerged").to_string(), tokens.ok),
        Chip::Conflict => (tr("pill.code.worktree.stateConflict").to_string(), tokens.bad),
        Chip::Discarded => (tr("pill.code.worktree.stateDiscarded").to_string(), tokens.muted),
    };
    Some(
        div()
            .flex_none()
            .px(px(8.))
            .py(px(1.))
            .rounded(px(999.))
            .bg(color.opacity(0.14))
            .text_size(px(11.))
            .text_color(color)
            .child(label)
            .into_any_element(),
    )
}

/// Lo último que se leyó del worktree (aunque esté vencido: mejor un número
/// viejo que un hueco que salta).
pub fn cached_summary(path: &Path) -> Option<WorktreeSummary> {
    cache().lock().ok()?.get(path).map(|entry| entry.summary.clone())
}

/// Vence lo leído de todos: tras guardar, descartar o integrar, la tarjeta no espera el TTL.
pub fn forget_summaries() {
    if let Ok(mut cached) = cache().lock() {
        cached.retain(|_, entry| entry.loading);
    }
}

/// Pide el estado git en segundo plano si el caché está vencido o ausente (y
/// no hay ya un pedido en curso): al llegar, avisa a la vista. Nunca bloquea.
pub fn ensure_fresh(work: &ChildWorktree, cx: &mut Context<CodeView>) {
    let path = work.path.clone();
    let base = work.base_commit.clone();
    let (repo, branch) = (work.repo_root.clone(), work.branch.clone());
    let fetch = match cache().lock() {
        Ok(mut cached) => match cached.get_mut(&path) {
            Some(entry) if entry.base != base => {
                *entry = Entry { at: Instant::now(), base: base.clone(), loading: true, summary: WorktreeSummary::default() };
                true
            }
            Some(entry) if entry.loading || entry.at.elapsed() < TTL => false,
            Some(entry) => {
                entry.loading = true;
                true
            }
            None => {
                cached.insert(path.clone(), Entry { at: Instant::now(), base: base.clone(), loading: true, summary: WorktreeSummary::default() });
                true
            }
        },
        Err(_) => false,
    };
    if !fetch {
        return;
    }
    let scan = cx.background_executor().spawn(async move {
        let summary = match worktrees::status(&path, &base) {
            Ok(status) => summarize(&status),
            Err(_) if !path.is_dir() => {
                WorktreeSummary { gone: Some(worktrees::branch_exists(&repo, &branch).unwrap_or(false)), ..WorktreeSummary::default() }
            }
            Err(error) => WorktreeSummary { error: Some(error.to_string()), ..WorktreeSummary::default() },
        };
        (path, base, summary)
    });
    cx.spawn(async move |view, cx| {
        let (path, base, summary) = scan.await;
        let _ = view.update(cx, |_, cx| {
            if let Ok(mut cached) = cache().lock() {
                cached.insert(path, Entry { at: Instant::now(), base, loading: false, summary });
            }
            cx.notify();
        });
    })
    .detach();
}

/// «Ver cambios»: el diff del primer archivo cambiado en el visor que ya existe;
/// si aún no hay nada que mostrar, la carpeta en su app.
pub fn view_changes(view: &mut CodeView, work: &ChildWorktree, cx: &mut Context<CodeView>) {
    if let Some(first) = cached_summary(&work.path).and_then(|summary| summary.first) {
        view.open_doc(work.path.join(first), true, cx);
        return;
    }
    if let Err(error) = crate::paths::open(&work.path) {
        view.show_toast(tf("pill.code.fileMenu.openFailed", &[("error", &error)]), cx);
    }
}

/// «Aprobar y ejecutar setup» desde la tarjeta: la aprobación la da solo una
/// persona desde la interfaz (`trust_setup` no lo llama ninguna herramienta
/// MCP ni ningún agente: solo esta función y los tests). Aprueba el `setup`
/// actual del repo, lo corre en el worktree del hijo en segundo plano
/// (nunca en el dibujado) con su mismo tiempo máximo y avisa con un toast; al
/// terminar, la fila desaparece.
/// Si el archivo cambió desde que la tarjeta lo mostró, no se ejecuta ni se
/// aprueba nada: la tarjeta pasa a mostrar lo nuevo.
pub fn approve_and_run_setup(work: ChildWorktree, cx: &mut Context<CodeView>) {
    let repo = work.repo_root.clone();
    let path = work.path.clone();
    let shown = work.setup_skipped.clone();
    let path_bg = path.clone();
    let scan = cx.background_executor().spawn(async move {
        let path = path_bg;
        let plan = match super::worktree_env::plan_env(&repo, &path) {
            Ok(plan) => plan,
            Err(error) => return Approval::NoPlan(error),
        };
        if plan.setup.is_empty() {
            return Approval::NoPlan("ya no trae ningún `setup` que aprobar".to_string());
        }
        if !setup_unchanged(&shown, &plan.setup) {
            return Approval::Changed(plan.setup.iter().map(SetupCmd::label).collect());
        }
        super::worktree_env::trust_setup(&repo, &plan.setup);
        let (ok, notas, _) = super::worktree_env::run_setup_cmds(&plan.setup, &plan.extra_env, &path);
        Approval::Ran(ok, notas.join("; "))
    });
    cx.spawn(async move |view, cx| {
        let (texto, pendientes) = match scan.await {
            Approval::NoPlan(error) => (tf("pill.code.worktree.setupNoPlan", &[("error", &error)]), Vec::new()),
            Approval::Changed(nuevos) => (tr("pill.code.worktree.setupChanged").to_string(), nuevos),
            Approval::Ran(true, detalle) => (tf("pill.code.worktree.setupApprovedOk", &[("detail", &detalle)]), Vec::new()),
            Approval::Ran(false, detalle) => (tf("pill.code.worktree.setupApprovedFail", &[("detail", &detalle)]), Vec::new()),
        };
        let _ = view.update(cx, |view: &mut CodeView, cx| {
            // La fila era por este worktree: sin pendientes, desaparece.
            for chat in &mut view.chats {
                if let Some(delegation) = chat.delegation.as_mut() {
                    if let Some(worktree) = delegation.worktree.as_mut() {
                        if worktree.path == path {
                            worktree.setup_skipped = pendientes.clone();
                        }
                    }
                }
            }
            view.show_toast(texto, cx);
        });
    })
    .detach();
}

/// En qué quedó aprobar el `setup` desde la tarjeta.
enum Approval {
    NoPlan(String),
    /// Ya no es lo que se mostró: lo que hay ahora.
    Changed(Vec<String>),
    Ran(bool, String),
}

/// ¿El `setup` que hay ahora es el que mostró la tarjeta?
fn setup_unchanged(shown: &[String], setup: &[SetupCmd]) -> bool {
    shown.len() == setup.len() && shown.iter().zip(setup).all(|(mostrado, cmd)| *mostrado == cmd.label())
}

/// «Descartar» ya confirmado en la tarjeta: quita el worktree en segundo plano
/// (de forma conservadora: con trabajo sin fusionar se conserva y se avisa).
pub fn discard_worktree(view: &mut CodeView, work: ChildWorktree, cx: &mut Context<CodeView>) {
    // Mientras se quita no se le manda otro turno; con git suyo corriendo, no se toca.
    let Ok(child) = view.begin_cleaning_of(&work.path) else {
        let reason = "todavía está guardando o revisando su worktree".to_string();
        view.show_toast(tf("pill.code.worktree.discardKept", &[("reason", &reason)]), cx);
        return;
    };
    let scan = cx.background_executor().spawn(async move {
        match super::child_worktree::cleanup_child(&work) {
            super::child_worktree::Cleanup::Removed { branch, branch_deleted } if branch_deleted => {
                tf("pill.code.worktree.discarded", &[("branch", &branch)])
            }
            super::child_worktree::Cleanup::Removed { branch, .. } => {
                tf("pill.code.worktree.discardedBranchKept", &[("branch", &branch)])
            }
            super::child_worktree::Cleanup::Kept { reason } => tf("pill.code.worktree.discardKept", &[("reason", &reason)]),
        }
    });
    cx.spawn(async move |view, cx| {
        let text = scan.await;
        let _ = view.update(cx, |view: &mut CodeView, cx| {
            if let Some(child) = child {
                view.end_cleaning(&child, cx);
            }
            view.show_toast(text, cx);
        });
    })
    .detach();
}

/// El estado de integración de un hijo, leído del registro en memoria de
/// `integrate` (sin tocar git: se llama desde el dibujado).
pub fn integrate_state_of(parent: &str, child: &str) -> Option<IntegrateState> {
    if super::integrate::conflicto_de(parent, child).is_some() {
        return Some(IntegrateState::Conflict);
    }
    if super::integrate::is_discarded(parent, child) {
        return Some(IntegrateState::Discarded);
    }
    super::integrate::foto(parent).filter(|foto| foto.fusionados.iter().any(|s| s == child)).map(|_| IntegrateState::Merged)
}

#[cfg(test)]
mod tests {
    use super::super::worktrees::{FileStat, Status};
    use super::*;

    fn status_of(changed: Vec<(&str, usize, usize)>, dirty: bool, ahead: usize) -> Status {
        Status {
            branch: Some("atic/c1/c2-tema".to_string()),
            ahead,
            behind: 0,
            dirty,
            changed: changed
                .into_iter()
                .map(|(path, added, removed)| FileStat { path: PathBuf::from(path), added, removed })
                .collect(),
            uncommitted: if dirty { vec![PathBuf::from("nuevo.txt")] } else { vec![] },
        }
    }

    #[test]
    fn solo_se_aprueba_el_setup_que_se_mostro() {
        let cmd = |run: &str, dir: &str| SetupCmd {
            run: run.to_string(),
            program: "make".to_string(),
            args: Vec::new(),
            cwd: PathBuf::from("/wt").join(dir),
            dir: dir.to_string(),
            timeout: Duration::from_secs(1),
        };
        let shown = vec!["make deps".to_string()];
        assert!(setup_unchanged(&shown, &[cmd("make deps", "")]));
        assert!(!setup_unchanged(&shown, &[cmd("make otra", "")]));
        assert!(!setup_unchanged(&shown, &[cmd("make deps", "sub")]));
        assert!(!setup_unchanged(&shown, &[cmd("make deps", ""), cmd("curl x", "")]));
        assert!(!setup_unchanged(&[], &[cmd("make deps", "")]));
    }

    #[test]
    fn el_resumen_suma_y_guarda_el_primero() {
        let summary = summarize(&status_of(vec![("a.rs", 100, 5), ("b.rs", 20, 3)], true, 2));
        assert_eq!((summary.added, summary.removed), (120, 8));
        assert_eq!(summary.files, 2);
        assert_eq!(summary.first, Some(PathBuf::from("a.rs")));
        assert!(summary.dirty && summary.error.is_none());
        let empty = summarize(&status_of(vec![], false, 0));
        assert_eq!((empty.added, empty.removed, empty.files), (0, 0, 0));
        assert_eq!(empty.first, None);
    }

    #[test]
    fn el_conteo_distigue_carga_error_limpio_y_cambios() {
        assert_eq!(counts(None), Counts::Loading);
        assert_eq!(counts(Some(&WorktreeSummary { error: Some("git falló".to_string()), ..WorktreeSummary::default() })), Counts::Error);
        assert_eq!(counts(Some(&WorktreeSummary::default())), Counts::Clean);
        // Sucio pero sin commits: se cuentan los sin commitear.
        assert_eq!(
            counts(Some(&WorktreeSummary { dirty: true, uncommitted: 2, ..WorktreeSummary::default() })),
            Counts::Changed { added: 0, removed: 0, files: 2 }
        );
        assert_eq!(
            counts(Some(&summarize(&status_of(vec![("a.rs", 120, 8)], false, 1)))),
            Counts::Changed { added: 120, removed: 8, files: 1 }
        );
    }

    #[test]
    fn la_carpeta_se_abrevia_a_tres_tramos() {
        assert_eq!(short_dir(Path::new("/datos/worktrees/atic-1a2b3c4d/c2-r1")), "…/worktrees/atic-1a2b3c4d/c2-r1");
        assert_eq!(short_dir(Path::new("/a/b")), "…/a/b");
        assert_eq!(short_dir(Path::new("/solo")), "…/solo");
    }

    #[test]
    fn la_elision_corta_por_el_medio() {
        assert_eq!(elide_middle("atic/c1/c2-tema", 72), "atic/c1/c2-tema");
        let largo = format!("atic/padre-largo/{}{}", "hijo-muy-largo-", "x".repeat(100));
        let elidido = elide_middle(&largo, 40);
        assert_eq!(elidido.chars().count(), 40);
        assert!(elidido.contains('…') && elidido.ends_with("xxxxxxxxxxxxx"));
        assert!(elidido.starts_with("atic/padre-l"));
        assert_eq!(elide_middle("abcdef", 2), "ab");
    }

    #[test]
    fn el_chip_deriva_del_hijo_y_su_git() {
        let con_trabajo = summarize(&status_of(vec![("a.rs", 3, 1)], false, 1));
        let limpio = WorktreeSummary::default();
        // Trabajando mientras el turno sigue (aunque esté limpio).
        assert_eq!(pick_chip(&ChildState::Working, None, None), Some(Chip::Working));
        assert_eq!(pick_chip(&ChildState::Starting, Some(&limpio), None), Some(Chip::Working));
        assert_eq!(pick_chip(&ChildState::Permission("Bash".to_string()), Some(&limpio), None), Some(Chip::Working));
        assert_eq!(pick_chip(&ChildState::Queued, None, None), Some(Chip::Working));
        // Terminado con commits o sucio: sin fusionar; limpio: sin chip.
        assert_eq!(pick_chip(&ChildState::Done, Some(&con_trabajo), None), Some(Chip::Unmerged));
        assert_eq!(pick_chip(&ChildState::Failed, Some(&con_trabajo), None), Some(Chip::Unmerged));
        assert_eq!(pick_chip(&ChildState::Done, Some(&limpio), None), None);
        assert_eq!(pick_chip(&ChildState::Gone, None, None), None);
        // Lo que dice la integración manda sobre lo derivado.
        assert_eq!(pick_chip(&ChildState::Done, Some(&con_trabajo), Some(IntegrateState::Merged)), Some(Chip::Merged));
        assert_eq!(pick_chip(&ChildState::Working, None, Some(IntegrateState::Conflict)), Some(Chip::Conflict));
        assert_eq!(pick_chip(&ChildState::Done, Some(&limpio), Some(IntegrateState::Discarded)), Some(Chip::Discarded));
    }
}
