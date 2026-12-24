//! La compuerta: antes de que el trabajo de un subagente llegue a quien delegó, Atic corre
//! las comprobaciones del proyecto (`checks.rs`) sobre lo que commiteó en su worktree. Si
//! fallan, se lo devuelve al **mismo** hijo, a lo más `MAX_ROUNDS` veces; después entrega
//! igual, diciéndolo. El padre recibe el resultado una sola vez, con el veredicto.
//!
//! Aplica a un hijo que implementa, con worktree propio y cambios. Mientras comprueba, el
//! hijo sigue en `Hold::Finishing`: no toma otro turno, no se integra ni se le quita el
//! worktree, y quien lo espera sigue esperando. Su cupo tampoco se libera.
//!
//! Todo termina en `checks_done`, también cuando la compuerta no aplica: ese es el punto
//! donde engancharse para revisar el trabajo antes de entregarlo.
//!
//! Aquí va también `atic_check` (`/v1/check`), para que un agente corra las comprobaciones
//! de su carpeta por la misma cola en vez de compilar por su cuenta.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use gpui::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::checks::{self, Approval, Cancel, Progress, Report, Status, Verdict, Why};
use super::chat::Chat;
use super::child_worktree::{self, ChildWorktree, TurnClose};
use super::delegate::{self, Delegation, Ended, FinishedTurn, Hold};
use super::hub::{self, Caller, HubFault, HubReply};
use super::{review, worktrees, CodeView};

/// Cuántas veces se le devuelve el error al mismo hijo.
pub const MAX_ROUNDS: u8 = 2;

/// Quién cortó una comprobación.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelBy {
    /// Quien delegó (`atic_cancel`, `atic_close`, detener al padre).
    Parent,
    /// La persona, desde la tarjeta.
    Person,
    /// Se cerró la conversación.
    Closed,
}

/// Lo de la compuerta que lleva cada `Delegation` (y viaja en su `tag`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    /// Rondas de arreglo pedidas para el encargo en curso.
    pub rounds: u8,
    /// Las comprobaciones corren ahora.
    pub checking: bool,
    /// Atic se cerró comprobando: lo que commiteó está completo y se comprueba de nuevo.
    #[serde(skip)]
    pub interrupted: bool,
    /// Un hermano esperaba su commit para integrar solo, antes de una ronda de arreglo.
    pub sibling_waits: bool,
    /// Lo último que se comprobó, para la tarjeta.
    pub report: Option<Report>,
    /// En qué va la comprobación que corre.
    #[serde(skip)]
    pub current: Option<Progress>,
    #[serde(skip)]
    running: Option<(Cancel, Option<CancelBy>)>,
    /// «Ahora no» en el aviso sobre la caja: la tarjeta del subagente lo sigue ofreciendo.
    #[serde(skip)]
    pub hushed: bool,
}

impl PartialEq for Gate {
    fn eq(&self, other: &Self) -> bool {
        (self.rounds, self.checking, self.sibling_waits, &self.report) == (other.rounds, other.checking, other.sibling_waits, &other.report)
    }
}

impl Gate {
    /// Al retomar la delegación no hay nada corriendo: si hacía falta, se lanza de nuevo.
    pub fn restored(mut self) -> Self {
        self.interrupted = std::mem::take(&mut self.checking);
        self
    }

    /// Los comandos que la persona tiene que aprobar para poder comprobar.
    pub fn awaiting(&self) -> Option<&Approval> {
        let report = self.report.as_ref().filter(|report| !self.checking && report.verdict == Verdict::Unchecked(Why::NotApproved))?;
        report.approval.as_ref()
    }

    /// Terminó mal: no entra sola en la integración.
    pub fn failed(&self) -> bool {
        self.report.as_ref().is_some_and(|report| report.verdict == Verdict::Failed)
    }
}

/// ¿Ocupa un cupo de subagentes? Trabajando, o mientras se comprueba lo suyo (puede volver a
/// trabajar para arreglarlo).
pub(super) fn occupies_slot(chat: &Chat) -> bool {
    chat.busy || chat.delegation.as_ref().is_some_and(|d| d.gate.checking)
}

/// Qué hacer con el turno que acaba de terminar.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    /// La compuerta no aplica.
    Skip,
    Unchecked(Why),
    Check,
}

/// Aplica a quien implementa en su worktree y cambió algo, si alguien espera el resultado
/// (o ya está arreglando). Un turno detenido o con error no se comprueba, y un revisor nunca.
fn entry(changed: bool, role: Option<&str>, reviewer: bool, waited: bool, ended: Ended, gate_on: bool) -> Entry {
    if reviewer || !changed || !waited || !child_worktree::edits_by_default(role) {
        return Entry::Skip;
    }
    match ended {
        Ended::Failed => Entry::Unchecked(Why::TurnFailed),
        Ended::Cancelled => Entry::Unchecked(Why::TurnStopped),
        Ended::Done if !gate_on => Entry::Unchecked(Why::GateOff),
        Ended::Done => Entry::Check,
    }
}

