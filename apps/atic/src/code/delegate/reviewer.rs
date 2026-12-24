//! Lanzar y cerrar al revisor independiente de la rama de un subagente (lo sin interfaz está en
//! `code/review.rs`). El revisor es un hijo más de la conversación que delegó, con rol
//! `review`, pero trabaja en una copia de solo lectura, sin las herramientas de Atic, y sus
//! permisos se rechazan solos. Se le reconoce por su carpeta (`review::review_of_cwd`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::Duration;

use gpui::Context;
use serde::Deserialize;
use serde_json::{json, Value};

use super::*;
use crate::code::delegation_log;
use crate::code::review::{self, CopyRequest, Prepared, Review, State};
use crate::i18n::{t as tr, tf};

const HINT_REVIEW: &str = "El revisor trabaja en una copia de solo lectura. Su veredicto te llega solo como mensaje: termina tu turno y no lo esperes.";
const DENY_REVIEWER: &str = "Eres un revisor de solo lectura: no puedes escribir ni pedir permisos. Informa lo que encontraste.";

/// Cuánto de la respuesta del revisor se guarda.
const REPORT_KEPT: usize = 24_000;

/// Los agentes, en el orden en que se prefiere uno distinto del autor.
const REVIEWERS: [&str; 6] = ["claude", "codex", "antigravity", "opencode", "cursor", "grok"];

/// Lo pedido para una revisión.
#[derive(Clone, Debug, Default)]
struct Order {
    /// La conversación del autor, si sigue abierta.
    session: Option<String>,
    repo_root: PathBuf,
    branch: String,
    base: String,
    worktree: Option<PathBuf>,
    title: String,
    backend: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    auto: bool,
    may_send: bool,
    notify: bool,
    /// La persona ya aceptó el gasto: no se vuelve a mirar la cuota.
    allowed: bool,
}

/// Las revisiones que esperan que la persona permita un modelo que gasta.
fn waiting_orders() -> MutexGuard<'static, HashMap<String, Order>> {
    static ORDERS: std::sync::LazyLock<Mutex<HashMap<String, Order>>> = std::sync::LazyLock::new(Default::default);
    ORDERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ReviewBody {
    session: String,
    backend: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

fn filled(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v != "auto")
}

fn review_request(backend: &str, model: Option<String>, effort: Option<String>, title: &str, text: String) -> DelegateBody {
    DelegateBody {
        backend: Some(backend.to_string()),
        model,
        effort,
        role: Some("review".into()),
        label: Some(tf("pill.code.review.chatTitle", &[("title", &title)])),
        permission_mode: Some("default".into()),
        text,
        ..Default::default()
    }
}

impl CodeView {
    /// El pedido de revisión de un subagente que trabaja en su propia rama.
    fn order_for_child(&self, key: &str) -> Option<Order> {
        let chat = self.chats.iter().find(|c| c.key == key)?;
        if review::review_of_cwd(&chat.cwd).is_some() {
            return None;
        }
        let work = chat.delegation.as_ref()?.worktree.as_ref()?;
        Some(Order {
            session: Some(chat.key.clone()),
            repo_root: work.repo_root.clone(),
            branch: work.branch.clone(),
            base: work.base_commit.clone(),
            worktree: Some(work.path.clone()),
            title: chat.title.clone(),
            ..Default::default()
        })
    }

    /// La conversación que escribió la rama, si sigue abierta.
    pub(in crate::code) fn review_author(&self, repo: &Path, branch: &str) -> Option<&Chat> {
        self.chats.iter().find(|chat| {
            chat.delegation.as_ref().and_then(|d| d.worktree.as_ref()).is_some_and(|work| work.branch == branch && work.repo_root == repo)
        })
    }

    /// ¿Sigue en marcha la revisión `record`? (armando su copia, en cola o trabajando).
    pub(in crate::code) fn review_alive(&self, record: &Review) -> bool {
        review::is_preparing(&record.id)
            || review::held_elsewhere(record, std::process::id(), &delegation_log::alive)
            || self.chats.iter().any(|chat| {
                review::review_of_cwd(&chat.cwd).as_deref() == Some(record.id.as_str())
                    && (chat.busy || self.queued_children.iter().any(|(key, _)| *key == chat.key))
            })
    }

    /// «Pedir revisión» desde la tarjeta o «Pendientes». `base` es desde dónde parte la rama.
    pub(in crate::code) fn request_review(&mut self, repo_root: PathBuf, branch: String, base: String, path: Option<PathBuf>, title: String, cx: &mut Context<Self>) {
        let order = match self.review_author(&repo_root, &branch).map(|chat| chat.key.clone()).and_then(|key| self.order_for_child(&key)) {
            Some(order) => order,
            None => Order { repo_root, branch, base, worktree: path, title, ..Default::default() },
        };
        self.start_review_quietly(order, cx);
    }

