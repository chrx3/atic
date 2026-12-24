//! Saber si alcanza la cuota antes de lanzar subagentes: mide lo que gasta cada hijo, lo
//! muestra en el panel Subagentes y a los agentes, pregunta antes de lanzar si va a faltar (o si
//! la tanda pasó su tope) y guarda lo que quedó esperando que la cuota se renueve.
//!
//! Las cuentas (estimar, repartir, decidir) están en `child_spend.rs`. Aquí no se lee disco ni
//! red en el hilo de la interfaz, y la cuota se consulta a lo más al empezar y al terminar un
//! hijo, o cuando la que hay está vieja.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use chrono::TimeZone;
use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use gpui_m3::{Button, ButtonSize, Segment, SegmentedButtons};
use serde_json::{json, Value};

use super::chat::{Chat, Item, Permission};
use super::child_spend::{self as spend, History, Rise, Sample, Shortage};
use super::delegate::{self, agent_label, backend_of, Ended};
use super::hub::{Caller, HubFault, HubReply};
use super::permissions::{action, shell, Weight};
use super::provider_error::ProviderFailure;
use super::quota_store::{self as store, Waiting};
use super::{CodeView, SessionInfo};
use crate::i18n::{t as tr, tf};
use crate::quota::AgentQuota;

/// La tarjeta con que Atic pregunta antes de lanzar. Solo la contesta la persona.
pub const QUOTA_TOOL: &str = "AticDelegateQuota";
const QUOTA_PREFIX: &str = "atic-quota-";
/// Una lectura más vieja que esto se vuelve a pedir antes de decidir.
const STALE: Duration = Duration::from_secs(5 * 60);
/// Para medir: con una lectura de hace menos que esto no se pide otra.
const MIN_GAP: Duration = Duration::from_secs(20);
/// Cuánto se espera a un proveedor antes de seguir con lo que haya.
const READ_DEADLINE: Duration = Duration::from_secs(8);
/// Lo que se espera al contestar `atic_list_agents` (`atic-mcp` corta a los 2 s).
const LIST_DEADLINE: Duration = Duration::from_millis(1200);
/// Un hijo aceptado cuya carpeta aún se prepara cuenta como trabajando hasta esto.
const RESERVATION: Duration = Duration::from_secs(2 * 60);
/// Una medición que no cierra en este rato se bota.
const GROUP_MAX: Duration = Duration::from_secs(3 * 60 * 60);
/// Las opciones del tope por tanda (0: sin tope).
const BATCH_LIMITS: [usize; 4] = [0, 3, 6, 10];

/// El proveedor (id de la cuota) y la cuenta.
type Key = (String, String);
type Continue = Box<dyn FnOnce(&mut CodeView, &mut Context<CodeView>)>;

/// El hijo que se quiere lanzar, ya resuelto (`delegate::quota_target`).
pub struct Target {
    pub parent: String,
    pub root: String,
    pub backend: &'static str,
    pub account: Option<String>,
    pub model: String,
}

impl Target {
    fn key(&self) -> Key {
        (spend::provider_of(self.backend).to_string(), spend::account_key(self.account.as_deref()))
    }
}

#[derive(Default)]
pub struct State {
    history: History,
    readings: HashMap<Key, (Option<AgentQuota>, Instant)>,
    /// Lecturas en curso: su número y lo que sigue cuando lleguen.
    reading: HashMap<Key, (u64, Vec<Continue>)>,
    groups: HashMap<Key, Group>,
    reservations: Vec<Reservation>,
    batches: HashMap<String, Batch>,
    asks: HashMap<String, Ask>,
    waiting: Vec<Waiting>,
    next_id: u64,
    /// La persona aceptó este lanzamiento: la próxima pasada por la compuerta no pregunta.
    approved: bool,
    /// Ya se intentó leer la cuota para este pedido.
    no_refresh: bool,
    /// Esta vista de Atic Code ante los demás Atic abiertos (`None`: sin carpeta de datos).
    run: Option<Arc<store::Run>>,
    /// Los que ya partieron o se cancelaron aquí: el archivo puede ir atrasado.
    taken: HashSet<String>,
}

struct Reservation {
    parent: String,
    key: Key,
    model: String,
    at: Instant,
}

/// Lo que lanzó un padre desde el último mensaje de la persona.
#[derive(Default)]
struct Batch {
    mark: (usize, u64),
    launched: usize,
    allowed: bool,
}

#[derive(Debug, PartialEq)]
enum Reason {
    Batch { launched: usize, limit: usize },
    Short(Shortage),
}

enum Verdict {
    Go,
    Read(Key),
    Ask(Reason),
}

struct Ask {
    body: Value,
    caller: Caller,
    parent: String,
    key: Key,
    wait_until: Option<i64>,
    task: String,
}

/// Los turnos que trabajaron a la vez en una cuenta: la subida de la cuota es de todos.
struct Group {
    opened: Instant,
    opened_ms: i64,
    before: Option<AgentQuota>,
    members: Vec<Member>,
}

struct Member {
    key: String,
    done: bool,
    weight: Option<f64>,
    tokens: Option<u64>,
    /// `None`: una conversación que no es un subagente (gasta, pero no se anota).
    child: Option<Measured>,
}

struct Measured {
    asked: String,
    model: String,
    role: Option<String>,
    started: Instant,
    duration: Duration,
    ok: bool,
    /// El padre, si está detenido esperando este resultado (no gasta mientras tanto).
    blocks: Option<String>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn chat_key(chat: &Chat) -> Key {
    (chat.acp.unwrap_or("claude").to_string(), spend::account_key(chat.account.as_deref()))
}

/// El modelo con que se abrió una conversación (vacío: el que traiga el agente).
fn asked_model(chat: &Chat) -> String {
    let model = match chat.acp {
        None => chat.want_model.clone(),
        Some(_) => chat.acp_cfg.options.iter().find(|o| o.category == "model").map(|o| o.current.clone()),
    };
    spend::model_key(chat.acp.unwrap_or("claude"), &model.unwrap_or_default())
}

/// Cuántos mensajes escribió la persona y cómo era el último. Los avisos de los subagentes
/// entran como mensajes y no cuentan.
fn user_mark(items: &[Item]) -> (usize, u64) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut count = 0;
    for item in items {
        if let Item::User { text, .. } = item {
            if !text.contains("<atic-subagent>") {
                count += 1;
                text.hash(&mut hasher);
            }
        }
    }
    (count, hasher.finish())
}