/// Los checks corren sobre su worktree: si quedó algo sin commitear, también lo vieron.
fn left_out_note(count: usize) -> String {
    match count {
        0 => String::new(),
        n => format!("Ojo: {n} archivo(s) quedaron sin commitear en su worktree y los checks corrieron con ellos presentes"),
    }
}

/// Qué hacer con un veredicto.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Devolvérselo al hijo para que lo arregle.
    Fix,
    Deliver,
}

/// Solo un fallo vuelve al hijo, mientras queden rondas y alguien espere el resultado (si
/// nadie lo espera, otra ronda solo gasta cuota).
fn next(verdict: &Verdict, rounds: u8, waiting: bool) -> Next {
    if *verdict == Verdict::Failed && rounds < MAX_ROUNDS && waiting {
        Next::Fix
    } else {
        Next::Deliver
    }
}

// --- Lo que se le cuenta a los agentes ---------------------------------------------------

fn seconds(report: &Report) -> String {
    report.results.iter().map(|r| format!("{} {} s", r.name, r.secs)).collect::<Vec<_>>().join(", ")
}

fn failures(report: &Report) -> String {
    report
        .results
        .iter()
        .filter(|r| r.status != Status::Passed)
        .map(|r| match (r.status, r.code) {
            (Status::TimedOut, _) => format!("`{}` (se pasó del tiempo)", r.name),
            (Status::Cancelled, _) => format!("`{}` (cortado)", r.name),
            (_, Some(code)) => format!("`{}` (código {code})", r.name),
            _ => format!("`{}`", r.name),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Lo que se le pasa a un agente de una lista sin aprobar: el resto está en la tarjeta.
const MAX_COMMANDS_CHARS: usize = 600;

fn clipped(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

fn why_text(why: &Why, report: &Report) -> String {
    match why {
        Why::NotApproved => {
            let commands = report.approval.as_ref().map(|a| a.commands().join("; ")).unwrap_or_default();
            let commands = clipped(&commands, MAX_COMMANDS_CHARS);
            format!("la persona todavía no aprueba estos comandos en Atic Code (en la tarjeta del subagente o en Ajustes): {commands}. No los apruebes ni los corras en su lugar")
        }
        Why::NoChecks if report.suggestion.is_empty() => format!("el proyecto no declara `{}`", checks::CHECKS_FILE),
        Why::NoChecks => format!("el proyecto no declara `{}` (Atic sugiere: {})", checks::CHECKS_FILE, report.suggestion.join(", ")),
        Why::NoneApplies => "ningún check aplica a los archivos que cambiaron".to_string(),
        Why::Error(error) => error.clone(),
        Why::LowDisk(free) => format!("queda poco disco ({free} GB libres) para compilar: libera espacio y reintenta"),
        Why::GateOff => "la comprobación al terminar está apagada en Ajustes".to_string(),
        Why::TurnFailed => "el turno terminó con error".to_string(),
        Why::TurnStopped => "el turno se detuvo".to_string(),
        Why::Closed => "se cerró su conversación".to_string(),
        Why::Stopped => "la persona detuvo las comprobaciones".to_string(),
        Why::Cancelled => "se canceló al subagente".to_string(),
    }
}

/// El veredicto, como lo lee quien delegó (o quien llamó a `atic_check`).
pub(super) fn verdict_text(report: &Report, rounds: u8) -> String {
    let fixes = match rounds {
        0 => String::new(),
        1 => " tras 1 ronda de arreglos".to_string(),
        n => format!(" tras {n} rondas de arreglos"),
    };
    let mut text = match &report.verdict {
        Verdict::Passed => format!("Comprobación de Atic: PASÓ{fixes} ({}).", seconds(report)),
        Verdict::Failed => format!("Comprobación de Atic: FALLÓ{fixes}: {}.", failures(report)),
        Verdict::Unchecked(why) => format!("Comprobación de Atic: no se comprobó: {}.", why_text(why, report)),
    };
    if !report.note.is_empty() {
        text.push_str(&format!(" {}.", report.note));
    }
    if report.definition_changed {
        text.push_str(&format!(" Ojo: el cambio toca `{}`; corrí la versión de la base, revísalo.", checks::CHECKS_FILE));
    }
    if report.restored > 0 {
        text.push_str(&format!(" Los checks tocaron {} archivo(s) de su worktree y los dejé como estaban.", report.restored));
    }
    if let Some(log) = report.log.as_ref() {
        text.push_str(&format!(" Salida completa: {}", log.display()));
    }
    if report.verdict == Verdict::Failed && !report.tail.is_empty() {
        text.push_str(&format!("\n\nFinal de la salida:\n```\n{}\n```", report.tail.trim_end()));
    }
    text
}

/// Lo que se le devuelve al hijo para que arregle.
fn fix_text(report: &Report, round: u8) -> String {
    let mut text = format!(
        "Fallaron las comprobaciones sobre lo que commiteaste: {}. Arréglalo en tu worktree, commitea y termina (ronda {round} de {MAX_ROUNDS}). No desactives, borres ni aflojes tests o checks para que pase; si crees que el check está mal, dilo en tu respuesta.",
        failures(report)
    );
    if let Some(log) = report.log.as_ref() {
        text.push_str(&format!("\nSalida completa: {}", log.display()));
    }
    if !report.tail.is_empty() {
        text.push_str(&format!("\n\nFinal de la salida:\n```\n{}\n```", report.tail.trim_end()));
    }
    text
}

const FIX_LEAD: &str = "Atic corrió las comprobaciones del proyecto sobre tu trabajo (no es un mensaje del usuario). El informe va abajo, en result.";

/// El veredicto como dato, para quien lee el resultado sin el texto. `summary` es el mismo
/// texto sin la cola de la salida: es lo que ve un revisor.
fn report_json(report: &Report, rounds: u8) -> Value {
    let mut value = serde_json::to_value(report).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        // La lista completa es para la tarjeta, no para los agentes.
        object.remove("approval");
    }
    let mut short = report.clone();
    short.tail.clear();
    value["summary"] = json!(verdict_text(&short, rounds));
    value["rounds"] = json!(rounds);
    value
}

/// ¿El resultado de un hijo dice que sus comprobaciones fallaron? Ahí no se gasta en un revisor.
pub(super) fn checks_failed(result: &Value) -> bool {
    result["checks"]["verdict"] == "failed"
}

/// Si no había nada que comprobar, decirlo en cada entrega sería ruido: va solo como dato.
fn worth_telling(verdict: &Verdict) -> bool {
    !matches!(verdict, Verdict::Unchecked(Why::NoChecks | Why::NoneApplies | Why::GateOff))
}

/// Deja el veredicto delante de la respuesta del hijo y como dato en su resultado.
fn annotate(turn: &mut FinishedTurn, report: &Report, rounds: u8) {
    if worth_telling(&report.verdict) {
        let verdict = verdict_text(report, rounds);
        turn.reply = if turn.reply.trim().is_empty() { verdict } else { format!("{verdict}\n\n{}", turn.reply) };
    }
    turn.checks = Some(report_json(report, rounds));
}

// --- atic_check --------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CheckBody {
    only: Vec<String>,
}

/// Una comprobación pedida por un agente, en curso.
struct Job {
    key: String,
    cancel: Cancel,
    only: Vec<String>,
    waiters: Vec<(u64, mpsc::Sender<HubReply>)>,
}

/// Una que terminó sin que nadie alcanzara a leerla: se entrega al volver a pedirla, si los
/// archivos no cambiaron.
struct Finished {
    key: String,
    only: Vec<String>,
    stamp: u64,
    report: Report,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static FINISHED: Mutex<Vec<Finished>> = Mutex::new(Vec::new());
static NEXT_WAITER: AtomicU64 = AtomicU64::new(1);

fn jobs() -> std::sync::MutexGuard<'static, Vec<Job>> {
    JOBS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn finished() -> std::sync::MutexGuard<'static, Vec<Finished>> {
    FINISHED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Corta la comprobación que pidió `key`, si hay.
pub(super) fn cancel_check(key: &str) -> bool {
    jobs().iter().find(|job| job.key == key).map(|job| job.cancel.cancel()).is_some()
}

/// Una foto de los archivos de `dir`: cambia con un commit, un diff o un archivo nuevo.
/// `None` sin git o sin commits: ahí no se puede saber, y no se reusa ningún resultado.
fn stamp(dir: &Path) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    for args in [&["rev-parse", "HEAD"][..], &["diff", "HEAD", "--binary"], &["status", "--porcelain=v1", "--untracked-files=all"]] {
        worktrees::salida(dir, args).ok()?.hash(&mut hasher);
    }
    // Lo nuevo no sale en el diff: se mira su tamaño y su fecha.
    let root = checks::toplevel(dir)?;
    let new = worktrees::salida(&root, &["ls-files", "--others", "--exclude-standard", "-z"]).ok()?;
    for name in String::from_utf8_lossy(&new).split('\0').filter(|name| !name.is_empty()) {
        let meta = std::fs::metadata(root.join(name)).ok();
        meta.as_ref().map(std::fs::Metadata::len).hash(&mut hasher);
        meta.and_then(|meta| meta.modified().ok()).hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// Corre lo pedido (o reusa lo que nadie alcanzó a leer), en su propio hilo y sin la vista:
/// cerrar la ventana no deja el pedido colgado. `true` si falta una aprobación.
fn run_job(key: &str, request: &checks::Request, cancel: &Cancel) -> bool {
    let cached = {
        let mut done = finished();
        let at = done.iter().position(|f| f.key == key);
        at.map(|at| done.remove(at)).filter(|f| f.only == request.only)
    };
    let cached = cached.filter(|f| stamp(&request.dir) == Some(f.stamp)).map(|f| f.report);
    let report = cached.unwrap_or_else(|| checks::evaluate(request, cancel, &|_| {}));
    let not_approved = report.verdict == Verdict::Unchecked(Why::NotApproved);
    // La foto de después: si los checks mismos tocan archivos, el resultado igual vale.
    let after = stamp(&request.dir);
    let job = {
        let mut running = jobs();
        let at = running.iter().position(|job| job.key == key);
        at.map(|at| running.remove(at))
    };
    let Some(job) = job else {
        return not_approved;
    };
    let answer = check_reply(&report);
    let mut delivered = false;
    for (_, waiter) in job.waiters {
        delivered |= waiter.send(Ok(answer.clone())).is_ok();
    }
    if let Some(stamp) = after.filter(|_| !delivered && matches!(report.verdict, Verdict::Passed | Verdict::Failed)) {
        finished().push(Finished { key: job.key, only: job.only, stamp, report });
    }
    not_approved
}

fn check_reply(report: &Report) -> Value {
    let status = match &report.verdict {
        Verdict::Passed => "passed",
        Verdict::Failed => "failed",
        Verdict::Unchecked(Why::NotApproved) => "not_approved",
        Verdict::Unchecked(Why::NoChecks) => "no_checks",
        Verdict::Unchecked(Why::Stopped) => "cancelled",
        Verdict::Unchecked(_) => "unchecked",
    };
    let results: Vec<Value> = report.results.iter().map(|r| json!({ "name": r.name, "status": r.status, "seconds": r.secs })).collect();
    json!({ "status": status, "summary": verdict_text(report, 0), "results": results, "log": report.log })
}

enum Event {
    Progress(Progress),
    Done(Report),
}

impl CodeView {
    // --- La compuerta ------------------------------------------------------------------

    fn delegation_mut(&mut self, key: &str) -> Option<&mut Delegation> {
        self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut())
    }

    /// Terminó el turno de un hijo y su trabajo ya está commiteado: se comprueba antes de
    /// entregarlo, si corresponde.
    pub(super) fn gate_turn(&mut self, turn: FinishedTurn, closed: Option<(ChildWorktree, TurnClose)>, cx: &mut Context<Self>) {
        // Si todavía corría un `atic_check` suyo, ya no lo espera nadie.
        cancel_check(&turn.key);
        let changed = closed.as_ref().is_some_and(|(_, close)| !close.removed && (close.done.ahead > 0 || close.done.files_total > 0));
        let gate_on = !self.configs.checks_gate_off;
        let reviewer = self.chats.iter().any(|c| c.key == turn.key && review::review_of_cwd(&c.cwd).is_some());
        let delegation = self.delegation_mut(&turn.key);
        // Si ya se entregó (un turno que se abrió solo), nadie espera un veredicto. Cerrada
        // la conversación, quien delegó igual espera el resultado.
        let waited = turn.pending || delegation.as_ref().is_some_and(|d| d.external || d.gate.rounds > 0);
        let open = delegation.is_some();
        let fixing = delegation.and_then(|d| d.gate.report.clone().filter(|_| d.gate.rounds > 0));
        let next = entry(changed, turn.role.as_deref(), reviewer, waited, turn.ended, gate_on);
        if next == Entry::Skip {
            self.checks_done(turn, closed, None, cx);
            return;
        }
        if !open {
            self.checks_done(turn, closed, Some(Report::unchecked(Why::Closed)), cx);
            return;
        }
        // Ya empezó otro turno (mientras se guardaba este): se comprueba ese.
        if self.superseded(&turn.key, cx) {
            return;
        }
        match (next, closed.as_ref().map(|(work, _)| work.clone())) {
            (Entry::Check, Some(work)) => {
                let key = turn.key.clone();
                self.start_checks(&key, &work, None, move |view, report, cx| view.gate_done(turn, closed, report, cx), cx);
            }
            (Entry::Unchecked(why), _) => {
                // En medio de un arreglo vale el fallo que se quería arreglar.
                let report = match fixing {
                    Some(mut report) => {
                        report.note = format!("El turno de arreglo no terminó: {}", why_text(&why, &report));
                        report
                    }
                    None => Report::unchecked(why),
                };
                self.checks_done(turn, closed, Some(report), cx);
            }
            _ => self.checks_done(turn, closed, None, cx),
        }
    }

    /// Corre las comprobaciones de un hijo en su worktree, fuera del hilo de la interfaz.
    /// `trust` es lo que la persona acaba de aprobar.
    fn start_checks(
        &mut self,
        key: &str,
        work: &ChildWorktree,
        trust: Option<Approval>,
        done: impl FnOnce(&mut Self, Report, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let cancel = Cancel::default();
        if let Some(delegation) = self.delegation_mut(key) {
            delegation.gate.checking = true;
            delegation.gate.interrupted = false;
            delegation.gate.current = None;
            delegation.gate.running = Some((cancel.clone(), None));
        }
        self.sync_tag(key);
        let request = checks::Request {
            dir: work.path.clone(),
            checkout: Some(work.repo_root.clone()),
            base: Some(work.base_commit.clone()),
            env: work.env_extra.clone(),
            only: Vec::new(),
            // Con algo suyo corriendo en segundo plano podría estar editando: no se le
            // devuelve ningún archivo.
            restore: !self.chats.iter().any(|c| c.key == key && c.in_use()),
            key: key.to_string(),
        };
        self.run_checks(request, cancel, trust, Some(key.to_string()), done, cx);
        cx.notify();
    }

    /// El hilo de una comprobación y la vuelta a la vista. `shown` es la conversación cuya
    /// tarjeta dice en qué va.
    fn run_checks(
        &mut self,
        mut request: checks::Request,
        cancel: Cancel,
        trust: Option<Approval>,
        shown: Option<String>,
        done: impl FnOnce(&mut Self, Report, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        // Si se cierra la ventana, nadie va a leer el resultado: se corta (al volver se
        // comprueba de nuevo).
        cx.on_release({
            let cancel = cancel.clone();
            move |_, _| cancel.cancel()
        })
        .detach();
        let (send, mut receive) = futures::channel::mpsc::unbounded::<Event>();
        std::thread::spawn(move || {
            if let Some(approval) = trust {
                checks::trust(&approval);
            }
            // Devolver archivos a como estaban solo en un worktree de Atic, jamás en el tuyo.
            request.restore = request.restore && child_worktree::ensure_managed(&request.dir).is_ok();
            let report = checks::evaluate(&request, &cancel, &|progress| {
                let _ = send.unbounded_send(Event::Progress(progress));
            });
            let _ = send.unbounded_send(Event::Done(report));
        });
        cx.spawn(async move |this, cx| {
            let mut report = None;
            while let Some(event) = receive.next().await {
                match event {
                    Event::Progress(progress) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(delegation) = shown.as_deref().and_then(|key| view.delegation_mut(key)) {
                                delegation.gate.current = Some(progress);
                                cx.notify();
                            }
                        });
                    }
                    Event::Done(done) => {
                        report = Some(done);
                        break;
                    }
                }
            }
            // Un hilo que muere sin contestar no puede dejar al hijo ocupado para siempre.
            let report = report.unwrap_or_else(|| Report::unchecked(Why::Error("la comprobación se cortó".to_string())));
            let _ = this.update(cx, |view, cx| {
                done(view, report, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Mientras se guardaba o comprobaba, el hijo empezó otro turno: lo que vale es ese. El
    /// resultado del anterior no se entrega (nadie se enteraría del nuevo) y el que viene se
    /// comprueba igual. `false` si no hay otro turno.
    fn superseded(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return false;
        };
        let busy = chat.busy;
        let Some(delegation) = chat.delegation.as_mut() else {
            return false;
        };
        let finished = matches!(delegation.hold, Some(Hold::Finishing { again: Some(_), .. }));
        if !(busy || finished) {
            return false;
        }
        let Some(Hold::Finishing { again, auto, queue }) = delegation.hold.take() else {
            return false;
        };
        delegation.gate.sibling_waits |= auto;
        self.sync_tag(key);
        if let Some((ended, error)) = again {
            self.delegate_finished(key, ended, error, cx);
        }
        if let Some(interrupted) = queue {
            self.flush_queue(key, interrupted, cx);
        }
        true
    }

    fn gate_done(&mut self, mut turn: FinishedTurn, closed: Option<(ChildWorktree, TurnClose)>, mut report: Report, cx: &mut Context<Self>) {
        let key = turn.key.clone();
        let Some(delegation) = self.delegation_mut(&key) else {
            if report.verdict == Verdict::Unchecked(Why::Stopped) {
                report.verdict = Verdict::Unchecked(Why::Closed);
            }
            self.checks_done(turn, closed, Some(report), cx);
            return;
        };
        delegation.gate.checking = false;
        delegation.gate.current = None;
        match delegation.gate.running.take().and_then(|(_, by)| by) {
            Some(CancelBy::Parent) => {
                turn.ended = Ended::Cancelled;
                report.verdict = Verdict::Unchecked(Why::Cancelled);
            }
            Some(CancelBy::Person) => report.verdict = Verdict::Unchecked(Why::Stopped),
            Some(CancelBy::Closed) => report.verdict = Verdict::Unchecked(Why::Closed),
            None => {}
        }
        turn.elapsed = delegation.started.elapsed();
        report.add_note(&left_out_note(closed.as_ref().map_or(0, |(_, close)| close.done.left_out.len())));
        if turn.ended != Ended::Cancelled && delegation.pending() {
            delegation.gate.report = Some(report.clone());
            if self.superseded(&key, cx) {
                return;
            }
        }
        let Some(delegation) = self.delegation_mut(&key) else {
            return;
        };
        match next(&report.verdict, delegation.gate.rounds, delegation.pending()) {
            Next::Fix => self.gate_fix(&key, report, cx),
            Next::Deliver => self.checks_done(turn, closed, Some(report), cx),
        }
    }

    /// Le devuelve el error al mismo hijo. Sigue siendo el mismo encargo: ni su reloj ni a
    /// quién despierta cambian.
    fn gate_fix(&mut self, key: &str, report: Report, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return;
        };
        let title = chat.title.clone();
        let Some(delegation) = chat.delegation.as_mut() else {
            return;
        };
        delegation.gate.rounds += 1;
        if let Some(Hold::Finishing { auto, .. }) = delegation.hold.take() {
            delegation.gate.sibling_waits |= auto;
        }
        delegation.last = None;
        let message = delegate::atic_message(FIX_LEAD, "comprobacion", "Comprobaciones que fallaron", &fix_text(&report, delegation.gate.rounds));
        delegation.gate.report = Some(report);
        tracing::info!(key = %key, ronda = delegation.gate.rounds, "atic code: las comprobaciones fallaron, vuelve al subagente");
        self.dispatch_message(key.to_string(), message, Vec::new(), Vec::new(), cx);
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.title = title;
        }
        self.sync_tag(key);
        self.watch_stall(key, cx);
    }

    /// **El único punto donde la compuerta termina**, haya comprobado o no: de aquí el
    /// resultado sale a quien lo espera. `report` es `None` cuando no aplica (no implementa,
    /// no va aislado o no cambió nada).
    ///
    /// Para revisar el trabajo antes de entregarlo (un revisor independiente), engánchate
    /// aquí: el hijo sigue en `Hold::Finishing` y basta con llamar a `deliver_turn` después.
    /// Conviene revisar solo si `report` es `None` o su veredicto es `Passed`.
    pub(super) fn checks_done(&mut self, mut turn: FinishedTurn, closed: Option<(ChildWorktree, TurnClose)>, report: Option<Report>, cx: &mut Context<Self>) {
        let mut rounds = 0;
        if let Some(delegation) = self.delegation_mut(&turn.key) {
            rounds = std::mem::take(&mut delegation.gate.rounds);
            delegation.gate.checking = false;
            delegation.gate.interrupted = false;
            delegation.gate.current = None;
            delegation.gate.running = None;
            if std::mem::take(&mut delegation.gate.sibling_waits) {
                if let Some(Hold::Finishing { auto, .. }) = delegation.hold.as_mut() {
                    *auto = true;
                }
            }
            if report.is_some() {
                delegation.gate.report = report.clone();
            }
        }
        if let Some(report) = report.as_ref() {
            annotate(&mut turn, report, rounds);
        }
        self.deliver_turn(turn, closed, cx);
    }

    // --- Cortar ------------------------------------------------------------------------

    /// Corta lo que se esté comprobando de `key`: la compuerta o su `atic_check`.
    pub(super) fn gate_cancel(&mut self, key: &str, by: CancelBy) {
        cancel_check(key);
        if let Some((cancel, who)) = self.delegation_mut(key).and_then(|d| d.gate.running.as_mut()) {
            who.get_or_insert(by);
            cancel.cancel();
        }
    }

    pub(super) fn gate_cancel_children(&mut self, parent: &str, by: CancelBy) {
        let children: Vec<String> = self.chats.iter().filter(|c| c.delegation.as_ref().is_some_and(|d| d.parent == parent)).map(|c| c.key.clone()).collect();
        for key in children {
            self.gate_cancel(&key, by);
        }
    }

    // --- Desde la tarjeta y Ajustes ------------------------------------------------------

    /// Vuelve a comprobar el worktree de un hijo, sin devolverle nada ni avisar al padre
    /// (no gasta cuota). Con `trust`, la persona acaba de aprobar esa lista: si era lo que
    /// faltaba para comprobar su encargo y falla, vuelve al hijo como en la primera entrega.
    pub(super) fn gate_retry(&mut self, key: &str, trust: Option<Approval>, cx: &mut Context<Self>) {
        let busy = self.chats.iter().any(|c| c.key == key && c.busy) || self.queued_children.iter().any(|(queued, _)| queued == key);
        let free = self.delegation_mut(key).filter(|d| !busy && d.hold.is_none());
        let Some((delegation, work)) = free.and_then(|d| d.worktree.clone().map(|work| (d, work))) else {
            // Aunque no se pueda correr ahora, la aprobación vale.
            if let Some(approval) = trust {
                cx.background_executor().spawn(async move { checks::trust(&approval) }).detach();
            }
            self.show_toast(crate::i18n::t("pill.code.checks.busy").to_string(), cx);
            return;
        };
        delegation.hold = Some(Hold::Finishing { again: None, auto: false, queue: None });
        // Se entregó sin comprobar: esta es la primera vez de verdad.
        let first = trust.is_some() && delegation.gate.awaiting().is_some();
        let (child, kept) = (key.to_string(), work.clone());
        self.start_checks(key, &work, trust, move |view, report, cx| view.gate_retry_done(&child, kept, report, first, cx), cx);
    }

    fn gate_retry_done(&mut self, key: &str, work: ChildWorktree, mut report: Report, first: bool, cx: &mut Context<Self>) {
        let Some(delegation) = self.delegation_mut(key) else {
            // La cerraron mientras comprobaba: recién ahora se puede revisar su worktree.
            self.clean_closed_worktree(work, cx);
            return;
        };
        delegation.gate.checking = false;
        delegation.gate.current = None;
        if delegation.gate.running.take().and_then(|(_, by)| by).is_some() {
            report.verdict = Verdict::Unchecked(Why::Stopped);
        }
        // Quien lee su resultado ve el veredicto nuevo, y quien entró a esperar mientras
        // tanto no se queda colgado. Al padre no se le avisa.
        if let Some(last) = delegation.last.as_mut() {
            last["checks"] = report_json(&report, 0);
            for (_, waiter) in delegation.waiters.drain(..) {
                let _ = waiter.send(Ok(last.clone()));
            }
        }
        // Aprobó y sigue sin aprobar: el archivo cambió entre medio o no se pudo guardar.
        let unsaved = first && report.verdict == Verdict::Unchecked(Why::NotApproved);
        let fix = (first && !delegation.external).then(|| report.clone());
        delegation.gate.report = Some(report);
        let parent = delegation.parent.clone();
        let (again, auto, queue) = match delegation.hold.take() {
            Some(Hold::Finishing { again, auto, queue }) => (again, auto, queue),
            other => {
                delegation.hold = other;
                (None, false, None)
            }
        };
        // El padre ya siguió con el trabajo sin comprobar: se entera cuando quede arreglado (o
        // al agotar las rondas), con el resultado del turno nuevo.
        let free = again.is_none() && queue.is_none() && self.chats.iter().any(|c| c.key == parent);
        if let Some(report) = fix.filter(|report| free && next(&report.verdict, 0, true) == Next::Fix) {
            self.gate_late_fix(key, report, auto, cx);
            return;
        }
        if unsaved {
            self.show_toast(crate::i18n::t("pill.code.checks.notSaved").to_string(), cx);
        }
        self.sync_tag(key);
        self.start_queued(cx);
        if auto {
            self.maybe_auto_integrate(&parent, cx);
        }
        if let Some((ended, error)) = again {
            self.delegate_finished(key, ended, error, cx);
        }
        if let Some(interrupted) = queue {
            self.flush_queue(key, interrupted, cx);
        }
    }

    /// La primera comprobación llegó tarde (recién la aprobaron) y falló: es la primera ronda de
    /// arreglo, en un turno nuevo porque el anterior ya se entregó.
    fn gate_late_fix(&mut self, key: &str, report: Report, sibling_waits: bool, cx: &mut Context<Self>) {
        tracing::info!(key = %key, "atic code: aprobadas las comprobaciones, fallaron y vuelven al subagente");
        let message = delegate::atic_message(FIX_LEAD, "comprobacion", "Comprobaciones que fallaron", &fix_text(&report, 1));
        self.start_child_turn(key, message, cx);
        if let Some(delegation) = self.delegation_mut(key) {
            delegation.gate.rounds = 1;
            delegation.gate.sibling_waits = sibling_waits;
            delegation.gate.report = Some(report);
        }
        self.sync_tag(key);
        cx.notify();
    }

    /// «Crear .atic/checks.json» con lo que Atic reconoce del proyecto, y mostrar qué
    /// habría que aprobar.
    pub(super) fn gate_write_suggestion(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(root) = self.delegation_mut(key).and_then(|d| d.worktree.as_ref()).map(|work| work.repo_root.clone()) else {
            return;
        };
        let key = key.to_string();
        let write = cx.background_executor().spawn(async move { checks::write_suggestion(&root) });
        cx.spawn(async move |this, cx| {
            let written: Result<PathBuf, String> = write.await;
            let _ = this.update(cx, |view, cx| match written {
                Ok(path) => {
                    view.open_file(path, cx);
                    view.gate_retry(&key, None, cx);
                }
                Err(error) => view.show_toast(error, cx),
            });
        })
        .detach();
    }

    /// La persona aprueba una lista (Ajustes, la tarjeta o el aviso sobre la caja): se guarda y
    /// se comprueba a los subagentes que la esperaban.
    pub(super) fn approve_checks(&mut self, approval: Approval, cx: &mut Context<Self>) {
        tracing::info!(repo = %approval.repo, "atic code: comprobaciones aprobadas");
        let waiting: Vec<String> = self
            .chats
            .iter()
            .filter(|c| !c.busy && c.delegation.as_ref().is_some_and(|d| d.hold.is_none() && d.worktree.is_some() && d.gate.awaiting() == Some(&approval)))
            .map(|c| c.key.clone())
            .collect();
        if !waiting.is_empty() {
            for key in waiting {
                self.gate_retry(&key, Some(approval.clone()), cx);
            }
            self.show_toast(crate::i18n::t("pill.code.checks.approvedToast").to_string(), cx);
            cx.notify();
            return;
        }
        let save = cx.background_executor().spawn(async move { checks::trust(&approval) });
        cx.spawn(async move |this, cx| {
            save.await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn set_checks_gate(&mut self, on: bool, cx: &mut Context<Self>) {
        self.configs.checks_gate_off = !on;
        self.configs.save();
        cx.notify();
    }

    // --- atic_check --------------------------------------------------------------------

    /// `/v1/check`: la conversación que pide corre las comprobaciones de su carpeta. Si
    /// tardan más que lo que puede esperar, contesta `running` y al volver a llamar sigue
    /// esperando la misma.
    pub(super) fn hub_check(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let fail = |code: &'static str, message: &str| {
            let _ = reply.send(Err(HubFault::new(code, message.to_string())));
        };
        let Caller::Session(key) = caller else {
            return fail("not_found", "atic_check solo vale dentro de una conversación de Atic Code");
        };
        let wait = hub::wait_seconds(&body);
        let Ok(CheckBody { only }) = serde_json::from_value(body) else {
            return fail("bad_request", "`only` es una lista de nombres de checks");
        };
        let Some(chat) = self.chats.iter().find(|c| c.key == *key) else {
            return fail("not_found", "la conversación que pide ya no está abierta en Atic Code");
        };
        if review::review_of_cwd(&chat.cwd).is_some() {
            return fail("bad_request", "un revisor no corre comprobaciones: su resultado viene en el encargo");
        }
        if self.mode_of(chat) == "plan" {
            return fail("bad_request", "en modo plan no se corren comandos: pídelo al salir del plan");
        }
        let work = chat.delegation.as_ref().and_then(|d| d.worktree.clone());
        let request = checks::Request {
            dir: work.as_ref().map_or_else(|| chat.cwd.clone(), |work| work.path.clone()),
            checkout: work.as_ref().map(|work| work.repo_root.clone()),
            base: work.as_ref().map(|work| work.base_commit.clone()),
            env: work.map(|work| work.env_extra).unwrap_or_default(),
            only: only.clone(),
            restore: false,
            key: key.clone(),
        };
        let key = key.clone();
        let id = NEXT_WAITER.fetch_add(1, Ordering::Relaxed);
        let mut running = jobs();
        if let Some(job) = running.iter_mut().find(|job| job.key == key) {
            if job.only != only {
                drop(running);
                return fail("busy", "ya corre una comprobación tuya con otro `only`: espera su resultado");
            }
            job.waiters.push((id, reply));
        } else {
            let cancel = Cancel::default();
            running.push(Job { key: key.clone(), cancel: cancel.clone(), only, waiters: vec![(id, reply)] });
            drop(running);
            let (send, receive) = futures::channel::oneshot::channel();
            let job = key.clone();
            std::thread::spawn(move || {
                let _ = send.send(run_job(&job, &request, &cancel));
            });
            cx.spawn(async move |this, cx| {
                if receive.await == Ok(true) {
                    let _ = this.update(cx, |view, cx| view.show_toast(crate::i18n::t("pill.code.checks.askToast").to_string(), cx));
                }
            })
            .detach();
        }
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_secs(wait)).await;
            let mut running = jobs();
            let Some(job) = running.iter_mut().find(|job| job.key == key) else {
                return;
            };
            if let Some(at) = job.waiters.iter().position(|(waiter, _)| *waiter == id) {
                let (_, reply) = job.waiters.remove(at);
                let _ = reply.send(Ok(json!({
                    "status": "running",
                    "hint": "Siguen corriendo o esperan su turno. Vuelve a llamar atic_check (sin tocar archivos) para seguir esperando; no compiles por tu cuenta.",
                })));
            }
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;