    /// Una revisión pedida desde la interfaz (o sola): lo que falla se avisa en pantalla.
    fn start_review_quietly(&mut self, order: Order, cx: &mut Context<Self>) {
        let auto = order.auto;
        let (reply, answer) = mpsc::channel();
        self.start_review(order, reply, cx);
        if let Ok(Err(fault)) = answer.try_recv() {
            tracing::info!(code = %fault.code, message = %fault.message, auto, "atic code: la revisión no partió");
            if fault.code == "awaiting_user" {
                self.show_toast(tr("pill.code.review.askedSpend"), cx);
            } else {
                self.show_toast(tf("pill.code.review.notStarted", &[("reason", &fault.message)]), cx);
            }
        }
        cx.notify();
    }

    /// `/v1/review` (`atic_review`): quien delegó pide revisar a uno de sus hijos.
    pub(super) fn hub_review(&mut self, body: Value, caller: &Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let order = parse::<ReviewBody>(body).and_then(|request| {
            self.owned_mut(caller, &request.session)?;
            let mut order = self
                .order_for_child(&request.session)
                .ok_or_else(|| bad_request("ese subagente no trabaja en su propia rama (worktree): no hay un cambio que revisar aparte"))?;
            order.backend = filled(request.backend);
            order.model = filled(request.model);
            order.effort = filled(request.effort);
            order.notify = true;
            Ok(order)
        });
        match order {
            Ok(order) => self.start_review(order, reply, cx),
            Err(fault) => {
                let _ = reply.send(Err(fault));
            }
        }
    }

    /// La persona permitió el modelo de una revisión que esperaba (`answer_model`).
    pub(super) fn resume_review(&mut self, id: &str, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let order = waiting_orders().remove(id);
        match order {
            Some(order) => self.start_review(Order { allowed: true, ..order }, reply, cx),
            None => {
                let _ = reply.send(Err(bad_request("esa revisión ya no está pendiente: pídela de nuevo")));
            }
        }
    }

    fn can_review(&self, backend: &str) -> bool {
        match backend_cli(backend) {
            None => false,
            Some(None) => self.setup.is_none_or(|s| s.node && s.claude),
            // Codex y Antigravity tienen un modo que no escribe; los demás, solo si ya se
            // sabe que ofrecen uno.
            Some(Some(cli)) => {
                self.acp_installed.contains(&cli)
                    && (matches!(cli, "codex" | "agy")
                        || self.acp_drafts.get(cli).is_some_and(|draft| draft.modes.iter().any(|(id, _, _)| acp_read_only(id))))
            }
        }
    }

    /// Con qué se revisa: lo pedido; si no, el predeterminado de `review` de la selección
    /// vigente; si no, un agente distinto del autor que no obligue a preguntar por gasto.
    fn pick_reviewer(&self, order: &Order, caller: &Caller, author: Option<&str>) -> Result<(String, Option<String>, Option<String>), HubFault> {
        let parent_cli = match caller {
            Caller::Session(key) => self.chats.iter().find(|c| &c.key == key).and_then(|c| c.acp),
            Caller::External => None,
        };
        let parent = backend_of(parent_cli);
        let read_only = || bad_request("ese agente no tiene un modo de solo lectura que Atic conozca: elige Claude o Codex");
        if let Some(backend) = &order.backend {
            return if self.can_review(backend) { Ok((backend.clone(), order.model.clone(), order.effort.clone())) } else { Err(read_only()) };
        }
        if order.model.is_some() {
            return if self.can_review(parent) { Ok((parent.to_string(), order.model.clone(), order.effort.clone())) } else { Err(read_only()) };
        }
        let probe = DelegateBody { role: Some("review".into()), ..Default::default() };
        let (_, preferred, _) = self.resolve_model(&probe, parent_cli);
        let effort = order.effort.clone().or_else(|| filled(Some(preferred.effort.clone())));
        let model = filled(Some(preferred.model.clone()));
        if let Some(backend) = filled(Some(preferred.backend.clone())).filter(|b| self.can_review(b)) {
            return Ok((backend, model, effort));
        }
        if model.is_some() && self.can_review(parent) {
            return Ok((parent.to_string(), model, effort));
        }
        let free_to_use = |backend: &str| {
            self.can_review(backend) && matches!(self.model_gate(caller, &review_request(backend, None, effort.clone(), &order.title, String::new())), Ok(None))
        };
        if let Some(other) = REVIEWERS.iter().find(|backend| Some(**backend) != author && free_to_use(backend)) {
            return Ok((other.to_string(), None, effort));
        }
        author
            .into_iter()
            .chain([parent])
            .chain(REVIEWERS)
            .find(|backend| self.can_review(backend))
            .map(|backend| (backend.to_string(), None, effort))
            .ok_or_else(|| HubFault::new("backend_unavailable", "no hay ningún agente instalado que pueda revisar en solo lectura"))
    }