/// Las muestras de una medición cerrada: cuánto subió cada ventana, repartido entre quienes
/// trabajaron a la vez. Vacío si no se puede saber de quién fue.
fn samples_from(account: &Key, group: Group, after: &AgentQuota, now_ms: i64) -> Vec<Sample> {
    let Some(before) = group.before.as_ref() else {
        return Vec::new();
    };
    let (Some(from), Some(to)) = (before.fetched_at, after.fetched_at) else {
        return Vec::new();
    };
    // Sin un dato nuevo, o partiendo de uno muy viejo, la resta no dice nada.
    if to <= from || from < group.opened_ms - 30 * 60_000 || before.error.is_some() || after.error.is_some() {
        return Vec::new();
    }
    let rise = spend::rise_between(&before.windows, &after.windows, now_ms);
    // Un padre detenido esperando el resultado no gastó.
    let blocked: HashSet<String> = group.members.iter().filter_map(|m| m.child.as_ref()?.blocks.clone()).collect();
    let members: Vec<Member> = group.members.into_iter().filter(|m| m.child.is_some() || m.done || !blocked.contains(&m.key)).collect();
    // Alguien que sigue trabajando todavía no dice cuánto lleva.
    let weights: Vec<Option<f64>> = members.iter().map(|m| m.weight.filter(|_| m.done)).collect();
    let Some(shares) = spend::shares(&weights).filter(|_| !rise.is_empty()) else {
        return Vec::new();
    };
    let shared = members.len() > 1;
    members
        .into_iter()
        .zip(shares)
        .filter_map(|(member, share)| {
            let child = member.child.filter(|c| c.ok)?;
            Some(Sample {
                // Se la pone quien la anota.
                id: String::new(),
                at_ms: now_ms,
                provider: account.0.clone(),
                account: account.1.clone(),
                rise: rise.iter().filter(|(kind, _)| spend::window_applies(&account.0, kind, &child.model)).map(|(kind, v)| (kind.clone(), v * share)).collect(),
                asked: child.asked,
                model: child.model,
                role: child.role,
                duration_s: child.duration.as_secs(),
                tokens: member.tokens,
                shared,
            })
        })
        .collect()
}

// --- Textos -------------------------------------------------------------------------------

fn percent(value: f64) -> String {
    if value > 0. && value < 1. {
        "<1".to_string()
    } else {
        format!("{value:.0}")
    }
}

/// La hora local; con la fecha si no es hoy.
fn clock(ms: i64) -> String {
    let Some(at) = chrono::Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let format = if at.date_naive() == chrono::Local::now().date_naive() { "%H:%M" } else { "%d-%m %H:%M" };
    at.format(format).to_string()
}

fn renews(resets_at: Option<i64>) -> String {
    match resets_at {
        Some(at) => tf("pill.code.quota.renews", &[("time", &crate::usage::span(at - now_ms())), ("clock", &clock(at))]),
        None => String::new(),
    }
}

/// El título de la tarjeta, desde su `input`.
pub(super) fn card_title(input: &Value) -> String {
    let text = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    if text("reason") == "batch" {
        let launched = input.get("launched").and_then(Value::as_u64).unwrap_or(0);
        return tf("pill.code.quota.titleBatch", &[("n", &launched)]);
    }
    tf("pill.code.quota.titleShort", &[("left", &text("left")), ("typical", &text("typical"))])
}

/// Lo que se le contesta al agente cuando su subagente queda esperando a la persona.
fn awaiting_text(reason: &Reason) -> String {
    let why = match reason {
        Reason::Batch { limit, .. } => format!("Ya lanzaste los {limit} subagentes del tope por tanda del usuario"),
        Reason::Short(short) => format!(
            "La cuota va a quedar corta: queda {} % en la ventana «{}» y cada subagente suele gastar {} %",
            percent(short.left),
            crate::usage::window_label(&short.kind, short.minutes),
            percent(short.typical)
        ),
    };
    format!("{why}: Atic le preguntó al usuario. Si lo lanza, o elige esperar a que se renueve la cuota, el subagente arranca solo y su resultado te llega como mensaje; si no, te avisa. Termina tu turno y no lo vuelvas a pedir ni lances otros en su lugar.")
}