    fn start_review(&mut self, mut order: Order, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        let previous = review::latest(&order.repo_root, &order.branch);
        if previous.as_ref().is_some_and(|r| r.state == State::Running && self.review_alive(r)) {
            let _ = reply.send(Err(HubFault::new("busy", "ya hay una revisión de esa rama en curso")));
            return;
        }
        let author_chat = order.session.as_deref().and_then(|key| self.chats.iter().find(|c| c.key == key));
        if author_chat.is_some_and(|chat| chat.busy || chat.delegation.as_ref().is_some_and(Delegation::held)) {
            let _ = reply.send(Err(HubFault::new("busy", "el subagente sigue trabajando: pide la revisión cuando termine")));
            return;
        }
        let author = author_chat.and_then(|chat| chat.delegation.as_ref()).map(|d| d.backend.clone());
        let asked_by = author_chat.and_then(|chat| chat.delegation.as_ref()).map(|d| d.parent.clone());
        let parent = asked_by.as_deref().filter(|key| self.chats.iter().any(|c| &c.key == key)).map(str::to_string);
        let caller = parent.clone().map_or(Caller::External, Caller::Session);
        let (backend, model, effort) = match self.pick_reviewer(&order, &caller, author.as_deref()) {
            Ok(picked) => picked,
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        };
        order.backend = Some(backend.clone());
        order.model = model.clone();
        order.effort = effort.clone();
        let request = review_request(&backend, model.clone(), effort, &order.title, tf("pill.code.review.askTask", &[("title", &order.title)]));
        // La que pide un agente gasta como cualquier hijo suyo. La de la persona parte igual.
        if order.notify && !order.auto && !order.allowed {
            let target = self.quota_target(&caller, &request);
            if let Err(fault) = self.quota_refuses_review(target) {
                let _ = reply.send(Err(fault));
                return;
            }
        }
        match self.model_gate(&caller, &request) {
            Ok(None) => {}
            Ok(Some((backend, model))) => {
                let Some((parent, root)) = parent.as_deref().and_then(|key| self.chats.iter().find(|c| c.key == key)).map(|chat| (chat.key.clone(), root_of(chat))) else {
                    let _ = reply.send(Err(HubFault::new("model_spends", "ese modelo gasta y no hay una conversación donde pedir permiso")));
                    return;
                };
                let id = review::new_id();
                waiting_orders().insert(id.clone(), order);
                self.ask_model(ModelAsk { body: json!({ "reviewOrder": id }), caller, parent, root, backend, model }, &request, reply, cx);
                return;
            }
            Err(fault) => {
                let _ = reply.send(Err(fault));
                return;
            }
        }
        let id = review::new_id();
        let Some(dir) = review::copy_dir(&id) else {
            let _ = reply.send(Err(HubFault::new("internal", "no hay dónde dejar la copia para revisar")));
            return;
        };
        let reviewer_key = self.new_key();
        let record = Review {
            id: id.clone(),
            repo_root: order.repo_root.clone(),
            repo_canonical: order.repo_root.clone(),
            branch: order.branch.clone(),
            title: order.title.clone(),
            parent: asked_by.unwrap_or_else(|| EXTERNAL.to_string()),
            reviewer_key: reviewer_key.clone(),
            backend: backend.clone(),
            model: model.unwrap_or_default(),
            state: State::Running,
            auto: order.auto,
            may_send: order.may_send,
            auto_sent: previous.is_some_and(|r| r.auto_sent),
            notify: order.notify,
            started_at: review::unix_now(),
            author_path: order.worktree.clone(),
            ..Default::default()
        };
        review::set_preparing(&id, true);
        review::put(record);
        let _ = reply.send(Ok(outcome(&reviewer_key, &backend, "running", "", Some(HINT_REVIEW), Duration::ZERO, Vec::new())));
        let copy = CopyRequest { repo_root: order.repo_root.clone(), branch: order.branch.clone(), base: order.base.clone(), worktree: order.worktree.clone() };
        let noted = id.clone();
        let scan = cx.background_executor().spawn(async move {
            // En disco antes que la copia: el otro Atic no la toma por abandonada.
            review::flush(&noted);
            let canonical = crate::code::worktrees::canonical(&copy.repo_root).ok();
            let task = review::task_of(&copy.repo_root, &copy.branch);
            (review::prepare(&copy, &dir), task, canonical)
        });
        cx.spawn(async move |this, cx| {
            let (prepared, task, canonical) = scan.await;
            let _ = this.update(cx, |view, cx| view.launch_reviewer(&id, order, prepared, task, canonical, cx));
        })
        .detach();
        cx.notify();
    }

    /// La copia está lista: se abre al revisor en ella y se le manda el encargo.
    fn launch_reviewer(&mut self, id: &str, order: Order, prepared: Result<Prepared, String>, task: Option<String>, canonical: Option<PathBuf>, cx: &mut Context<Self>) {
        review::set_preparing(id, false);
        let Some(mut record) = review::get(id).filter(|r| r.state == State::Running) else {
            if let Ok(prepared) = prepared {
                cx.background_executor().spawn(async move { review::remove_copy(&prepared.dir) }).detach();
            }
            return;
        };
        if let Some(canonical) = canonical {
            record.repo_canonical = canonical;
        }
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(reason) => {
                self.fail_review(record, reason, cx);
                return;
            }
        };
        record.head = prepared.head.clone();
        record.base = prepared.base.clone();
        record.copy_snapshot = prepared.copy_snapshot.clone();
        record.author_snapshot = prepared.author_snapshot.clone();
        review::set_head(&record.repo_root, &record.branch, Some(prepared.head.clone()));
        let author = order.session.as_deref().and_then(|key| self.chats.iter().find(|c| c.key == key)).and_then(|c| c.delegation.as_ref()).and_then(|d| d.last.as_ref());
        let said = author.and_then(|last| last.get("text")).and_then(Value::as_str).filter(|t| !t.trim().is_empty());
        // La compuerta de comprobaciones deja su resultado en el del turno, si corrió.
        // Va su resumen, sin la cola de la salida: el objeto entero inflaría el encargo.
        let checks = author.and_then(|last| last.get("checks")).map(|checks| checks["summary"].as_str().or_else(|| checks.as_str()).map_or_else(|| checks.to_string(), str::to_string));
        let claim = match said {
            Some(said) => format!("{said}\n\nCommits:\n{}", prepared.commits),
            None => format!("Commits:\n{}", prepared.commits),
        };
        let text = review::brief(&review::Brief {
            task: task.as_deref(),
            branch: &record.branch,
            base: &record.base,
            head: &record.head,
            dir: &prepared.dir,
            checks: checks.as_deref(),
            claim: Some(&claim),
        });
        let parent = self.chats.iter().any(|c| c.key == record.parent).then(|| record.parent.clone());
        let caller = parent.map_or(Caller::External, Caller::Session);
        let mut request = review_request(&record.backend, order.model.clone(), order.effort.clone(), &order.title, text.clone());
        if matches!(caller, Caller::External) {
            // Sin conversación que delegue, el espacio sale del repo.
            request.cwd = Some(order.repo_root.display().to_string());
        }
        let key = record.reviewer_key.clone();
        let queued = match self.create_child_with(&request, &caller, true, Some(key.clone()), None) {
            Ok((_, queued, note)) => {
                if let Some(note) = note {
                    tracing::debug!(%note, "atic code: nota al abrir un revisor");
                }
                queued
            }
            Err(fault) => {
                cx.background_executor().spawn(async move { review::remove_copy(&prepared.dir) }).detach();
                self.fail_review(record, fault.message, cx);
                return;
            }
        };
        if let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) {
            chat.cwd = prepared.dir.clone();
            if let Some(cli) = chat.acp {
                cap_acp_config(&mut chat.acp_cfg, cli, "plan", false);
                // Sin la lista de modos todavía, Antigravity se quedaba con el suyo.
                if cli == "agy" && chat.acp_cfg.mode.is_none() && chat.acp_cfg.mode_config.is_none() {
                    chat.acp_cfg.mode = Some("plan".into());
                }
            }
        }
        record.parent = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map_or(record.parent, |d| d.parent.clone());
        tracing::info!(reviewer = %key, branch = %record.branch, backend = %record.backend, auto = record.auto, "atic code: revisión independiente");
        review::put(record);
        if queued {
            self.queued_children.push((key, text));
        } else {
            self.start_child_turn(&key, text, cx);
        }
        cx.notify();
    }

    /// La revisión no llegó a hacerse.
    fn fail_review(&mut self, mut record: Review, reason: String, cx: &mut Context<Self>) {
        record.state = State::Failed;
        record.note = reason.clone();
        record.finished_at = review::unix_now();
        review::put(record.clone());
        if record.notify {
            self.tell_parent(&record, cx);
        }
        self.show_toast(tf("pill.code.review.notStarted", &[("reason", &reason)]), cx);
        cx.notify();
    }

    fn tell_parent(&mut self, record: &Review, cx: &mut Context<Self>) {
        let status = if record.state == State::Failed { "failed" } else { "done" };
        let elapsed = Duration::from_secs(record.finished_at.saturating_sub(record.started_at));
        let message = wake_message(
            &record.reviewer_key,
            &tf("pill.code.review.chatTitle", &[("title", &record.title)]),
            &record.backend,
            Some("review"),
            status,
            elapsed,
            &clip_reply(&review::verdict_message(record)),
        );
        let parent = record.parent.clone();
        self.wake_parent(&parent, message, cx);
    }

    /// Terminó el turno de `key`: si es un revisor, se lee su veredicto, se comprueba que
    /// nada cambió y se borra su copia. `false` si no es un revisor.
    pub(super) fn review_finished(&mut self, key: &str, ended: Ended, error: Option<&str>, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.chats.iter_mut().find(|c| c.key == key) else {
            return false;
        };
        let Some(id) = review::review_of_cwd(&chat.cwd) else {
            return false;
        };
        unwatch(key, None);
        let report: String = chat.last_reply().chars().take(REPORT_KEPT).collect();
        let dir = review::copy_dir(&id).unwrap_or_else(|| chat.cwd.clone());
        let mut waiters = Vec::new();
        if let Some(delegation) = chat.delegation.as_mut() {
            delegation.wake = false;
            waiters = std::mem::take(&mut delegation.waiters);
        }
        // ¿El autor trabajó mientras se revisaba? Entonces que su rama cambie es normal.
        let author_turns: Vec<(PathBuf, String, bool, u64)> = self
            .chats
            .iter()
            .filter_map(|c| {
                let delegation = c.delegation.as_ref()?;
                let work = delegation.worktree.as_ref()?;
                Some((work.repo_root.clone(), work.branch.clone(), c.busy, delegation.started.elapsed().as_secs()))
            })
            .collect();
        let failure = match ended {
            Ended::Done => None,
            Ended::Cancelled => Some("La cortaron antes de terminar.".to_string()),
            Ended::Failed => Some(format!("El agente revisor falló. {}", error.unwrap_or_default()).trim().to_string()),
        };
        let job = cx.background_executor().spawn(async move {
            // Puede que la haya pedido el otro Atic (comparten el agente).
            review::refresh();
            let record = review::get(&id);
            let record = record.filter(|r| r.state == State::Running).map(|mut record| {
                let age = review::unix_now().saturating_sub(record.started_at);
                let author_worked = author_turns.iter().any(|(repo, branch, busy, since)| record.is_for(repo, branch) && (*busy || *since < age));
                let copy_changed = dir.is_dir() && review::folder_snapshot(&dir) != record.copy_snapshot;
                let author_changed = !author_worked && review::author_snapshot(&record.repo_root, &record.branch, record.author_path.as_deref()) != record.author_snapshot;
                (record.state, record.note) = if let Some(failure) = failure {
                    (State::Failed, failure)
                } else if copy_changed {
                    (State::Inconclusive, "El revisor cambió archivos de su copia: su veredicto no vale.".into())
                } else if author_changed {
                    (State::Inconclusive, "La rama o la carpeta del autor cambiaron durante la revisión sin que el autor trabajara: míralo a mano.".into())
                } else if report.trim().is_empty() {
                    (State::Inconclusive, "El revisor no respondió.".into())
                } else {
                    (State::from(review::parse_verdict(&report)), String::new())
                };
                record.findings = if record.state == State::Changes { review::count_findings(&report) } else { 0 };
                record.report = report;
                record.finished_at = review::unix_now();
                (record, author_worked)
            });
            review::remove_copy(&dir);
            record
        });
        let key = key.to_string();
        cx.spawn(async move |this, cx| {
            let done = job.await;
            let _ = this.update(cx, |view, cx| view.close_review(&key, done, waiters, cx));
        })
        .detach();
        true
    }

    fn close_review(&mut self, key: &str, done: Option<(Review, bool)>, waiters: Vec<(u64, mpsc::Sender<HubReply>)>, cx: &mut Context<Self>) {
        let mut delivered = false;
        if let Some((record, _)) = &done {
            review::put(record.clone());
            let result = review::outcome_json(record);
            for (_, waiter) in waiters {
                delivered |= waiter.send(Ok(result.clone())).is_ok();
            }
            if let Some(delegation) = self.chats.iter_mut().find(|c| c.key == key).and_then(|c| c.delegation.as_mut()) {
                delegation.last = Some(result);
            }
        }
        // Ya entregó y su carpeta no está: se cierra su proceso.
        if self.chats.iter().any(|c| c.key == key && c.live) {
            self.retire(key, cx);
        }
        self.sync_tag(key);
        self.start_queued(cx);
        if let Some((record, author_worked)) = done {
            if record.notify && !delivered {
                self.tell_parent(&record, cx);
            }
            if record.auto && record.may_send && record.state == State::Changes && !author_worked {
                self.send_review_to_author(&record.id, cx);
            }
            // La fusión automática pudo quedar esperando a que el revisor terminara.
            self.resume_auto_integration(&record.parent, cx);
        }
        cx.notify();
    }

    /// «Mandar al autor»: los hallazgos van como otro turno al mismo subagente.
    pub(in crate::code) fn send_review_to_author(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(mut record) = review::get(id).filter(|r| r.state == State::Changes && !r.sent) else {
            return;
        };
        let author = self.review_author(&record.repo_root, &record.branch).and_then(|chat| {
            let delegation = chat.delegation.as_ref()?;
            let caller = if delegation.external { Caller::External } else { Caller::Session(delegation.parent.clone()) };
            Some((chat.key.clone(), caller))
        });
        let Some((session, caller)) = author else {
            self.show_toast(tr("pill.code.review.noAuthor"), cx);
            return;
        };
        let text = review::findings_message(agent_label(&record.backend), &record.report);
        let (reply, answer) = mpsc::channel();
        self.hub_prompt(json!({ "session": session, "text": text }), &caller, reply, cx);
        if let Ok(Err(fault)) = answer.try_recv() {
            self.show_toast(tf("pill.code.review.notSent", &[("reason", &fault.message)]), cx);
            return;
        }
        record.sent = true;
        record.auto_sent |= record.auto;
        review::put(record);
        self.show_toast(tr("pill.code.review.sentToast"), cx);
        cx.notify();
    }

    /// La revisión automática de un subagente que terminó, según «Revisión automática». Es el
    /// único punto de entrada: hoy corre tras el commit de seguridad y, con la compuerta de
    /// comprobaciones, va al final de ellas.
    pub(in crate::code) fn review_after_checks(&mut self, key: &str, cx: &mut Context<Self>) {
        let setting = self.configs.auto_review;
        if setting == review::AutoReview::Never {
            return;
        }
        let reviews_itself = self.chats.iter().any(|c| c.key == key && c.delegation.as_ref().is_some_and(|d| role_name(d.role.as_deref()) == Some("revisión")));
        let Some(mut order) = self.order_for_child(key).filter(|_| !reviews_itself) else {
            return;
        };
        let (repo, branch, base) = (order.repo_root.clone(), order.branch.clone(), order.base.clone());
        let Some(parent) = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).map(|d| d.parent.clone()) else {
            return;
        };
        // Mientras se decide, la fusión automática espera.
        review::set_deciding(key, true);
        let scan = cx.background_executor().spawn(async move {
            review::load();
            let changed = review::changed_files(&repo, &base, &branch);
            (changed, review::latest(&repo, &branch))
        });
        let key = key.to_string();
        cx.spawn(async move |this, cx| {
            let (changed, previous) = scan.await;
            let _ = this.update(cx, |view, cx| {
                let decided = changed.ok().filter(|(_, files)| !files.is_empty()).and_then(|(head, files)| {
                    review::auto_decision(setting, review::is_large(&files), previous.as_ref(), &head)
                });
                if let Some(may_send) = decided {
                    order.auto = true;
                    order.may_send = may_send;
                    order.notify = true;
                    view.start_review_quietly(order, cx);
                }
                // Recién ahora: si partió, la revisión queda anotada y frena ella.
                review::set_deciding(&key, false);
                view.resume_auto_integration(&parent, cx);
            });
        })
        .detach();
    }

    /// Vuelve a intentar la fusión automática de `parent`, si algún hijo suyo la pidió.
    fn resume_auto_integration(&mut self, parent: &str, cx: &mut Context<Self>) {
        let wanted = self
            .chats
            .iter()
            .any(|c| c.delegation.as_ref().is_some_and(|d| d.parent == parent && d.worktree.as_ref().is_some_and(|w| w.integrate == Integrate::Auto)));
        if wanted {
            self.maybe_auto_integrate(parent, cx);
        }
    }

    /// ¿La fusión automática de `parent` tiene que esperar a un revisor?
    pub(super) fn review_holds_integration(&self, parent: &str) -> bool {
        let merged = crate::code::integrate::foto(parent).map(|foto| foto.fusionados).unwrap_or_default();
        self.chats.iter().filter(|c| c.delegation.as_ref().is_some_and(|d| d.parent == parent)).any(|chat| {
            let Some(work) = chat.delegation.as_ref().and_then(|d| d.worktree.as_ref()) else {
                return false;
            };
            if review::is_deciding(&chat.key) {
                return true;
            }
            if merged.contains(&chat.key) || crate::code::integrate::is_discarded(parent, &chat.key) {
                return false;
            }
            // Esperando que la persona permita el modelo del revisor.
            waiting_orders().values().any(|order| order.branch == work.branch && order.repo_root == work.repo_root)
                || review::latest(&work.repo_root, &work.branch).is_some_and(|record| review::holds_integration(&record, self.review_alive(&record)))
        })
    }

    /// Lo que `atic_integrate` avisa de las ramas que el revisor no aprobó.
    pub(super) fn review_warnings(&self, sessions: &[String]) -> Vec<String> {
        sessions
            .iter()
            .filter_map(|key| {
                let work = self.chats.iter().find(|c| &c.key == key)?.delegation.as_ref()?.worktree.as_ref()?;
                let record = review::latest(&work.repo_root, &work.branch)?;
                let what = match record.state {
                    State::Changes => "el revisor pidió cambios",
                    State::Running if self.review_alive(&record) => "su revisión no ha terminado",
                    _ => return None,
                };
                Some(format!("«{}»: {what}", work.branch))
            })
            .collect()
    }

    /// Un revisor no tiene a quién pedirle permiso: lo que pida se rechaza al tiro. `true`
    /// si `key` es un revisor.
    pub(in crate::code) fn deny_review_permissions(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.chats.iter().find(|c| c.key == key && review::review_of_cwd(&c.cwd).is_some()) else {
            return false;
        };
        let pending: Vec<String> = chat.permissions.iter().map(|p| p.request_id.clone()).collect();
        for request in pending {
            self.reply_permission(key, &request, |_| json!({ "behavior": "deny", "message": DENY_REVIEWER }), cx);
        }
        true
    }

    /// Guarda lo que se le pide a un subagente con rama propia, para quien lo revise.
    pub(super) fn review_note_task(&self, key: &str, text: &str, cx: &mut Context<Self>) {
        let Some(work) = self.chats.iter().find(|c| c.key == key).and_then(|c| c.delegation.as_ref()).and_then(|d| d.worktree.as_ref()) else {
            return;
        };
        let (repo, branch, text) = (work.repo_root.clone(), work.branch.clone(), text.to_string());
        cx.background_executor().spawn(async move { review::note_task(&repo, &branch, &text) }).detach();
    }

    /// Al abrir Atic Code: lee el registro y, con las conversaciones ya retomadas, da por
    /// cortadas las revisiones que se quedaron sin revisor (no las de otro Atic abierto), y
    /// borra sus copias y los encargos viejos.
    pub(super) fn review_recover(&mut self, cx: &mut Context<Self>) {
        let load = cx.background_executor().spawn(async move {
            review::load();
            review::prune_tasks();
        });
        cx.spawn(async move |this, cx| {
            load.await;
            let _ = this.update(cx, |_, cx| cx.notify());
            cx.background_executor().timer(Duration::from_secs(30)).await;
            cx.background_executor().spawn(async move { review::refresh() }).await;
            let _ = this.update(cx, |view, cx| {
                let me = std::process::id();
                for mut record in review::running() {
                    let open = review::is_preparing(&record.id) || view.chats.iter().any(|c| review::review_of_cwd(&c.cwd).as_deref() == Some(record.id.as_str()));
                    match review::on_recover(&record, me, open, &delegation_log::alive) {
                        review::Recover::Leave => {}
                        review::Recover::Adopt => review::put(record),
                        review::Recover::Fail => {
                            record.state = State::Failed;
                            record.note = "Atic se cerró a mitad de la revisión.".into();
                            record.finished_at = review::unix_now();
                            review::put(record);
                        }
                    }
                }
                cx.background_executor()
                    .spawn(async move {
                        review::refresh();
                        review::remove_stale_copies();
                    })
                    .detach();
                cx.notify();
            });
        })
        .detach();
    }

    /// Trae lo que el otro Atic anotó: una revisión que termina allá se ve aquí.
    pub(in crate::code) fn review_refresh(&mut self, cx: &mut Context<Self>) {
        let read = cx.background_executor().spawn(async move { review::refresh() });
        cx.spawn(async move |this, cx| {
            if read.await {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    /// Pregunta en segundo plano la punta de una rama revisada, para saber si el veredicto
    /// quedó viejo.
    pub(in crate::code) fn review_head(&self, repo: &Path, branch: &str, cx: &mut Context<Self>) -> Option<String> {
        let (head, refresh) = review::known_head(repo, branch);
        if refresh {
            let (repo, branch) = (repo.to_path_buf(), branch.to_string());
            let before = head.clone();
            let scan = cx.background_executor().spawn(async move {
                let head = review::branch_head(&repo, &branch);
                review::set_head(&repo, &branch, head.clone());
                head
            });
            cx.spawn(async move |this, cx| {
                if scan.await != before {
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
        }
        head
    }

    /// Los permisos de los revisores: solo lectura, sea cual sea la configuración.
    pub(in crate::code) fn restrict_reviewer(&self, key: &str, params: &mut Value) {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let Some(record) = review::review_of_cwd(&chat.cwd).map(|id| review::get(&id)) else {
            return;
        };
        let keep: Vec<PathBuf> = record.into_iter().flat_map(|r| [Some(r.repo_root), r.author_path]).flatten().collect();
        restrict_params(params, chat.acp.is_some(), &keep);
    }
}

/// Deja los `params` de abrir una sesión en solo lectura: sin las herramientas de Atic ni
/// carpetas de más y, en Claude, sin herramientas que escriban, sin los ajustes del repo y con
/// el sandbox de Claude Code (donde el sistema lo tiene) negando escribir en `protected`.
pub(super) fn restrict_params(params: &mut Value, acp: bool, protected: &[PathBuf]) {
    let Some(map) = params.as_object_mut() else { return };
    // Ni herramientas de Atic o del navegador, ni reglas o carpetas de más.
    for name in ["mcpServers", "allowedTools", "additionalDirectories", "chrome"] {
        map.remove(name);
    }
    if acp {
        return;
    }
    const WRITERS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
    if map.get("permissionMode").and_then(Value::as_str) != Some("plan") {
        map.insert("permissionMode".into(), json!("default"));
    }
    map.insert("disallowedTools".into(), json!(WRITERS));
    // Solo los ajustes de la persona: los del repo revisado pueden permitir o ejecutar cosas.
    map.insert("settingSources".into(), json!(["user"]));
    let mut deny: Vec<&str> = WRITERS.to_vec();
    deny.extend(["Bash(git push:*)", "Bash(git commit:*)"]);
    map.insert(
        "settings".into(),
        json!({
            "permissions": { "deny": deny },
            "sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": false,
                "allowUnsandboxedCommands": false,
                "filesystem": { "denyWrite": protected },
            },
        }),
    );
    map.insert("codeMode".into(), json!("off"));
    map.insert("appendSystemPrompt".into(), json!(review::REVIEWER_SYSTEM));
    if let Some(flags) = map.get_mut("flags").and_then(Value::as_object_mut) {
        flags.remove("sandbox");
        flags.remove("ultracode");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_revisor_se_abre_sin_con_que_escribir_ni_delegar() {
        let mut params = json!({
            "permissionMode": "bypassPermissions",
            "allowedTools": ["mcp__atic"],
            "mcpServers": { "atic": {} },
            "additionalDirectories": ["/otra"],
            "flags": { "sandbox": { "enabled": false }, "ultracode": true, "fast": true },
        });
        restrict_params(&mut params, false, &[PathBuf::from("/repo")]);
        assert_eq!(params["permissionMode"], "default");
        for gone in ["allowedTools", "mcpServers", "additionalDirectories"] {
            assert!(params.get(gone).is_none(), "{gone}");
        }
        assert!(params["disallowedTools"].as_array().unwrap().contains(&json!("Write")));
        assert_eq!(params["settingSources"], json!(["user"]));
        assert_eq!(params["settings"]["sandbox"]["filesystem"]["denyWrite"], json!(["/repo"]));
        assert_eq!(params["flags"], json!({ "fast": true }));

        // En ACP manda el modo de solo lectura del agente; aquí solo se quitan las herramientas.
        let mut acp = json!({ "permissionMode": "plan", "mcpServers": {} });
        restrict_params(&mut acp, true, &[]);
        assert_eq!(acp, json!({ "permissionMode": "plan" }));
    }
}