impl CodeView {
    /// Carga lo medido y lo que esperaba, y revisa cada tanto si ya se renovó la cuota.
    pub(super) fn quota_start(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = crate::paths::data_dir() else {
            return;
        };
        let run = Arc::new(store::Run::new(dir, format!("{:x}-{}", now_ms(), std::process::id())));
        self.quota.run = Some(run.clone());
        let first = run.clone();
        let load = cx.background_executor().spawn(async move { (store::load_history(first.dir()), store::mine(&first)) });
        cx.spawn(async move |this, cx| {
            let (history, waiting) = load.await;
            let loaded = this.update(cx, |view, cx| {
                view.quota.history.merge(&history);
                view.quota_sync(waiting, cx);
                cx.notify();
            });
            if loaded.is_err() {
                return;
            }
            loop {
                // El primer vistazo espera a que vuelvan las conversaciones retomadas.
                cx.background_executor().timer(Duration::from_secs(45)).await;
                // Otro Atic pudo cerrarse y dejar lanzamientos sin dueño.
                let run = run.clone();
                let waiting = cx.background_executor().spawn(async move { store::mine(&run) }).await;
                let seen = this.update(cx, |view, cx| {
                    view.quota_sync(waiting, cx);
                    view.quota_launch_due(cx);
                });
                if seen.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Suma lo del archivo que todavía no estaba a la vista.
    fn quota_sync(&mut self, waiting: Vec<Waiting>, cx: &mut Context<Self>) {
        for entry in waiting {
            if !self.quota.taken.contains(&entry.id) && !self.quota.waiting.iter().any(|w| w.id == entry.id) {
                self.quota.waiting.push(entry);
                cx.notify();
            }
        }
    }

    fn quota_put(&self, entry: Waiting, cx: &mut Context<Self>) {
        let Some(run) = self.quota.run.clone() else {
            return;
        };
        cx.background_executor().spawn(async move { store::put(&run, entry) }).detach();
    }

    // --- Leer la cuota ---------------------------------------------------------------------

    /// La lectura más nueva que haya de una cuenta: la propia o la del resto de Atic.
    fn quota_latest(&self, key: &Key) -> Option<AgentQuota> {
        let own = self.quota.readings.get(key).and_then(|(quota, _)| quota.clone());
        let shared = crate::quota::cached_overview()
            .into_iter()
            .flat_map(|overview| overview.agents)
            .find(|q| q.agent == key.0 && spend::account_key(q.account.as_deref()) == key.1);
        [own, shared].into_iter().flatten().max_by_key(|q| q.fetched_at)
    }

    /// Sigue con `then` cuando haya una lectura de `key` posterior a `not_before` (o cuando el
    /// proveedor se demore demasiado). La cuota se pide en segundo plano, una vez por cuenta.
    fn quota_read(&mut self, key: Key, not_before: Option<Instant>, then: Continue, cx: &mut Context<Self>) {
        if cfg!(test) || self.quota.readings.get(&key).is_some_and(|(_, at)| not_before.is_some_and(|from| *at >= from)) {
            then(self, cx);
            return;
        }
        if let Some((_, queue)) = self.quota.reading.get_mut(&key) {
            queue.push(then);
            return;
        }
        self.quota.next_id += 1;
        let turn = self.quota.next_id;
        self.quota.reading.insert(key.clone(), (turn, vec![then]));
        let asked = key.clone();
        let fetch = cx.background_executor().spawn(async move { crate::quota::fetch_one(&asked.0, &asked.1) });
        let done = key.clone();
        cx.spawn(async move |this, cx| {
            let quota = fetch.await;
            let _ = this.update(cx, |view, cx| {
                view.quota.readings.insert(done.clone(), (quota, Instant::now()));
                view.quota_drain(&done, cx);
            });
        })
        .detach();
        let deadline = cx.background_executor().timer(READ_DEADLINE);
        cx.spawn(async move |this, cx| {
            deadline.await;
            let _ = this.update(cx, |view, cx| {
                // Solo si sigue pendiente esta lectura, no una posterior.
                if view.quota.reading.get(&key).is_some_and(|(pending, _)| *pending == turn) {
                    view.quota_drain(&key, cx);
                }
            });
        })
        .detach();
    }

    fn quota_drain(&mut self, key: &Key, cx: &mut Context<Self>) {
        for then in self.quota.reading.remove(key).map(|(_, queue)| queue).unwrap_or_default() {
            then(self, cx);
        }
        cx.notify();
    }

    // --- La compuerta ------------------------------------------------------------------------

    /// El último mensaje de la persona en la conversación raíz: al cambiar, empieza otra tanda.
    fn quota_mark(&self, root: &str) -> (usize, u64) {
        self.chats.iter().find(|c| c.key == root).map_or((0, 0), |chat| user_mark(&chat.items))
    }

    fn quota_batch(&mut self, parent: &str, root: &str) -> &mut Batch {
        let mark = self.quota_mark(root);
        let batch = self.quota.batches.entry(parent.to_string()).or_default();
        if batch.mark != mark {
            *batch = Batch { mark, ..Default::default() };
        }
        batch
    }

    /// Lo que suelen gastar los que ya trabajan (o van a partir) en la cuenta. `also` cuenta
    /// aunque su turno todavía no figure en curso.
    fn quota_in_flight(&self, key: &Key, also: Option<&str>) -> (Rise, usize) {
        let queued: HashSet<&str> = self.queued_children.iter().map(|(key, _)| key.as_str()).collect();
        let working = self.chats.iter().filter(|chat| {
            chat_key(chat) == *key
                && chat.delegation.as_ref().is_some_and(|d| chat.busy || d.held() || queued.contains(chat.key.as_str()) || also == Some(chat.key.as_str()))
        });
        let reserved = self.quota.reservations.iter().filter(|r| r.key == *key && r.at.elapsed() < RESERVATION).map(|r| r.model.clone());
        let models: Vec<String> = working.map(asked_model).chain(reserved).collect();
        let mut flying = Rise::new();
        for model in &models {
            for (kind, stat) in spend::estimate(&self.quota.history, &key.0, &key.1, Some(model)) {
                *flying.entry(kind).or_default() += stat.typical;
            }
        }
        (flying, models.len())
    }

    fn quota_verdict(&mut self, target: &Target) -> Verdict {
        let limit = self.configs.batch_limit;
        let batch = self.quota_batch(&target.parent, &target.root);
        if batch.allowed {
            return Verdict::Go;
        }
        if limit > 0 && batch.launched >= limit {
            return Verdict::Ask(Reason::Batch { launched: batch.launched, limit });
        }
        let key = target.key();
        let model = spend::model_key(&key.0, &target.model);
        let estimates = spend::estimate(&self.quota.history, &key.0, &key.1, Some(&model));
        if estimates.is_empty() || !spend::metered(&key.0, &model) {
            return Verdict::Go;
        }
        let latest = self.quota_latest(&key);
        let recent = latest.as_ref().and_then(|q| q.fetched_at).is_some_and(|at| now_ms() - at < STALE.as_millis() as i64)
            || self.quota.readings.get(&key).is_some_and(|(_, at)| at.elapsed() < STALE);
        if !recent && !self.quota.no_refresh && !cfg!(test) {
            return Verdict::Read(key);
        }
        let windows = latest.map(|q| q.windows).unwrap_or_default();
        let (flying, _) = self.quota_in_flight(&key, None);
        match spend::shortage(&key.0, &model, &windows, &estimates, &flying, now_ms()) {
            Some(short) => Verdict::Ask(Reason::Short(short)),
            None => Verdict::Go,
        }
    }

    /// Antes de crear un hijo pedido con `atic_delegate`. Devuelve `reply` si puede partir;
    /// `None` si se quedó con el pedido (se le preguntó a la persona, o se está leyendo la cuota
    /// y sigue solo).
    pub(super) fn quota_gate(&mut self, target: Option<Target>, caller: &Caller, body: &Value, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) -> Option<mpsc::Sender<HubReply>> {
        let approved = std::mem::take(&mut self.quota.approved);
        // Desde fuera no hay una conversación donde preguntar.
        let Some(target) = target else {
            return Some(reply);
        };
        let verdict = if approved { Verdict::Go } else { self.quota_verdict(&target) };
        match verdict {
            Verdict::Go => {
                self.quota_batch(&target.parent, &target.root).launched += 1;
                let key = target.key();
                let model = spend::model_key(&key.0, &target.model);
                self.quota.reservations.retain(|r| r.at.elapsed() < RESERVATION);
                self.quota.reservations.push(Reservation { parent: target.parent, key, model, at: Instant::now() });
                Some(reply)
            }
            Verdict::Read(key) => {
                let (body, caller) = (body.clone(), caller.clone());
                let resume: Continue = Box::new(move |view, cx| {
                    view.quota.no_refresh = true;
                    view.hub_delegate(body, &caller, reply, cx);
                    view.quota.no_refresh = false;
                });
                self.quota_read(key, None, resume, cx);
                None
            }
            Verdict::Ask(reason) => {
                self.quota_ask(reason, target, body.clone(), caller.clone(), reply, cx);
                None
            }
        }
    }

    /// `atic_spawn` no sabe dejar a un hijo esperando: si habría que preguntar, se dice.
    pub(super) fn quota_refuses_spawn(&mut self, target: Option<Target>) -> Result<(), HubFault> {
        let Some(target) = target else {
            return Ok(());
        };
        match self.quota_verdict(&target) {
            Verdict::Ask(_) => Err(HubFault::new("quota_short", "no alcanza la cuota o la tanda llegó a su tope: pídelo con atic_delegate, que le pregunta al usuario")),
            _ => {
                self.quota_batch(&target.parent, &target.root).launched += 1;
                Ok(())
            }
        }
    }

    /// Lo mismo para una revisión pedida por un agente: la persona puede pedirla desde Atic.
    pub(super) fn quota_refuses_review(&mut self, target: Option<Target>) -> Result<(), HubFault> {
        self.quota_refuses_spawn(target).map_err(|_| {
            HubFault::new("quota_short", "no alcanza la cuota o la tanda llegó a su tope: no revises por ahora y cuéntaselo al usuario, que puede pedir la revisión desde la tarjeta del subagente")
        })
    }

    fn quota_ask(&mut self, reason: Reason, target: Target, body: Value, caller: Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        self.quota.next_id += 1;
        let id = format!("{QUOTA_PREFIX}{}", self.quota.next_id);
        let key = target.key();
        let task = delegate::first_words(body.get("text").and_then(Value::as_str).unwrap_or_default());
        let mut input = json!({ "agent": agent_label(target.backend), "model": target.model, "encargo": task, "flying": self.quota_in_flight(&key, None).1 });
        let wait_until = match &reason {
            Reason::Batch { launched, limit } => {
                input["reason"] = json!("batch");
                input["launched"] = json!(launched);
                input["limit"] = json!(limit);
                None
            }
            Reason::Short(short) => {
                input["reason"] = json!("short");
                input["left"] = json!(percent(short.left));
                input["typical"] = json!(percent(short.typical));
                input["window"] = json!(crate::usage::window_label(&short.kind, short.minutes));
                input["resetsAt"] = json!(short.resets_at);
                short.wait_until
            }
        };
        input["waitUntil"] = json!(wait_until);
        let data = json!({
            "requestId": id,
            "toolName": QUOTA_TOOL,
            "description": card_title(&input),
            "input": input,
            // Enter no gasta.
            "defaultToNo": true,
        });
        let parent = target.parent;
        tracing::info!(parent = %parent, ?reason, "atic code: se le pregunta al usuario antes de lanzar un subagente");
        self.quota.asks.insert(id, Ask { body, caller, parent: parent.clone(), key, wait_until, task });
        self.incoming(super::sidecar::Incoming::Event { event: "permission".to_string(), key: Some(parent), data }, cx);
        let _ = reply.send(Err(HubFault::new("awaiting_user", awaiting_text(&reason))));
    }

    /// Quita las tarjetas de las preguntas que se contestaron junto con otra.
    fn quota_take(&mut self, wanted: impl Fn(&Ask) -> bool) -> Vec<Ask> {
        let mut ids: Vec<String> = self.quota.asks.iter().filter(|(_, ask)| wanted(ask)).map(|(id, _)| id.clone()).collect();
        ids.sort_by_key(|id| id.trim_start_matches(QUOTA_PREFIX).parse::<u64>().unwrap_or(0));
        ids.into_iter()
            .filter_map(|id| {
                let ask = self.quota.asks.remove(&id)?;
                if let Some(chat) = self.chats.iter_mut().find(|c| c.key == ask.parent) {
                    chat.permissions.retain(|p| p.request_id != id);
                }
                self.asks.remove(&id);
                Some(ask)
            })
            .collect()
    }

    /// La respuesta de la persona: «Lanzar igual» vale para el resto de la tanda, «Esperar»
    /// deja el lanzamiento anotado y «No lanzar» se lo dice a quien lo pidió.
    pub(super) fn answer_quota(&mut self, request_id: &str, result: &Value, cx: &mut Context<Self>) {
        let Some(ask) = self.quota.asks.remove(request_id) else {
            return;
        };
        if result.get("behavior").and_then(Value::as_str) != Some("allow") {
            let report = format!("El usuario decidió no lanzar el subagente «{}»: ese encargo no partió. Hazlo tú o espera a que te pida otra cosa; no lo vuelvas a delegar.", ask.task);
            self.quota_tell(&ask.parent, "Subagente sin lanzar", &report, cx);
            return;
        }
        if result.get("atic").and_then(Value::as_str) == Some("wait") && ask.wait_until.is_some() {
            let mut all = self.quota_take(|other| other.parent == ask.parent && other.key == ask.key && other.wait_until.is_some());
            all.insert(0, ask);
            for ask in all {
                self.quota_hold(ask, cx);
            }
            return;
        }
        let root = self.chats.iter().find(|c| c.key == ask.parent).map(|c| c.delegation.as_ref().map_or_else(|| c.key.clone(), |d| d.root.clone()));
        if let Some(root) = root {
            self.quota_batch(&ask.parent, &root).allowed = true;
        }
        let mut all = self.quota_take(|other| other.parent == ask.parent);
        all.insert(0, ask);
        for ask in all {
            self.quota_launch(ask.body, ask.caller, ask.parent, cx);
        }
    }

    fn quota_tell(&mut self, parent: &str, title: &str, report: &str, cx: &mut Context<Self>) {
        self.wake_parent(parent, delegate::atic_message(delegate::MODEL_LEAD, "cuota", title, report), cx);
    }

    /// Lanza lo que la persona aceptó. Nadie espera la respuesta: si no parte, se le dice a
    /// quien lo pidió.
    fn quota_launch(&mut self, mut body: Value, caller: Caller, parent: String, cx: &mut Context<Self>) {
        body["mode"] = json!("async");
        let (reply, answer) = mpsc::channel();
        self.quota.approved = true;
        self.hub_delegate(body, &caller, reply, cx);
        self.quota.approved = false;
        // Con worktree propio la respuesta llega después: se espera en un hilo aparte.
        let (done, answered) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let _ = done.send(answer.recv_timeout(Duration::from_secs(10 * 60)));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Err(fault))) = answered.await {
                if fault.code != "awaiting_user" {
                    let report = format!("El usuario aceptó lanzar el subagente, pero no partió: {}", fault.message);
                    let _ = this.update(cx, |view, cx| view.quota_tell(&parent, "Subagente sin partir", &report, cx));
                }
            }
        })
        .detach();
    }

    // --- Esperar a que se renueve -------------------------------------------------------------

    fn quota_hold(&mut self, ask: Ask, cx: &mut Context<Self>) {
        let (Some(until_ms), Some(chat)) = (ask.wait_until, self.chats.iter_mut().find(|c| c.key == ask.parent)) else {
            return;
        };
        self.quota.next_id += 1;
        let run = self.quota.run.as_ref().map(|run| run.id().to_string()).unwrap_or_default();
        let entry = Waiting {
            id: format!("{run}-{}", self.quota.next_id),
            body: ask.body,
            parent: chat.key.clone(),
            session: chat.listed_session().map(str::to_string),
            workspace: chat.workspace,
            agent: chat.acp.map(str::to_string),
            until_ms,
            task: ask.task,
            run,
            inherited: false,
            stuck: false,
        };
        chat.notice(tf("pill.code.quota.waitingNotice", &[("clock", &clock(until_ms))]), false);
        self.quota.waiting.push(entry.clone());
        self.quota_put(entry, cx);
        cx.notify();
    }

    fn quota_launch_due(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let due: Vec<String> = self.quota.waiting.iter().filter(|w| w.due(now)).map(|w| w.id.clone()).collect();
        for id in due {
            self.quota_start_waiting(&id, false, cx);
        }
    }

    /// Lo saca de la lista a la vista; el archivo lo cambia quien sigue.
    fn quota_take_waiting(&mut self, id: &str) -> Option<Waiting> {
        let at = self.quota.waiting.iter().position(|w| w.id == id)?;
        self.quota.taken.insert(id.to_string());
        Some(self.quota.waiting.remove(at))
    }

    /// «No lanzar» algo que esperaba.
    fn quota_cancel_waiting(&mut self, id: &str, cx: &mut Context<Self>) {
        if let (Some(entry), Some(run)) = (self.quota_take_waiting(id), self.quota.run.clone()) {
            cx.background_executor().spawn(async move { store::remove(&run, &entry.id) }).detach();
        }
        cx.notify();
    }

    /// Arranca algo que esperaba: solo porque se renovó la cuota o, con `manual`, porque la
    /// persona lo pidió.
    fn quota_start_waiting(&mut self, id: &str, manual: bool, cx: &mut Context<Self>) {
        let Some(entry) = self.quota_take_waiting(id) else {
            return;
        };
        cx.notify();
        let session = entry.session.as_deref();
        let open = self
            .chats
            .iter()
            .find(|c| session.is_some() && c.listed_session() == session)
            .or_else(|| self.chats.iter().find(|c| !entry.inherited && c.key == entry.parent))
            .map(|c| c.key.clone());
        if let Some(parent) = open {
            return self.quota_depart(entry, parent, cx);
        }
        // Tras reiniciar, la conversación se vuelve a abrir desde su sesión. Una que cerraste
        // sin reiniciar se reabre solo si lo pides.
        let Some(session_id) = entry.session.clone().filter(|_| entry.inherited || manual) else {
            return self.quota_no_parent(entry, manual, cx);
        };
        let agent = entry.agent.as_deref().and_then(super::acp::agent).map(|a| a.cli);
        let info = SessionInfo { session_id: session_id.clone(), title: tr("pill.code.chat.newTitle").to_string(), modified: None, branch: None, agent };
        let (workspace, reopened) = (entry.workspace, entry.clone());
        let after: Box<dyn FnOnce(&mut Self, &mut Context<Self>)> = Box::new(move |view, cx| view.quota_reopened(reopened, &session_id, manual, cx));
        if self.attach_session(workspace, info, Some(after), cx).is_none() {
            self.quota_no_parent(entry, manual, cx);
        }
    }

    /// Ya se leyó (o no) la conversación que se volvió a abrir.
    fn quota_reopened(&mut self, entry: Waiting, session_id: &str, manual: bool, cx: &mut Context<Self>) {
        let found = self.chats.iter().find(|c| c.listed_session() == Some(session_id));
        let Some((key, read)) = found.map(|c| (c.key.clone(), c.items.iter().any(|item| matches!(item, Item::User { .. })))) else {
            return self.quota_no_parent(entry, manual, cx);
        };
        if read {
            return self.quota_depart(entry, key, cx);
        }
        // Sin historia no es una conversación a la que volver: no se deja la pestaña vacía.
        let used = self.active.as_deref() == Some(key.as_str()) || self.panes.pane_of(key.clone()).is_some();
        if !used && !self.chats.iter().any(|c| c.delegation.as_ref().is_some_and(|d| d.parent == key)) {
            self.chats.retain(|c| c.key != key);
        }
        self.quota_no_parent(entry, manual, cx);
    }

    /// No hay conversación a la que volver. Si la persona lo pidió, parte en la que tiene
    /// abierta (del mismo proyecto); si no se puede, queda guardado y a la vista.
    fn quota_no_parent(&mut self, mut entry: Waiting, manual: bool, cx: &mut Context<Self>) {
        let here = self.active_chat().filter(|c| manual && c.delegation.is_none() && c.workspace == entry.workspace);
        if let Some((parent, title, cli)) = here.map(|c| (c.key.clone(), c.title.clone(), c.acp)) {
            // Colgar de otra conversación no le cambia el agente.
            let own = entry.agent.as_deref().and_then(super::acp::agent).map(|a| a.cli);
            if own != cli && entry.body.get("backend").and_then(Value::as_str).is_none_or(str::is_empty) {
                entry.body["backend"] = json!(backend_of(own));
            }
            self.show_toast(tf("pill.code.quota.startedElsewhere", &[("title", &title)]), cx);
            return self.quota_depart(entry, parent, cx);
        }
        entry.stuck = true;
        self.quota.taken.remove(&entry.id);
        self.quota.waiting.push(entry.clone());
        self.quota_put(entry, cx);
        self.show_toast(tr(if manual { "pill.code.quota.stuckManual" } else { "pill.code.quota.stuckToast" }), cx);
        cx.notify();
    }

    /// Ya hay dónde colgarlo: se saca del archivo y solo entonces parte.
    fn quota_depart(&mut self, entry: Waiting, parent: String, cx: &mut Context<Self>) {
        let run = self.quota.run.clone();
        let id = entry.id.clone();
        let removed = cx.background_executor().spawn(async move { run.is_none_or(|run| store::remove(&run, &id)) });
        cx.spawn(async move |this, cx| {
            if removed.await {
                let _ = this.update(cx, |view, cx| view.quota_launch(entry.body, Caller::Session(parent.clone()), parent, cx));
            }
        })
        .detach();
    }

    // --- Medir ---------------------------------------------------------------------------------

    /// Empezó un turno de un hijo: se apunta con quién comparte la cuenta y cuánto quedaba.
    pub(super) fn quota_turn_started(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let Some(delegation) = chat.delegation.as_ref() else {
            return;
        };
        let account = chat_key(chat);
        let asked = asked_model(chat);
        if !spend::metered(&account.0, &asked) {
            return;
        }
        let member = Member {
            key: key.to_string(),
            done: false,
            weight: None,
            tokens: None,
            child: Some(Measured { asked, model: String::new(), role: delegation.role.clone(), started: Instant::now(), duration: Duration::ZERO, ok: false, blocks: None }),
        };
        // Una medición de un hijo que se cerró a mitad de turno no va a cerrar nunca.
        let chats = &self.chats;
        self.quota.groups.retain(|_, group| {
            group.opened.elapsed() < GROUP_MAX && group.members.iter().any(|m| m.child.is_some() && !m.done && chats.iter().any(|c| c.key == m.key))
        });
        let opened = Instant::now();
        let new = !self.quota.groups.contains_key(&account);
        let group = self.quota.groups.entry(account.clone()).or_insert_with(|| Group { opened, opened_ms: now_ms(), before: None, members: Vec::new() });
        group.members.push(member);
        // Las conversaciones que ya gastan en la misma cuenta también se llevan su parte. Un hijo
        // que trabaja en otro Atic gasta, pero aquí no se sabe cuánto: la medición se bota.
        for other in self.chats.iter().filter(|c| c.busy && (c.delegation.is_none() || self.recovery.is_away(&c.key)) && chat_key(c) == account) {
            if !group.members.iter().any(|m| m.key == other.key && !m.done) {
                group.members.push(Member { key: other.key.clone(), done: false, weight: None, tokens: None, child: None });
            }
        }
        if new {
            let wanted = account.clone();
            let then: Continue = Box::new(move |view, _| {
                let before = view.quota.readings.get(&wanted).and_then(|(quota, _)| quota.clone());
                if let Some(group) = view.quota.groups.get_mut(&wanted).filter(|g| g.opened == opened) {
                    group.before = before;
                }
            });
            self.quota_read(account, Instant::now().checked_sub(MIN_GAP), then, cx);
        }
    }

    /// El `result` de cualquier conversación: sus tokens pesan en el reparto.
    pub(super) fn quota_turn_result(&mut self, key: &str, data: &Value) {
        if self.quota.groups.is_empty() {
            return;
        }
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return;
        };
        let child = chat.delegation.is_some();
        let Some(group) = self.quota.groups.get_mut(&chat_key(chat)) else {
            return;
        };
        let usage = data.get("usage").and_then(spend::weight);
        // De un turno que venía de antes solo cuenta la parte que cayó dentro de la medición.
        let inside = match data.get("durationMs").and_then(Value::as_f64) {
            Some(ms) if ms > 0. => (group.opened.elapsed().as_millis() as f64 / ms).min(1.),
            _ => 1.,
        };
        match group.members.iter_mut().rev().find(|m| m.key == key && !m.done) {
            Some(member) if member.child.is_some() => {
                member.weight = usage.map(|(weight, _)| weight);
                member.tokens = usage.map(|(_, tokens)| tokens);
            }
            Some(member) => {
                member.weight = usage.map(|(weight, _)| weight * inside);
                member.done = true;
            }
            None => {
                let weight = usage.map(|(weight, _)| if child { weight } else { weight * inside });
                group.members.push(Member { key: key.to_string(), done: true, weight, tokens: None, child: None });
            }
        }
    }

    /// Terminó el turno de un hijo. Cuando no queda ninguno trabajando en su cuenta, se lee la
    /// cuota de nuevo y se reparte la subida.
    pub(super) fn quota_child_ended(&mut self, key: &str, ended: Ended, cx: &mut Context<Self>) {
        let measuring = |m: &Member| m.key == key && !m.done && m.child.is_some();
        let Some(account) = self.quota.groups.iter().find(|(_, g)| g.members.iter().any(measuring)).map(|(account, _)| account.clone()) else {
            return;
        };
        let chat = self.chats.iter().find(|c| c.key == key);
        let model = chat.and_then(|c| c.model.clone().filter(|_| c.acp.is_none())).map(|m| spend::model_key(&account.0, &m));
        let blocks = chat.and_then(|c| c.delegation.as_ref()).filter(|d| !d.waiters.is_empty()).map(|d| d.parent.clone());
        let Some(group) = self.quota.groups.get_mut(&account) else {
            return;
        };
        if let Some(member) = group.members.iter_mut().find(|m| measuring(m)) {
            member.done = true;
            if let Some(measured) = member.child.as_mut() {
                measured.model = model.unwrap_or_else(|| measured.asked.clone());
                measured.duration = measured.started.elapsed();
                measured.ok = ended == Ended::Done;
                measured.blocks = blocks;
            }
        }
        // Queda alguno trabajando. Uno que se cerró a mitad de turno no cuenta: su gasto queda
        // sin saberse y, con otros, la medición se bota.
        let chats = &self.chats;
        if group.members.iter().any(|m| m.child.is_some() && !m.done && chats.iter().any(|c| c.key == m.key)) {
            return;
        }
        let Some(group) = self.quota.groups.remove(&account) else {
            return;
        };
        if group.before.is_none() || !group.members.iter().any(|m| m.child.as_ref().is_some_and(|c| c.ok)) {
            return;
        }
        let wanted = account.clone();
        let then: Continue = Box::new(move |view, cx| {
            let after = view.quota.readings.get(&wanted).and_then(|(quota, _)| quota.clone());
            if let Some(after) = after {
                view.quota_record(&wanted, group, &after, cx);
            }
        });
        self.quota_read(account, Some(Instant::now()), then, cx);
    }

    fn quota_record(&mut self, account: &Key, group: Group, after: &AgentQuota, cx: &mut Context<Self>) {
        let samples = samples_from(account, group, after, now_ms());
        if samples.is_empty() {
            return;
        }
        let run = self.quota.run.as_ref().map(|run| run.id().to_string()).unwrap_or_default();
        for mut sample in samples {
            self.quota.next_id += 1;
            sample.id = format!("{run}-{}", self.quota.next_id);
            self.quota.history.push(sample);
        }
        self.quota_save_history(cx);
        cx.notify();
    }

    fn quota_save_history(&self, cx: &mut Context<Self>) {
        let Some(run) = self.quota.run.clone() else {
            return;
        };
        let history = self.quota.history.clone();
        let save = cx.background_executor().spawn(async move { store::save_history(run.dir(), &history) });
        cx.spawn(async move |this, cx| {
            // Lo que midió otro Atic también sirve para estimar aquí.
            if let Some(all) = save.await {
                let _ = this.update(cx, |view, cx| {
                    view.quota.history.merge(&all);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // --- Lo que se le dice al agente ------------------------------------------------------------

    /// El hijo ya existe: suelta su reserva y, si va justo, lo agrega a la nota.
    pub(super) fn quota_created(&mut self, key: &str, note: Option<String>) -> Option<String> {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return note;
        };
        let Some(parent) = chat.delegation.as_ref().map(|d| d.parent.clone()) else {
            return note;
        };
        let (account, model) = (chat_key(chat), asked_model(chat));
        if let Some(at) = self.quota.reservations.iter().position(|r| r.parent == parent && r.key == account) {
            self.quota.reservations.remove(at);
        }
        let estimates = spend::estimate(&self.quota.history, &account.0, &account.1, Some(&model));
        let windows = self.quota_latest(&account).map(|q| q.windows).unwrap_or_default();
        let (flying, _) = self.quota_in_flight(&account, Some(key));
        let tight = spend::headroom(&account.0, Some(&model), &windows, &estimates, &flying, now_ms()).filter(|room| room.fits.is_some_and(|fits| fits <= 1));
        let Some((room, stat)) = tight.and_then(|room| room.stat.map(|stat| (room, stat))) else {
            return note;
        };
        let more = if room.fits == Some(0) { "no cabe otro" } else { "cabe solo uno más" };
        let warning = format!(
            "cuota justa: en la ventana «{}» queda {} % y cada subagente suele gastar {} %, así que además de lo que ya trabaja {more}",
            crate::usage::window_label(&room.kind, room.minutes),
            percent(room.left),
            percent(stat.typical)
        );
        Some(match note {
            Some(note) => format!("{note}; {warning}"),
            None => warning,
        })
    }

    /// Un hijo que se cortó porque se acabó la cuota: en vez de un error a secas, cuándo vuelve
    /// y cómo retomarlo.
    pub(super) fn quota_cut_note(&self, key: &str, ended: Ended, error: Option<&str>) -> Option<String> {
        if ended != Ended::Failed {
            return None;
        }
        let chat = self.chats.iter().find(|c| c.key == key && c.delegation.is_some())?;
        let reply = chat.last_reply();
        let card = chat
            .items
            .iter()
            .rev()
            .take_while(|item| !matches!(item, Item::User { .. }))
            .any(|item| matches!(item, Item::ProviderFailure(card) if card.failure == ProviderFailure::NoQuota));
        // Lo respondido solo cuenta si es corto: un informe que habla de cuotas no es un corte.
        let cut = card || error.is_some_and(spend::says_quota_is_over) || (reply.len() < 400 && spend::says_quota_is_over(&reply));
        if !cut {
            return None;
        }
        let account = chat_key(chat);
        let model = asked_model(chat);
        let until = self.quota_latest(&account).and_then(|q| spend::exhausted_until(&account.0, &model, &q.windows, now_ms()));
        let when = match until {
            Some((kind, minutes, at)) => format!(
                "La ventana «{}» se renueva en {} ({}).",
                crate::usage::window_label(&kind, minutes),
                crate::usage::span(at - now_ms()),
                clock(at)
            ),
            None => "No sé a qué hora se renueva.".to_string(),
        };
        let agent = agent_label(backend_of(chat.acp));
        Some(format!("Se cortó porque se acabó la cuota de {agent}. {when} Su conversación y su trabajo siguen ahí: cuando haya cuota, retómalo con atic_prompt (session «{key}»)."))
    }

    /// El campo `quota` de un agente en `atic_list_agents`.
    fn quota_json(&self, account: Key) -> Option<Value> {
        let windows = self.quota_latest(&account)?.windows;
        let estimates = spend::estimate(&self.quota.history, &account.0, &account.1, None);
        let (flying, working) = self.quota_in_flight(&account, None);
        let room = spend::headroom(&account.0, None, &windows, &estimates, &flying, now_ms())?;
        let mut out = json!({
            "window": crate::usage::window_label(&room.kind, room.minutes),
            "left_percent": (room.left * 10.).round() / 10.,
            "subagents_working": working,
        });
        if let Some(at) = room.resets_at {
            out["resets_at"] = json!(chrono::Utc.timestamp_millis_opt(at).single().map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
            out["resets_in_s"] = json!((at - now_ms()).max(0) / 1000);
        }
        match room.stat {
            Some(stat) => {
                out["typical_child_percent"] = json!((stat.typical * 10.).round() / 10.);
                out["high_child_percent"] = json!((stat.high * 10.).round() / 10.);
                out["children_that_fit"] = json!(room.fits);
                out["samples"] = json!(stat.samples);
            }
            None => out["estimate"] = json!("sin datos todavía"),
        }
        Some(out)
    }

    fn quota_agents(&self, mut agents: Value, caller: &Caller) -> Value {
        let parent = match caller {
            Caller::Session(key) => self.chats.iter().find(|c| &c.key == key).map(chat_key),
            Caller::External => None,
        };
        for agent in agents.get_mut("agents").and_then(Value::as_array_mut).into_iter().flatten() {
            let provider = spend::provider_of(agent.get("id").and_then(Value::as_str).unwrap_or_default()).to_string();
            // Un hijo del mismo proveedor hereda la cuenta del padre.
            let account = match &parent {
                Some((own, account)) if *own == provider => account.clone(),
                _ => spend::account_key(
                    agent.get("accounts").and_then(Value::as_array).into_iter().flatten().find(|a| a.get("default") == Some(&Value::Bool(true))).and_then(|a| a.get("id")).and_then(Value::as_str),
                ),
            };
            if let Some(quota) = self.quota_json((provider, account)) {
                agent["quota"] = quota;
            }
        }
        agents
    }

    /// `/v1/agents`: con la cuota que haya; si todavía no hay ninguna, la espera un momento.
    pub(super) fn quota_hub_agents(&mut self, agents: Value, caller: Caller, reply: mpsc::Sender<HubReply>, cx: &mut Context<Self>) {
        if cfg!(test) {
            let _ = reply.send(Ok(self.quota_agents(agents, &caller)));
            return;
        }
        let known = crate::quota::cached_overview().is_some();
        let (done, fetched) = futures::channel::oneshot::channel();
        cx.background_executor()
            .spawn(async move {
                let _ = done.send(crate::quota::fetch_overview(false));
            })
            .detach();
        if known {
            let _ = reply.send(Ok(self.quota_agents(agents, &caller)));
            return;
        }
        let deadline = cx.background_executor().timer(LIST_DEADLINE);
        cx.spawn(async move |this, cx| {
            futures::future::select(fetched, deadline).await;
            let _ = this.update(cx, |view, _| {
                let _ = reply.send(Ok(view.quota_agents(agents, &caller)));
            });
        })
        .detach();
    }

    // --- Interfaz --------------------------------------------------------------------------------

    /// Al abrir el panel Subagentes: la cuota se pone al día en segundo plano.
    pub(super) fn quota_panel_opened(&mut self, cx: &mut Context<Self>) {
        let fetch = cx.background_executor().spawn(async move {
            if !cfg!(test) {
                crate::quota::fetch_overview(false);
            }
        });
        cx.spawn(async move |this, cx| {
            fetch.await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Una línea por cuenta: cuánto queda de la ventana más apretada, cuándo se renueva y
    /// cuántos hijos típicos caben.
    fn quota_lines(&self) -> Vec<(String, bool)> {
        let mut accounts: Vec<Key> = self.active_chat().map(chat_key).into_iter().collect();
        for sample in self.quota.history.samples.iter().rev() {
            let account = (sample.provider.clone(), sample.account.clone());
            if !accounts.contains(&account) && accounts.len() < 4 {
                accounts.push(account);
            }
        }
        accounts
            .into_iter()
            .filter_map(|account| {
                let windows = self.quota_latest(&account)?.windows;
                let estimates = spend::estimate(&self.quota.history, &account.0, &account.1, None);
                let (flying, _) = self.quota_in_flight(&account, None);
                let room = spend::headroom(&account.0, None, &windows, &estimates, &flying, now_ms())?;
                let fits = match room.fits {
                    None => tr("pill.code.quota.noData").to_string(),
                    Some(0) => tr("pill.code.quota.fitsNone").to_string(),
                    Some(1) => tr("pill.code.quota.fitsOne").to_string(),
                    Some(n) => tf("pill.code.quota.fitsMany", &[("n", &n)]),
                };
                let name = super::acp::agent(&account.0).map_or("Claude", |a| a.name);
                let agent = if account.1.is_empty() { name.to_string() } else { format!("{name} ({})", account.1) };
                let line = tf(
                    "pill.code.quota.line",
                    &[("agent", &agent), ("left", &percent(room.left)), ("window", &crate::usage::window_label(&room.kind, room.minutes)), ("renews", &renews(room.resets_at)), ("fits", &fits)],
                );
                Some((line, room.fits == Some(0)))
            })
            .collect()
    }

    /// El tope por tanda, en el panel y en Ajustes.
    pub(super) fn batch_limit_control(&self, id: &'static str, cx: &mut Context<Self>) -> SegmentedButtons {
        let view = cx.weak_entity();
        let labels = BATCH_LIMITS.map(|n| if n == 0 { tr("pill.code.quota.batchNone").to_string() } else { n.to_string() });
        let current = BATCH_LIMITS.iter().position(|n| *n == self.configs.batch_limit).unwrap_or(0);
        SegmentedButtons::new(id, labels.into_iter().map(Segment::label).collect::<Vec<_>>(), current).on_change(move |index, _, cx| {
            let _ = view.update(cx, |view, cx| {
                view.configs.batch_limit = BATCH_LIMITS[index];
                view.configs.save();
                cx.notify();
            });
        })
    }

    /// La sección «Cuota» del panel Subagentes.
    pub(super) fn quota_section(&self, mut menu: gpui_m3::Menu, cx: &mut Context<Self>) -> gpui_m3::Menu {
        let scheme = *gpui_m3::Theme::of(cx);
        let small = |color| div().px(px(12.)).py(px(4.)).text_size(px(12.5)).line_height(px(17.)).text_color(color);
        menu = menu.section(tr("pill.code.quota.section"));
        let lines = self.quota_lines();
        if lines.is_empty() {
            menu = menu.item(small(scheme.on_surface_variant).child(tr("pill.code.quota.unknown")).into_any_element());
        }
        for (line, short) in lines {
            menu = menu.item(small(if short { scheme.error } else { scheme.on_surface }).child(line).into_any_element());
        }
        for (index, entry) in self.quota.waiting.iter().enumerate() {
            let (launch_id, cancel_id) = (entry.id.clone(), entry.id.clone());
            let encargo = entry.body.get("text").and_then(Value::as_str).unwrap_or(&entry.task).to_string();
            let (text, label) = match entry.stuck {
                true => (tr("pill.code.quota.stuckRow").to_string(), "pill.code.quota.launchStuck"),
                false => (tf("pill.code.quota.waitingRow", &[("clock", &clock(entry.until_ms))]), "pill.code.quota.launch"),
            };
            let mut launch = Button::new(SharedString::from(format!("quota-waiting-launch-{index}")), tr(label))
                .tonal()
                .size(ButtonSize::Small)
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.quota_start_waiting(&launch_id, true, cx)));
            if entry.stuck {
                launch = launch.tooltip(tr("pill.code.quota.launchStuckTip"));
            }
            menu = menu.item(
                div()
                    .px(px(12.))
                    .py(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().text_size(px(12.5)).line_height(px(17.)).text_color(if entry.stuck { scheme.error } else { scheme.on_surface }).child(text))
                    .child(div().text_size(px(12.)).line_height(px(16.)).line_clamp(6).text_color(scheme.on_surface_variant).child(encargo))
                    .child(
                        div().flex().gap(px(8.)).child(launch).child(
                            Button::new(SharedString::from(format!("quota-waiting-cancel-{index}")), tr("pill.code.quota.cancel"))
                                .text()
                                .size(ButtonSize::Small)
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.quota_cancel_waiting(&cancel_id, cx))),
                        ),
                    )
                    .into_any_element(),
            );
        }
        let control = self.batch_limit_control("subagents-batch-limit", cx);
        menu.item(
            div()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(scheme.on_surface).child(tr("pill.code.quota.batchTitle")))
                .child(div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.on_surface_variant).child(tr("pill.code.quota.batchDesc")))
                .child(control)
                .into_any_element(),
        )
    }

    /// La tarjeta de «va a quedar corto» o «la tanda llegó a su tope».
    pub(super) fn quota_card(&self, key: &str, permission: &Permission, autofocus: bool, cx: &mut Context<Self>) -> AnyElement {
        let input = &permission.input;
        let text = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let request = permission.request_id.clone();
        let id = |name: &str| SharedString::from(format!("perm-{name}-{request}"));
        let agent = match text("model") {
            model if model.is_empty() => text("agent"),
            model => format!("{} · {model}", text("agent")),
        };
        let detail = if text("reason") == "batch" {
            tf("pill.code.quota.detailBatch", &[("agent", &agent), ("limit", &input.get("limit").and_then(Value::as_u64).unwrap_or(0))])
        } else {
            let resets = input.get("resetsAt").and_then(Value::as_i64);
            tf("pill.code.quota.detailShort", &[("agent", &agent), ("window", &text("window")), ("renews", &renews(resets))])
        };
        let flying = input.get("flying").and_then(Value::as_u64).unwrap_or(0);
        let notes = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .text_size(px(12.5))
            .child(detail)
            .when(flying > 0, |el| el.child(tf("pill.code.quota.flying", &[("n", &flying)])))
            .child(div().opacity(0.78).child(text("encargo")));
        let answer = |result: Value| {
            let (key, request) = (key.to_string(), request.clone());
            move |view: &mut Self, _: &ClickEvent, _: &mut gpui::Window, cx: &mut Context<Self>| {
                let result = result.clone();
                view.reply_permission(&key, &request, |_| result, cx)
            }
        };
        let wait = input.get("waitUntil").and_then(Value::as_i64).is_some();
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .when(wait, |el| {
                let click = cx.listener(answer(json!({ "behavior": "allow", "atic": "wait" })));
                el.child(action(id("wait"), tr("pill.code.quota.wait"), Weight::Filled, false, autofocus, Some(tr("pill.code.quota.waitTip").into()), None, click))
            })
            .child(action(id("launch"), tr("pill.code.quota.launch"), Weight::Tonal, false, false, Some(tr("pill.code.quota.launchTip").into()), None, cx.listener(answer(json!({ "behavior": "allow" })))))
            .child(action(id("cancel"), tr("pill.code.quota.cancel"), Weight::Outlined, false, false, None, None, cx.listener(answer(json!({ "behavior": "deny" })))));
        shell(id("card"), "gauge", card_title(input), vec![notes.into_any_element(), actions.into_any_element()], cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::QuotaWindow;

    fn reading(used: f64, fetched_at: i64) -> AgentQuota {
        AgentQuota {
            agent: "claude".into(),
            account: None,
            plan: None,
            windows: vec![QuotaWindow { kind: "5h".into(), minutes: Some(300), used_percent: used, resets_at: Some(i64::MAX) }],
            spend: None,
            fetched_at: Some(fetched_at),
            error: None,
        }
    }

    fn child(key: &str, weight: Option<f64>, ok: bool) -> Member {
        let measured = Measured { asked: "sonnet".into(), model: "sonnet".into(), role: None, started: Instant::now(), duration: Duration::from_secs(90), ok, blocks: None };
        Member { key: key.into(), done: true, weight, tokens: None, child: Some(measured) }
    }

    fn chat(key: &str, done: bool, weight: Option<f64>) -> Member {
        Member { key: key.into(), done, weight, tokens: None, child: None }
    }

    fn measure(members: Vec<Member>) -> Vec<(f64, bool)> {
        let group = Group { opened: Instant::now(), opened_ms: 1_000, before: Some(reading(10., 1_000)), members };
        let account = ("claude".to_string(), String::new());
        samples_from(&account, group, &reading(22., 2_000), 3_000).into_iter().map(|s| (s.rise["5h"], s.shared)).collect()
    }

    #[test]
    fn un_hijo_solo_se_lleva_toda_la_subida() {
        assert_eq!(measure(vec![child("c2", None, true)]), [(12., false)]);
    }

    #[test]
    fn varios_se_la_reparten_por_peso_y_sin_peso_no_se_anota() {
        assert_eq!(measure(vec![child("c2", Some(200.), true), child("c3", Some(100.), true)]), [(8., true), (4., true)]);
        assert!(measure(vec![child("c2", Some(200.), true), child("c3", None, true)]).is_empty());
        assert!(measure(vec![child("c2", Some(200.), true), chat("c1", false, None)]).is_empty(), "alguien más seguía gastando");
        assert_eq!(measure(vec![child("c2", Some(100.), true), chat("c1", true, Some(100.))]), [(6., true)]);
    }

    #[test]
    fn uno_que_fallo_cuenta_en_el_reparto_pero_no_se_anota() {
        assert_eq!(measure(vec![child("c2", Some(100.), true), child("c3", Some(100.), false)]), [(6., true)]);
    }

    #[test]
    fn el_padre_que_espera_el_resultado_no_se_lleva_nada() {
        let mut waiting = child("c2", Some(100.), true);
        waiting.child.as_mut().unwrap().blocks = Some("c1".into());
        assert_eq!(measure(vec![waiting, chat("c1", false, None)]), [(12., false)]);
    }

    #[test]
    fn sin_un_dato_nuevo_no_hay_muestra() {
        let group = Group { opened: Instant::now(), opened_ms: 1_000, before: Some(reading(10., 2_000)), members: vec![child("c2", None, true)] };
        assert!(samples_from(&("claude".into(), String::new()), group, &reading(10., 2_000), 3_000).is_empty());
    }

    #[test]
    fn los_avisos_de_subagentes_no_empiezan_otra_tanda() {
        let user = |text: &str| Item::User { text: text.into(), uuid: None, images: Vec::new() };
        let mut items = vec![user("revisa todo")];
        let mark = user_mark(&items);
        items.push(user("<atic-subagent>\nlisto\n</atic-subagent>"));
        assert_eq!(user_mark(&items), mark);
        items.push(user("ahora otra cosa"));
        assert_ne!(user_mark(&items), mark);
    }

    #[test]
    fn la_tarjeta_dice_cuanto_queda_o_cuantos_van() {
        let short = card_title(&json!({ "reason": "short", "left": "12", "typical": "5" }));
        assert!(short.contains("12") && short.contains('5'), "{short}");
        assert!(card_title(&json!({ "reason": "batch", "launched": 3 })).contains('3'));
    }
}
