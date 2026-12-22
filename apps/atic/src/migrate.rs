//! Pasar los datos (reuniones, capturas, textos, tablero y ajustes) a otro equipo
//! vinculado («Mis equipos»): solo se copia, se suma a lo que ya haya y nada entra
//! sin que la persona acepte en el equipo que recibe.
//!
//! Arriba, la máquina de estados ([`Machine`]): pura, sin disco ni red; recibe lo
//! que pasa y devuelve qué hacer ([`Effect`]). Abajo, el pegamento con el
//! servicio de `computers.rs`: todo lo que toca disco o base (`inventory`,
//! `wanted`, `import`) va en hilos propios, fuera del hilo de la ventana y del de
//! los eventos. Un solo traspaso a la vez.
//!
//! Si se corta o se cierra la app, se vuelve a empezar: `wanted` deja fuera lo
//! que ya llegó, así que solo pasa lo que falta.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::migrate::{Imported, Item, Kind, Scope, Selection, Want};
use atic_core::{AppDirs, Config, Db, MutexExt};
use atic_kvm::MigrateMsg;
use chrono::{DateTime, Utc};

/// Sin nada de nada por tanto, con el otro conectado, lo que falta se da por perdido.
const STALL: Duration = Duration::from_secs(5 * 60);
/// Ya salió todo y el otro no confirma: probablemente cerró Atic.
const NO_ANSWER: Duration = Duration::from_secs(2 * 60);
/// Aquí ya entró todo y el aviso de término no llegó.
const NO_END: Duration = Duration::from_secs(60);
/// Cuánto se mantiene despierto el equipo con el traspaso cortado.
const AWAKE_CUT: Duration = Duration::from_secs(10 * 60);
/// El espacio que se deja libre además de lo que llega.
const SPARE: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Sending,
    Receiving,
}

/// Por qué no se pudo pasar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// No se pudieron leer los datos de este equipo.
    Read,
    /// No se pudo revisar lo que ya había aquí.
    Check,
    /// Mis equipos se pausó o se apagó.
    Stopped,
}

/// En qué va el traspaso, como lo muestra la UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Preparing,
    /// El que manda espera la respuesta; el que recibe, que la persona decida.
    Waiting,
    Running { done: usize, total: usize, bytes: u64, total_bytes: u64, bps: u64 },
    /// Se cortó la conexión: sigue sola al volver.
    Paused { done: usize, total: usize, bytes: u64, total_bytes: u64 },
    Done { passed: Tally, already: Tally, failed: Tally },
    Rejected,
    Cancelled,
    Failed(Reason),
}

/// Cuánto hay de cada clase. Las reuniones y las capturas se cuentan; lo demás va
/// entero o no va.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub meetings: usize,
    pub captures: usize,
    pub texts: bool,
    pub board: bool,
    pub settings: bool,
}

/// Lo que cuenta como una captura: los archivos que acompañan a una foto, no.
fn is_picture(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp", ".gif", ".mp4", ".mov"].iter().any(|end| lower.ends_with(end))
}

fn pictures<'a>(names: impl IntoIterator<Item = &'a str>) -> usize {
    names.into_iter().filter(|name| is_picture(name)).count()
}

impl Tally {
    /// Suma un elemento con sus archivos (solo se cuentan en las capturas).
    fn add<'a>(&mut self, kind: Kind, files: impl IntoIterator<Item = &'a str>) {
        match kind {
            Kind::Meeting => self.meetings += 1,
            Kind::Captures => self.captures += pictures(files),
            Kind::Texts => self.texts = true,
            Kind::Board => self.board = true,
            Kind::Settings => self.settings = true,
        }
    }

    pub fn merge(&mut self, other: Tally) {
        self.meetings += other.meetings;
        self.captures += other.captures;
        self.texts |= other.texts;
        self.board |= other.board;
        self.settings |= other.settings;
    }

    pub fn is_empty(&self) -> bool {
        *self == Tally::default()
    }

    /// Todo lo que trae `items`.
    pub fn of(items: &[Item]) -> Self {
        let mut tally = Tally::default();
        for item in items {
            tally.add(item.kind, item.files.iter().map(|file| file.name.as_str()));
        }
        tally
    }

    /// Lo que se pide de `items`.
    pub fn wanted(items: &[Item], want: &[Want]) -> Self {
        let kinds: BTreeMap<&str, Kind> = items.iter().map(|item| (item.recording.id.as_str(), item.kind)).collect();
        let mut tally = Tally::default();
        for asked in want {
            if let Some(&kind) = kinds.get(asked.id.as_str()) {
                tally.add(kind, asked.files.iter().map(String::as_str));
            }
        }
        tally
    }

    /// Lo ofrecido que no hace falta pedir: ya estaba.
    pub fn already(items: &[Item], want: &[Want]) -> Self {
        let asked: BTreeMap<&str, &Want> = want.iter().map(|w| (w.id.as_str(), w)).collect();
        let mut tally = Tally::default();
        for item in items {
            let names = item.files.iter().map(|file| file.name.as_str());
            match asked.get(item.recording.id.as_str()) {
                None => tally.add(item.kind, names),
                Some(want) if item.kind == Kind::Captures => {
                    tally.captures += pictures(names).saturating_sub(pictures(want.files.iter().map(String::as_str)));
                }
                Some(_) => {}
            }
        }
        tally
    }
}

/// La limpieza automática de este equipo; 0 es que no borra.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleanup {
    pub meeting_days: u32,
    pub capture_hours: u32,
}

impl Cleanup {
    pub fn of(config: &Config) -> Self {
        Cleanup {
            meeting_days: if config.retention_auto_cleanup { config.retention_days } else { 0 },
            capture_hours: config.capture_retention_hours,
        }
    }

    pub fn load(dirs: &AppDirs) -> Self {
        Self::of(&Config::load(&dirs.config_path()))
    }
}

/// Cuántas reuniones de las pedidas borraría la limpieza, y si borraría capturas
/// (se borran por la fecha del archivo, que aquí no se sabe: con que lleguen, basta).
pub fn expiring(cleanup: Cleanup, items: &[Item], want: &[Want], now: DateTime<Utc>) -> (usize, bool) {
    let ids: BTreeSet<&str> = want.iter().map(|w| w.id.as_str()).collect();
    let meetings: Vec<Item> = items
        .iter()
        .filter(|item| item.kind == Kind::Meeting && ids.contains(item.recording.id.as_str()))
        .cloned()
        .collect();
    let meetings = atic_core::migrate::retention_would_delete(&meetings, cleanup.meeting_days, now);
    let captures = cleanup.capture_hours > 0 && Tally::wanted(items, want).captures > 0;
    (meetings, captures)
}

/// Lo que se revisa en este equipo antes de recibir.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    /// Cuánto espacio falta; 0 si alcanza.
    pub missing: u64,
    /// Cuántas reuniones de las que llegan borraría la limpieza automática.
    pub expiring: usize,
    /// Si borraría las capturas que llegan.
    pub expiring_captures: bool,
    /// Llega el tablero y Flip está abierto: lo pisaría al guardar.
    pub board_open: bool,
}

/// Lo que dice la tarjeta del que recibe antes de aceptar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ask {
    /// Lo que va a llegar y lo que ya estaba.
    pub arriving: Tally,
    pub already: Tally,
    pub bytes: u64,
    pub checks: Checks,
}

/// El traspaso a la vista.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub role: Role,
    /// El otro equipo (su id y su nombre).
    pub peer: String,
    pub name: String,
    pub state: State,
    pub ask: Ask,
    pub online: bool,
}

/// Cómo quedó una reunión al meterla en Reuniones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Landed {
    Added,
    Completed,
    Already,
    Failed(String),
}

/// Lo que hay que hacer afuera de la máquina.
#[derive(Debug)]
pub enum Effect {
    Send { peer: String, msg: MigrateMsg },
    /// Ver qué falta de lo ofrecido (toca disco).
    Check { session: u64, items: Vec<Item> },
    /// Abre o cierra la puerta a los archivos de este traspaso.
    Gate { peer: String, session: u64, open: bool },
    /// Mandar los archivos de cada reunión pedida, en orden.
    SendFiles { peer: String, session: u64, items: Vec<Item>, want: Vec<Want> },
    /// Sumar aquí un elemento; sin `staged`, no trae archivos.
    Import { session: u64, item: Item, want: Want, staged: Option<PathBuf> },
    /// Borrar los restos de la carpeta de paso.
    Clean,
    /// Asomar la tarjeta del que recibe.
    Ask,
    /// Llegaron datos: releerlos.
    Reload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Preparing,
    Waiting,
    Running,
    Done,
    Rejected,
    Cancelled,
    Failed(Reason),
}

impl Phase {
    fn over(self) -> bool {
        matches!(self, Phase::Done | Phase::Rejected | Phase::Cancelled | Phase::Failed(_))
    }
}

/// En qué va una reunión.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Pending,
    /// El que manda: ya salió. El que recibe: ya llegó y se está metiendo.
    Moved,
    Done,
    Failed,
}

struct Job {
    session: u64,
    peer: String,
    name: String,
    role: Role,
    phase: Phase,
    online: bool,
    offer: Vec<Item>,
    want: Vec<Want>,
    steps: BTreeMap<String, Step>,
    sizes: BTreeMap<String, u64>,
    ask: Ask,
    /// Lo que se pidió y resultó estar ya.
    repeated: BTreeSet<String>,
    /// La reunión que va pasando y sus bytes ya pasados.
    current: Option<(String, u64)>,
    bps: u64,
    /// El que recibe aceptó: la puerta está abierta.
    accepted: bool,
    /// Llegó `Finished` y faltan reuniones por meter.
    finishing: bool,
    /// Lo que no se pudo mandar, para cuando vuelva la conexión.
    outbox: Vec<MigrateMsg>,
    /// La última señal de avance.
    active: Instant,
    cut: Option<Instant>,
}

impl Job {
    fn new(session: u64, peer: &str, name: &str, role: Role, now: Instant) -> Self {
        Job {
            session,
            peer: peer.to_string(),
            name: name.to_string(),
            role,
            phase: Phase::Preparing,
            online: true,
            offer: Vec::new(),
            want: Vec::new(),
            steps: BTreeMap::new(),
            sizes: BTreeMap::new(),
            ask: Ask::default(),
            repeated: BTreeSet::new(),
            current: None,
            bps: 0,
            accepted: false,
            finishing: false,
            outbox: Vec::new(),
            active: now,
            cut: None,
        }
    }

    fn send(&self, msg: MigrateMsg) -> Effect {
        Effect::Send { peer: self.peer.clone(), msg }
    }

    fn close_gate(&mut self, out: &mut Vec<Effect>) {
        if std::mem::take(&mut self.accepted) {
            out.push(Effect::Gate { peer: self.peer.clone(), session: self.session, open: false });
        }
        if self.role == Role::Receiving {
            out.push(Effect::Clean);
        }
    }

    fn item(&self, id: &str) -> Option<&Item> {
        self.offer.iter().find(|item| item.recording.id == id)
    }

    /// Deja de lo pedido solo lo que se ofreció, sin repetir.
    fn take_want(&mut self, want: Vec<Want>) {
        let mut seen = BTreeSet::new();
        self.want.clear();
        self.steps.clear();
        self.sizes.clear();
        for mut asked in want {
            let Some(item) = self.item(&asked.id) else { continue };
            if !seen.insert(asked.id.clone()) {
                continue;
            }
            asked.files.retain(|name| item.files.iter().any(|f| &f.name == name));
            let size = wanted_size(item, &asked);
            self.sizes.insert(asked.id.clone(), size);
            self.steps.insert(asked.id.clone(), Step::Pending);
            self.want.push(asked);
        }
    }

    fn total_bytes(&self) -> u64 {
        self.sizes.values().fold(0, |sum, size| sum.saturating_add(*size))
    }

    fn resolved(&self) -> usize {
        self.steps.values().filter(|step| matches!(step, Step::Done | Step::Failed)).count()
    }

    fn all_resolved(&self) -> bool {
        self.resolved() == self.steps.len()
    }

    fn bytes(&self) -> u64 {
        let whole = self
            .steps
            .iter()
            .filter(|(_, step)| **step != Step::Pending)
            .filter_map(|(id, _)| self.sizes.get(id))
            .fold(0u64, |sum, size| sum.saturating_add(*size));
        let part = self
            .current
            .as_ref()
            .filter(|(id, _)| self.steps.get(id) == Some(&Step::Pending))
            .map_or(0, |(_, have)| *have);
        whole.saturating_add(part).min(self.total_bytes())
    }

    fn count(&self, what: Step) -> usize {
        self.steps.values().filter(|step| **step == what).count()
    }

    /// La tarjeta del que recibe, con lo que se acaba de revisar aquí.
    fn ask_with(&self, checks: Checks) -> Ask {
        Ask {
            arriving: Tally::wanted(&self.offer, &self.want),
            already: Tally::already(&self.offer, &self.want),
            bytes: self.total_bytes(),
            checks,
        }
    }

    /// Cómo terminó, por clase: lo pasado, lo que estaba y lo que falló.
    fn outcome(&self) -> State {
        let (mut passed, mut failed) = (Tally::default(), Tally::default());
        let mut already = Tally::already(&self.offer, &self.want);
        for asked in &self.want {
            let Some(item) = self.item(&asked.id) else { continue };
            let files = asked.files.iter().map(String::as_str);
            match self.steps.get(&asked.id) {
                // Lo que resultó estar ya cuenta con lo que estaba, no con lo pasado.
                Some(Step::Done) if self.repeated.contains(&asked.id) => already.add(item.kind, files),
                Some(Step::Done) => passed.add(item.kind, files),
                Some(Step::Failed) => failed.add(item.kind, files),
                _ => {}
            }
        }
        State::Done { passed, already, failed }
    }

    /// El que manda: con todo resuelto, avisa que no va nada más.
    fn finish_sending(&mut self, out: &mut Vec<Effect>) {
        if self.role == Role::Sending && self.phase == Phase::Running && self.all_resolved() {
            self.phase = Phase::Done;
            out.push(self.send(MigrateMsg::Finished { session: self.session }));
        }
    }

    /// El que recibe: ya no viene nada más y no queda nada por meter.
    fn finish_receiving(&mut self, out: &mut Vec<Effect>) {
        if self.role == Role::Receiving && self.phase == Phase::Running && self.finishing && self.all_resolved() {
            self.phase = Phase::Done;
            self.close_gate(out);
        }
    }

    fn state(&self) -> State {
        let (done, total, bytes, total_bytes) = (self.resolved(), self.steps.len(), self.bytes(), self.total_bytes());
        match self.phase {
            Phase::Preparing => State::Preparing,
            // El que recibe puede decidir aunque se haya cortado (la tarjeta lo dice).
            Phase::Waiting if self.online || self.role == Role::Receiving => State::Waiting,
            Phase::Running if self.online => State::Running { done, total, bytes, total_bytes, bps: self.bps },
            Phase::Waiting | Phase::Running => State::Paused { done, total, bytes, total_bytes },
            Phase::Done => self.outcome(),
            Phase::Rejected => State::Rejected,
            Phase::Cancelled => State::Cancelled,
            Phase::Failed(reason) => State::Failed(reason),
        }
    }
}

/// Los bytes de lo que se pide de una reunión.
fn wanted_size(item: &Item, want: &Want) -> u64 {
    item.files
        .iter()
        .filter(|file| want.files.contains(&file.name))
        .fold(0u64, |sum, file| sum.saturating_add(file.size))
}

/// Cuánto espacio falta para recibir `bytes` con `free` libres; sin saber lo
/// libre, no se inventa que falta.
pub fn shortage(free: Option<u64>, bytes: u64) -> u64 {
    match free {
        Some(free) if bytes > 0 => bytes.saturating_add(SPARE).saturating_sub(free),
        _ => 0,
    }
}

pub struct Machine {
    job: Option<Job>,
}

impl Machine {
    pub const fn new() -> Self {
        Machine { job: None }
    }

    /// Hay un traspaso sin terminar.
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|job| !job.phase.over())
    }

    /// El otro equipo del traspaso sin terminar.
    pub fn peer(&self) -> Option<&str> {
        self.job.as_ref().filter(|job| !job.phase.over()).map(|job| job.peer.as_str())
    }

    /// Si la puerta está abierta: no se limpia la carpeta de paso.
    pub fn receiving(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.accepted)
    }

    fn job(&mut self, session: u64, role: Role) -> Option<&mut Job> {
        self.job.as_mut().filter(|job| job.session == session && job.role == role)
    }

    fn from_peer(&mut self, peer: &str, session: u64, role: Role) -> Option<&mut Job> {
        self.job(session, role).filter(|job| job.peer == peer)
    }

    pub fn view(&self) -> Option<View> {
        let job = self.job.as_ref()?;
        // El que recibe no ve nada mientras se revisa, ni después de decir que no.
        if job.role == Role::Receiving && matches!(job.phase, Phase::Preparing | Phase::Rejected) {
            return None;
        }
        Some(View {
            role: job.role,
            peer: job.peer.clone(),
            name: job.name.clone(),
            state: job.state(),
            ask: job.ask,
            online: job.online,
        })
    }

    /// Empieza a mandar; `false` si ya hay un traspaso andando.
    pub fn start(&mut self, session: u64, peer: &str, name: &str, now: Instant) -> bool {
        if self.busy() {
            return false;
        }
        self.job = Some(Job::new(session, peer, name, Role::Sending, now));
        true
    }

    /// El inventario está listo: se ofrece.
    pub fn offered(&mut self, session: u64, items: Vec<Item>, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(job) = self.job(session, Role::Sending).filter(|job| job.phase == Phase::Preparing) else {
            return out;
        };
        job.active = now;
        if items.is_empty() {
            job.phase = Phase::Done;
            return out;
        }
        job.offer = items.clone();
        job.phase = Phase::Waiting;
        out.push(job.send(MigrateMsg::Offer { session, items }));
        out
    }

    /// No se pudo leer (el que manda) o revisar (el que recibe).
    pub fn prepare_failed(&mut self, session: u64, reason: Reason) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(job) = self.job.as_mut().filter(|job| job.session == session && job.phase == Phase::Preparing) else {
            return out;
        };
        job.phase = Phase::Failed(reason);
        if job.role == Role::Receiving {
            out.push(job.send(MigrateMsg::Answer { session, accept: false, want: Vec::new() }));
            out.push(Effect::Ask);
        }
        out
    }

    /// Llegó algo del protocolo.
    pub fn message(&mut self, peer: &str, name: &str, msg: MigrateMsg, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        match msg {
            MigrateMsg::Offer { session, items } => self.offer(peer, name, session, items, now, &mut out),
            MigrateMsg::Answer { session, accept, want } => {
                let Some(job) = self.from_peer(peer, session, Role::Sending).filter(|job| job.phase == Phase::Waiting) else {
                    return out;
                };
                job.active = now;
                if !accept {
                    job.phase = Phase::Rejected;
                    return out;
                }
                job.take_want(want);
                job.phase = Phase::Running;
                // Lo que no trae archivos no se manda: el otro lo mete solo.
                for asked in job.want.iter().filter(|w| w.files.is_empty()) {
                    job.steps.insert(asked.id.clone(), Step::Moved);
                }
                let send: Vec<Want> = job.want.iter().filter(|w| !w.files.is_empty()).cloned().collect();
                if !send.is_empty() {
                    let items = send.iter().filter_map(|w| job.item(&w.id).cloned()).collect();
                    out.push(Effect::SendFiles { peer: job.peer.clone(), session, items, want: send });
                }
                job.finish_sending(&mut out);
            }
            MigrateMsg::ItemDone { session, item, ok, .. } => {
                let Some(job) = self.from_peer(peer, session, Role::Sending).filter(|job| job.phase == Phase::Running) else {
                    return out;
                };
                job.active = now;
                if let Some(step) = job.steps.get_mut(&item) {
                    if ok {
                        *step = Step::Done;
                    } else if *step != Step::Done {
                        *step = Step::Failed;
                    }
                }
                job.finish_sending(&mut out);
            }
            MigrateMsg::Finished { session } => {
                let Some(job) = self.from_peer(peer, session, Role::Receiving).filter(|job| job.phase == Phase::Running) else {
                    return out;
                };
                job.active = now;
                job.finishing = true;
                // Lo que no llegó ya no va a llegar.
                for step in job.steps.values_mut() {
                    if *step == Step::Pending {
                        *step = Step::Failed;
                    }
                }
                job.finish_receiving(&mut out);
            }
            MigrateMsg::Cancel { session } => {
                let Some(job) = self.job.as_mut().filter(|j| j.session == session && j.peer == peer) else {
                    return out;
                };
                // El corte del otro a veces llega antes que su aviso: la última
                // reunión ya quedó como fallida y esto parecía terminado.
                let cut_short = job.role == Role::Sending && job.phase == Phase::Done && job.count(Step::Failed) > 0;
                if job.phase.over() && !cut_short {
                    return out;
                }
                // La tarjeta que nunca se mostró se va sin más.
                let unseen = job.role == Role::Receiving && job.phase == Phase::Preparing;
                job.phase = Phase::Cancelled;
                job.close_gate(&mut out);
                if unseen {
                    self.job = None;
                }
            }
            _ => {}
        }
        out
    }

    fn offer(&mut self, peer: &str, name: &str, session: u64, items: Vec<Item>, now: Instant, out: &mut Vec<Effect>) {
        if let Some(job) = self.job.as_ref() {
            if job.session == session && job.peer == peer {
                // Repetida (volvió la conexión): si ya se contestó, se contesta igual.
                if job.accepted {
                    let want = job.want.clone();
                    out.push(job.send(MigrateMsg::Answer { session, accept: true, want }));
                }
                return;
            }
            // Uno a la vez. El mismo equipo volviendo a empezar reemplaza lo suyo.
            let restart = job.role == Role::Receiving && job.peer == peer;
            if !job.phase.over() && !restart {
                let msg = MigrateMsg::Answer { session, accept: false, want: Vec::new() };
                out.push(Effect::Send { peer: peer.to_string(), msg });
                return;
            }
        }
        if let Some(job) = self.job.as_mut() {
            job.close_gate(out);
        }
        let mut job = Job::new(session, peer, name, Role::Receiving, now);
        let mut seen = BTreeSet::new();
        job.offer = items.into_iter().filter(|item| seen.insert(item.recording.id.clone())).collect();
        out.push(Effect::Check { session, items: job.offer.clone() });
        self.job = Some(job);
    }

    /// El que recibe ya sabe qué le falta: se muestra la tarjeta.
    pub fn checked(&mut self, session: u64, want: Vec<Want>, checks: Checks, now: Instant) -> Vec<Effect> {
        let Some(job) = self.job(session, Role::Receiving).filter(|job| job.phase == Phase::Preparing) else {
            return Vec::new();
        };
        job.take_want(want);
        job.ask = job.ask_with(checks);
        job.phase = Phase::Waiting;
        job.active = now;
        vec![Effect::Ask]
    }

    /// Lo que falta revisar antes de aceptar: lo ofrecido y lo pedido.
    pub fn pending_ask(&self) -> Option<(u64, Vec<Item>, Vec<Want>)> {
        let job = self.job.as_ref().filter(|job| job.role == Role::Receiving && job.phase == Phase::Waiting)?;
        Some((job.session, job.offer.clone(), job.want.clone()))
    }

    /// Lo ofrecido y lo pedido de este traspaso, en el que recibe.
    pub fn incoming(&self, session: u64) -> Option<(Vec<Item>, Vec<Want>)> {
        let job = self.job.as_ref().filter(|job| job.session == session && job.role == Role::Receiving)?;
        Some((job.offer.clone(), job.want.clone()))
    }

    /// Cómo quedó la revisión (espacio, limpieza, Flip) con la tarjeta puesta.
    pub fn rechecked(&mut self, session: u64, checks: Checks) {
        if let Some(job) = self.job(session, Role::Receiving).filter(|job| job.phase == Phase::Waiting) {
            job.ask.checks = checks;
        }
    }

    /// «Sin ajustes», con la tarjeta puesta: no se piden y los de aquí no cambian.
    pub fn drop_settings(&mut self) {
        let Some(job) = self.job.as_mut().filter(|job| job.role == Role::Receiving && job.phase == Phase::Waiting) else {
            return;
        };
        let settings: BTreeSet<String> =
            job.offer.iter().filter(|item| item.kind == Kind::Settings).map(|item| item.recording.id.clone()).collect();
        job.offer.retain(|item| item.kind != Kind::Settings);
        let want: Vec<Want> = std::mem::take(&mut job.want).into_iter().filter(|w| !settings.contains(&w.id)).collect();
        job.take_want(want);
        job.ask = job.ask_with(job.ask.checks);
    }

    /// «Recibir». Sin espacio, sin conexión o con Flip abierto no pasa nada.
    pub fn accept(&mut self, session: u64, missing: u64, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(job) = self.job(session, Role::Receiving).filter(|job| job.phase == Phase::Waiting) else {
            return out;
        };
        job.ask.checks.missing = missing;
        if missing > 0 || job.ask.checks.board_open || !job.online {
            return out;
        }
        job.active = now;
        let answer = MigrateMsg::Answer { session, accept: true, want: job.want.clone() };
        // Ya está todo: no hay puerta que abrir.
        if job.want.is_empty() {
            job.phase = Phase::Done;
            out.push(job.send(answer));
            return out;
        }
        job.accepted = true;
        job.phase = Phase::Running;
        out.push(Effect::Gate { peer: job.peer.clone(), session, open: true });
        out.push(job.send(answer));
        for asked in job.want.clone() {
            if !asked.files.is_empty() {
                continue;
            }
            if let Some(item) = job.item(&asked.id).cloned() {
                job.steps.insert(asked.id.clone(), Step::Moved);
                out.push(Effect::Import { session, item, want: asked, staged: None });
            }
        }
        out
    }

    /// Los archivos de una reunión llegaron completos.
    pub fn item_received(&mut self, peer: &str, session: u64, id: &str, dir: PathBuf, now: Instant) -> Vec<Effect> {
        let Some(job) = self.from_peer(peer, session, Role::Receiving).filter(|job| job.phase == Phase::Running) else {
            return Vec::new();
        };
        if job.steps.get(id) != Some(&Step::Pending) {
            return Vec::new();
        }
        let (Some(item), Some(want)) = (job.item(id).cloned(), job.want.iter().find(|w| w.id == id).cloned()) else {
            return Vec::new();
        };
        job.active = now;
        job.current = None;
        job.steps.insert(id.to_string(), Step::Moved);
        vec![Effect::Import { session, item, want, staged: Some(dir) }]
    }

    pub fn imported(&mut self, session: u64, id: &str, landed: Landed, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        // Aunque el traspaso se haya cortado, lo que entró hay que mostrarlo.
        if matches!(landed, Landed::Added | Landed::Completed) {
            out.push(Effect::Reload);
        }
        let Some(job) = self.job(session, Role::Receiving).filter(|job| job.phase == Phase::Running) else {
            return out;
        };
        let (ok, reason) = match &landed {
            Landed::Failed(reason) => (false, Some(reason.clone())),
            _ => (true, None),
        };
        if job.steps.get(id) != Some(&Step::Moved) {
            return out;
        }
        job.active = now;
        job.steps.insert(id.to_string(), if ok { Step::Done } else { Step::Failed });
        if landed == Landed::Already {
            job.repeated.insert(id.to_string());
        }
        out.push(job.send(MigrateMsg::ItemDone { session, item: id.to_string(), ok, reason }));
        job.finish_receiving(&mut out);
        out
    }

    pub fn item_sent(&mut self, peer: &str, session: u64, id: &str, now: Instant) {
        if let Some(job) = self.from_peer(peer, session, Role::Sending) {
            if let Some(step) = job.steps.get_mut(id).filter(|step| **step == Step::Pending) {
                *step = Step::Moved;
                job.current = None;
                job.active = now;
            }
        }
    }

    /// Una reunión falló; las demás siguen.
    pub fn item_failed(&mut self, peer: &str, session: u64, id: &str, outgoing: bool, reason: &str, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let role = if outgoing { Role::Sending } else { Role::Receiving };
        let Some(job) = self.from_peer(peer, session, role).filter(|job| job.phase == Phase::Running) else {
            return out;
        };
        let Some(step) = job.steps.get_mut(id).filter(|step| matches!(step, Step::Pending | Step::Moved)) else {
            return out;
        };
        // El que recibe: si ya se está metiendo, manda lo que diga la importación.
        if !outgoing && *step == Step::Moved {
            return out;
        }
        *step = Step::Failed;
        job.current = None;
        job.active = now;
        if outgoing {
            job.finish_sending(&mut out);
        } else {
            let msg = MigrateMsg::ItemDone { session, item: id.to_string(), ok: false, reason: Some(reason.to_string()) };
            out.push(job.send(msg));
            job.finish_receiving(&mut out);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn progress(&mut self, peer: &str, session: u64, id: &str, outgoing: bool, have: u64, total: u64, bps: u64, now: Instant) {
        let role = if outgoing { Role::Sending } else { Role::Receiving };
        let Some(job) = self.from_peer(peer, session, role).filter(|job| job.phase == Phase::Running) else {
            return;
        };
        let Some(size) = job.sizes.get(id).copied() else { return };
        // A la escala de lo que se pidió, por si el total de allá difiere.
        let have = match total {
            0 => 0,
            total => ((have.min(total) as u128 * size as u128) / total as u128) as u64,
        };
        job.current = Some((id.to_string(), have));
        if bps > 0 {
            job.bps = bps;
        }
        job.active = now;
    }

    /// Volvió la conexión con `peer`.
    pub fn connected(&mut self, peer: &str, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(job) = self.job.as_mut().filter(|job| job.peer == peer && !job.online) else {
            return out;
        };
        job.online = true;
        job.cut = None;
        job.active = now;
        for msg in std::mem::take(&mut job.outbox) {
            out.push(Effect::Send { peer: job.peer.clone(), msg });
        }
        // La oferta pudo perderse; si ya la tiene, la ignora o vuelve a contestar.
        if job.role == Role::Sending && job.phase == Phase::Waiting {
            out.push(job.send(MigrateMsg::Offer { session: job.session, items: job.offer.clone() }));
        }
        out
    }

    pub fn disconnected(&mut self, peer: &str, now: Instant) {
        if let Some(job) = self.job.as_mut().filter(|job| job.peer == peer && job.online) {
            job.online = false;
            job.cut = Some(now);
            job.bps = 0;
        }
    }

    /// Un aviso no salió: queda para cuando vuelva la conexión.
    pub fn unsent(&mut self, peer: &str, msg: MigrateMsg, now: Instant) {
        let session = match &msg {
            MigrateMsg::Offer { session, .. }
            | MigrateMsg::Answer { session, .. }
            | MigrateMsg::ItemDone { session, .. }
            | MigrateMsg::Finished { session }
            | MigrateMsg::Cancel { session } => *session,
            _ => return,
        };
        if !self.job.as_ref().is_some_and(|job| job.peer == peer && job.session == session) {
            return;
        }
        self.disconnected(peer, now);
        // La oferta se vuelve a armar sola al volver.
        if let Some(job) = self.job.as_mut().filter(|_| !matches!(msg, MigrateMsg::Offer { .. })) {
            job.outbox.push(msg);
        }
    }

    /// «Cancelar» (o «No, gracias» con la tarjeta puesta).
    pub fn cancel(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(job) = self.job.as_mut().filter(|job| !job.phase.over()) else {
            return out;
        };
        let session = job.session;
        if job.role == Role::Receiving && !job.accepted {
            job.phase = Phase::Rejected;
            out.push(job.send(MigrateMsg::Answer { session, accept: false, want: Vec::new() }));
            out.push(Effect::Clean);
            return out;
        }
        job.phase = Phase::Cancelled;
        out.push(job.send(MigrateMsg::Cancel { session }));
        job.close_gate(&mut out);
        out
    }

    /// «Olvidar» ese equipo: su traspaso se va con él.
    pub fn forgot(&mut self, peer: &str) -> Vec<Effect> {
        if !self.job.as_ref().is_some_and(|job| job.peer == peer) {
            return Vec::new();
        }
        let out = self.cancel();
        self.job = None;
        out
    }

    /// Mis equipos se apaga o la app se cierra.
    pub fn stopped(&mut self) -> Vec<Effect> {
        if !self.busy() {
            return Vec::new();
        }
        let out = self.cancel();
        if let Some(job) = self.job.as_mut() {
            job.phase = Phase::Failed(Reason::Stopped);
        }
        out
    }

    /// Quita la tarjeta de un traspaso terminado.
    pub fn dismiss(&mut self) {
        if self.job.as_ref().is_some_and(|job| job.phase.over()) {
            self.job = None;
        }
    }

    /// Cada pocos segundos, con si el otro está conectado: cubre los avisos que
    /// se pierdan y lo que se quede pegado.
    pub fn tick(&mut self, online: bool, now: Instant) -> Vec<Effect> {
        let Some(job) = self.job.as_ref().filter(|job| !job.phase.over()) else {
            return Vec::new();
        };
        let peer = job.peer.clone();
        if !online {
            self.disconnected(&peer, now);
            return Vec::new();
        }
        let mut out = self.connected(&peer, now);
        let Some(job) = self.job.as_mut().filter(|job| job.phase == Phase::Running) else {
            return out;
        };
        let idle = now.saturating_duration_since(job.active);
        match job.role {
            Role::Sending => {
                let all_out = job.count(Step::Pending) == 0;
                if idle >= STALL || (all_out && idle >= NO_ANSWER) {
                    for step in job.steps.values_mut() {
                        if *step != Step::Done {
                            *step = Step::Failed;
                        }
                    }
                    job.finish_sending(&mut out);
                }
            }
            Role::Receiving => {
                if job.all_resolved() && idle >= NO_END {
                    job.finishing = true;
                    job.finish_receiving(&mut out);
                }
            }
        }
        out
    }

    /// Si conviene que el equipo no se duerma.
    pub fn awake(&self, now: Instant) -> bool {
        self.job.as_ref().is_some_and(|job| {
            let going = match job.phase {
                Phase::Running => true,
                Phase::Preparing | Phase::Waiting => job.role == Role::Sending,
                _ => false,
            };
            going && job.cut.is_none_or(|cut| now.saturating_duration_since(cut) < AWAKE_CUT)
        })
    }
}

// --- El pegamento -------------------------------------------------------------------

static MACHINE: Mutex<Machine> = Mutex::new(Machine::new());
/// La carpeta de paso se limpia y se importa de a una cosa.
static DISK: Mutex<()> = Mutex::new(());
/// Llegó una oferta: la pill abre Computadores para contestarla.
static ASK_NEW: AtomicBool = AtomicBool::new(false);
/// Entraron datos: la pill los relee.
static IMPORTED_NEW: AtomicBool = AtomicBool::new(false);
/// Cuántas veces cambió `config.json` por un traspaso o una copia: General lo relee.
static SETTINGS_VERSION: AtomicU64 = AtomicU64::new(0);
static TICKING: AtomicBool = AtomicBool::new(false);

struct ImportJob {
    session: u64,
    item: Item,
    want: Want,
    staged: Option<PathBuf>,
}

static IMPORTS: LazyLock<mpsc::Sender<ImportJob>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<ImportJob>();
    let spawned = std::thread::Builder::new().name("traspaso-importar".into()).spawn(move || {
        for job in rx {
            import_one(job);
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "traspaso: no arrancó el hilo que importa");
    }
    tx
});

/// Cambia la máquina y hace lo que pida, ya sin su candado.
fn run(apply: impl FnOnce(&mut Machine, Instant) -> Vec<Effect>) {
    let effects = apply(&mut MACHINE.lock_or_recover(), Instant::now());
    for effect in effects {
        perform(effect);
    }
    sync_awake();
    ensure_ticker();
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(work) {
        tracing::warn!(%error, "traspaso: no arrancó un hilo");
    }
}

fn perform(effect: Effect) {
    match effect {
        Effect::Send { peer, msg } => {
            if !crate::computers::migrate_send(&peer, msg.clone()) {
                MACHINE.lock_or_recover().unsent(&peer, msg, Instant::now());
            }
        }
        Effect::Check { session, items } => spawn("traspaso-revisar", move || check(session, items)),
        Effect::Gate { peer, session, open } => {
            let dir = match (open, AppDirs::new()) {
                (false, _) => None,
                (true, Ok(dirs)) => {
                    let dir = atic_core::migrate::staging_dir(&dirs);
                    if let Err(error) = std::fs::create_dir_all(&dir) {
                        tracing::warn!(%error, "traspaso: sin carpeta de paso");
                    }
                    Some(dir)
                }
                (true, Err(error)) => {
                    tracing::warn!(%error, "traspaso: sin carpeta de datos");
                    None
                }
            };
            crate::computers::migrate_accept(&peer, session, dir);
        }
        Effect::SendFiles { peer, session, items, want } => {
            spawn("traspaso-mandar", move || send_files(&peer, session, &items, want))
        }
        Effect::Import { session, item, want, staged } => {
            let _ = IMPORTS.send(ImportJob { session, item, want, staged });
        }
        Effect::Clean => spawn("traspaso-limpiar", clean),
        Effect::Ask => ASK_NEW.store(true, Ordering::SeqCst),
        Effect::Reload => IMPORTED_NEW.store(true, Ordering::SeqCst),
    }
}

// --- Lo que comparten el traspaso y la copia (`backup.rs`) -----------------------------

/// Corre `work` (que suma datos de la clase `kind`) con los candados de quien
/// también escribe eso. `work` no puede volver a tomarlos.
pub(crate) fn guarded<T>(kind: Kind, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match kind {
        Kind::Texts => crate::snippets::importing(work),
        Kind::Board => {
            // Con el candado puesto, un tablero que se abra ahora espera a que termine.
            let _board = crate::flip_board::board_lock();
            // Con la vista abierta, lo que tiene en memoria pisaría lo que entra.
            if crate::flip_board::board_open() {
                return Err("Flip está abierto en el equipo que recibe".to_string());
            }
            work()
        }
        _ => work(),
    }
}

/// Apaga la limpieza automática que borraría lo que se pidió; `false` si no quedó
/// guardado (entonces no se recibe).
pub(crate) fn protect(dirs: &AppDirs, items: &[Item], want: &[Want]) -> bool {
    let (meetings, captures) = expiring(Cleanup::load(dirs), items, want, Utc::now());
    if meetings == 0 && !captures {
        return true;
    }
    let path = dirs.config_path();
    crate::meetings::settings::save_config(&path, |config| {
        if meetings > 0 {
            config.retention_auto_cleanup = false;
        }
        if captures {
            config.capture_retention_hours = 0;
        }
    });
    settings_changed();
    let done = expiring(Cleanup::load(dirs), items, want, Utc::now()) == (0, false);
    if !done {
        tracing::warn!("traspaso: no se pudo apagar la limpieza automática");
    }
    done
}

/// Llegaron ajustes: se relee lo que la pill tiene en memoria.
pub(crate) fn settings_changed() {
    crate::appearance::reload();
    SETTINGS_VERSION.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn settings_version() -> u64 {
    SETTINGS_VERSION.load(Ordering::SeqCst)
}

/// Entraron datos: la pill los relee.
pub(crate) fn mark_imported() {
    IMPORTED_NEW.store(true, Ordering::SeqCst);
}

/// Los restos de un traspaso cortado, salvo que haya uno recibiendo.
fn clean() {
    let _disk = DISK.lock_or_recover();
    // Tampoco a media preparación o envío: ahí está lo armado para mandar.
    let machine = MACHINE.lock_or_recover();
    if machine.receiving() || machine.busy() {
        return;
    }
    drop(machine);
    match AppDirs::new() {
        Ok(dirs) => atic_core::migrate::clean_staging(&dirs),
        Err(error) => tracing::warn!(%error, "traspaso: sin carpeta de datos"),
    }
}

/// Al abrir la pill.
pub fn startup() {
    if demo().is_some() {
        // La demo de «pedir» asoma la tarjeta como un traspaso de verdad.
        if demo() == Some(Demo::Ask) {
            ASK_NEW.store(true, Ordering::SeqCst);
        }
        return;
    }
    spawn("traspaso-limpiar", clean);
}

pub(crate) fn library() -> Result<(AppDirs, Db), String> {
    let dirs = AppDirs::new().map_err(|e| e.to_string())?;
    let db = Db::open(&dirs.db_path()).map_err(|e| e.to_string())?;
    Ok((dirs, db))
}

/// Qué hay para llevar y cuánto pesa cada clase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub meetings: usize,
    /// Las reuniones con audio y sin él.
    pub full: u64,
    pub text: u64,
    pub captures: usize,
    pub captures_bytes: u64,
    /// `None`: no hay nada de eso.
    pub texts: Option<u64>,
    pub board: Option<u64>,
    pub settings: Option<u64>,
}

/// Todo lo que se puede llevar, con el audio.
pub(crate) fn everything() -> Selection {
    Selection { meetings: Some(Scope::Full), captures: true, texts: true, board: true, settings: true }
}

impl Preview {
    /// De todo el inventario (`all`) y lo que pesan las reuniones sin audio.
    pub fn of(all: &[Item], text: u64) -> Self {
        let mut preview = Preview { text, ..Preview::default() };
        for item in all {
            let bytes = atic_core::migrate::total_bytes(std::slice::from_ref(item));
            let add = |sum: Option<u64>| Some(sum.unwrap_or(0).saturating_add(bytes));
            match item.kind {
                Kind::Meeting => {
                    preview.meetings += 1;
                    preview.full = preview.full.saturating_add(bytes);
                }
                Kind::Captures => {
                    preview.captures += pictures(item.files.iter().map(|file| file.name.as_str()));
                    preview.captures_bytes = preview.captures_bytes.saturating_add(bytes);
                }
                Kind::Texts => preview.texts = add(preview.texts),
                Kind::Board => preview.board = add(preview.board),
                Kind::Settings => preview.settings = add(preview.settings),
            }
        }
        preview
    }

    /// Lo marcado al abrir: todo menos los ajustes, que cambian algo del que recibe.
    pub fn defaults(&self) -> Selection {
        Selection { settings: false, ..everything() }
    }

    /// Si con `selection` hay algo que llevar.
    pub fn picks_something(&self, selection: &Selection) -> bool {
        (selection.meetings.is_some() && self.meetings > 0)
            || (selection.captures && self.captures > 0)
            || (selection.texts && self.texts.is_some())
            || (selection.board && self.board.is_some())
            || (selection.settings && self.settings.is_some())
    }

    pub fn is_empty(&self) -> bool {
        !self.picks_something(&everything())
    }
}

/// Toca disco: fuera del hilo de la ventana.
pub fn preview() -> Result<Preview, String> {
    if demo().is_some() || crate::backup::demo().is_some() {
        return Ok(Preview {
            meetings: 67,
            full: 15_400_000_000,
            text: 38_000_000,
            captures: 120,
            captures_bytes: 210_000_000,
            texts: Some(12_000),
            board: Some(3_200_000),
            settings: Some(4_000),
        });
    }
    let (dirs, db) = library()?;
    let all = atic_core::migrate::inventory_all(&db, &dirs, &everything()).map_err(|e| e.to_string())?;
    let text = atic_core::migrate::inventory(&db, &dirs, Scope::TextOnly).map_err(|e| e.to_string())?;
    Ok(Preview::of(&all, atic_core::migrate::total_bytes(&text)))
}

/// Un número de traspaso que no se repita entre reinicios.
fn new_session() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
}

/// «Pasar»: arma el inventario y lo ofrece a `peer`.
pub fn start(peer: &str, name: &str, selection: Selection) {
    // Un traspaso o una copia a la vez.
    if demo().is_some() || crate::backup::working() {
        return;
    }
    let session = new_session();
    let mut started = false;
    run(|machine, now| {
        started = machine.start(session, peer, name, now);
        Vec::new()
    });
    if !started {
        return;
    }
    spawn("traspaso-preparar", move || {
        let items = library().and_then(|(dirs, db)| atic_core::migrate::inventory_all(&db, &dirs, &selection).map_err(|e| e.to_string()));
        match items {
            Ok(items) => run(|machine, now| machine.offered(session, items, now)),
            Err(error) => {
                tracing::warn!(%error, "traspaso: no se pudieron leer los datos");
                run(|machine, _| machine.prepare_failed(session, Reason::Read));
            }
        }
    });
}

/// Lo que falta de espacio para lo pedido.
fn missing_space(dirs: &AppDirs, items: &[Item], want: &[Want]) -> u64 {
    let bytes = atic_core::migrate::wanted_bytes(items, want);
    shortage(crate::system::free_space(&dirs.data_dir()), bytes)
}

/// Lo que hay que mirar aquí antes de recibir.
fn checks(dirs: &AppDirs, items: &[Item], want: &[Want]) -> Checks {
    let (meetings, captures) = expiring(Cleanup::load(dirs), items, want, Utc::now());
    Checks {
        missing: missing_space(dirs, items, want),
        expiring: meetings,
        expiring_captures: captures,
        board_open: Tally::wanted(items, want).board && crate::flip_board::board_open(),
    }
}

fn check(session: u64, items: Vec<Item>) {
    let found = library().and_then(|(dirs, db)| {
        let want = atic_core::migrate::wanted(&db, &dirs, &items).map_err(|e| e.to_string())?;
        let checks = checks(&dirs, &items, &want);
        Ok((want, checks))
    });
    match found {
        Ok((want, checks)) => run(|machine, now| machine.checked(session, want, checks, now)),
        Err(error) => {
            tracing::warn!(%error, "traspaso: no se pudo revisar lo que llega");
            run(|machine, _| machine.prepare_failed(session, Reason::Check));
        }
    }
}

/// «Recibir»: vuelve a mirar el espacio y Flip y, si la limpieza automática
/// borraría lo que llega, la apaga antes de que entre nada.
pub fn accept() {
    if demo().is_some() {
        return;
    }
    let Some((session, items, want)) = MACHINE.lock_or_recover().pending_ask() else { return };
    spawn("traspaso-aceptar", move || {
        let dirs = match AppDirs::new() {
            Ok(dirs) => dirs,
            Err(error) => {
                tracing::warn!(%error, "traspaso: sin carpeta de datos");
                return;
            }
        };
        let checks = checks(&dirs, &items, &want);
        // Si no quedó guardado, no se recibe: se borrarían al abrir Atic.
        if checks.missing == 0 && !checks.board_open && !protect(&dirs, &items, &want) {
            return;
        }
        run(|machine, now| {
            machine.rechecked(session, checks);
            machine.accept(session, checks.missing, now)
        });
    });
}

/// «Revisar de nuevo», después de liberar espacio o cerrar Flip.
pub fn recheck() {
    if demo().is_some() {
        return;
    }
    let Some((session, items, want)) = MACHINE.lock_or_recover().pending_ask() else { return };
    spawn("traspaso-revisar", move || {
        let Ok(dirs) = AppDirs::new() else { return };
        let checks = checks(&dirs, &items, &want);
        run(|machine, _| {
            machine.rechecked(session, checks);
            Vec::new()
        });
    });
}

/// «Sin ajustes»: se sacan de lo que se pide y se vuelve a mirar el resto.
pub fn drop_settings() {
    if demo().is_some() {
        return;
    }
    run(|machine, _| {
        machine.drop_settings();
        Vec::new()
    });
    recheck();
}

/// «Cancelar» y «No, gracias».
pub fn cancel() {
    run(|machine, _| machine.cancel());
}

/// «Listo».
pub fn dismiss() {
    run(|machine, _| {
        machine.dismiss();
        Vec::new()
    });
}

fn send_files(peer: &str, session: u64, items: &[Item], want: Vec<Want>) {
    let dirs = match AppDirs::new() {
        Ok(dirs) => dirs,
        Err(error) => {
            tracing::warn!(%error, "traspaso: sin carpeta de datos");
            for asked in want {
                run(|machine, now| machine.item_failed(peer, session, &asked.id, true, "sin carpeta de datos", now));
            }
            return;
        }
    };
    for asked in want {
        // Se canceló mientras tanto.
        if MACHINE.lock_or_recover().peer() != Some(peer) {
            return;
        }
        match atic_core::migrate::sources(&dirs, items, &asked) {
            Ok(paths) if !paths.is_empty() => crate::computers::migrate_files(peer, session, asked.id, paths),
            result => {
                let reason = result.err().map_or_else(|| "sin archivos".to_string(), |e| e.to_string());
                tracing::warn!(%reason, "traspaso: no se pudo mandar una reunión");
                run(|machine, now| machine.item_failed(peer, session, &asked.id, true, &reason, now));
            }
        }
    }
}

fn import_one(job: ImportJob) {
    let ImportJob { session, item, want, staged } = job;
    let id = item.recording.id.clone();
    let kind = item.kind;
    let landed = {
        let _disk = DISK.lock_or_recover();
        library().and_then(|(dirs, db)| {
            // Sin archivos que traer, una carpeta vacía en la de paso.
            let staged = match staged {
                Some(staged) => staged,
                None => {
                    let empty = atic_core::migrate::staging_dir(&dirs).join(format!("empty-{session}"));
                    std::fs::create_dir_all(&empty).map_err(|e| e.to_string())?;
                    empty
                }
            };
            let done = guarded(kind, || atic_core::migrate::import(&db, &dirs, &item, &want, &staged).map_err(|e| e.to_string()))?;
            if kind == Kind::Settings {
                // Los ajustes que llegan pueden volver a prender la limpieza que se apagó.
                let incoming = MACHINE.lock_or_recover().incoming(session);
                if let Some((items, want)) = incoming {
                    protect(&dirs, &items, &want);
                }
                settings_changed();
            }
            Ok(done)
        })
    };
    let landed = match landed {
        Ok(Imported::Added) => Landed::Added,
        Ok(Imported::Completed) => Landed::Completed,
        Ok(Imported::AlreadyThere) => Landed::Already,
        Err(error) => {
            tracing::warn!(%error, ?kind, "traspaso: no se pudo sumar un elemento");
            Landed::Failed(error)
        }
    };
    run(|machine, now| machine.imported(session, &id, landed, now));
}

/// Lo que llega del servicio (`computers::handle_events`).
pub(crate) fn message(peer: &str, name: &str, msg: MigrateMsg) {
    // Uno a la vez: con una copia en curso no se recibe.
    if let MigrateMsg::Offer { session, .. } = &msg {
        if crate::backup::working() {
            let answer = MigrateMsg::Answer { session: *session, accept: false, want: Vec::new() };
            crate::computers::migrate_send(peer, answer);
            return;
        }
    }
    run(|machine, now| machine.message(peer, name, msg, now));
}

pub(crate) fn item_received(peer: &str, session: u64, item: &str, dir: PathBuf) {
    run(|machine, now| machine.item_received(peer, session, item, dir, now));
}

pub(crate) fn item_sent(peer: &str, session: u64, item: &str) {
    run(|machine, now| {
        machine.item_sent(peer, session, item, now);
        Vec::new()
    });
}

pub(crate) fn item_failed(peer: &str, session: u64, item: &str, outgoing: bool, reason: &str) {
    run(|machine, now| machine.item_failed(peer, session, item, outgoing, reason, now));
}

/// Llega seguido: solo anota, sin hilos ni efectos.
#[allow(clippy::too_many_arguments)]
pub(crate) fn progress(peer: &str, session: u64, item: &str, outgoing: bool, have: u64, total: u64, bps: u64) {
    MACHINE.lock_or_recover().progress(peer, session, item, outgoing, have, total, bps, Instant::now());
}

pub(crate) fn connected(peer: &str) {
    run(|machine, now| machine.connected(peer, now));
}

pub(crate) fn disconnected(peer: &str) {
    run(|machine, now| {
        machine.disconnected(peer, now);
        Vec::new()
    });
}

pub(crate) fn forgot(peer: &str) {
    run(|machine, _| machine.forgot(peer));
}

/// Antes de apagar el servicio: todavía se le puede avisar al otro.
pub(crate) fn stopping() {
    run(|machine, _| machine.stopped());
}

/// El traspaso a la vista, si hay.
pub fn view() -> Option<View> {
    if let Some(demo) = demo() {
        return demo.view();
    }
    MACHINE.lock_or_recover().view()
}

/// Si llegó una oferta desde la última vez que se preguntó.
pub fn take_ask() -> bool {
    ASK_NEW.swap(false, Ordering::SeqCst)
}

/// Si hay un traspaso sin terminar (entonces no se hace una copia).
pub(crate) fn busy() -> bool {
    demo().is_none() && MACHINE.lock_or_recover().busy()
}

/// Si entraron datos desde la última vez que se preguntó.
pub fn take_imported() -> bool {
    IMPORTED_NEW.swap(false, Ordering::SeqCst)
}

/// Un hilo que mira cada pocos segundos, solo mientras hay un traspaso.
fn ensure_ticker() {
    if !MACHINE.lock_or_recover().busy() || TICKING.swap(true, Ordering::SeqCst) {
        return;
    }
    spawn("traspaso-mirar", || {
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let Some(peer) = MACHINE.lock_or_recover().peer().map(str::to_string) else { break };
            let online = crate::computers::migrate_capable(&peer);
            run(|machine, now| machine.tick(online, now));
        }
        TICKING.store(false, Ordering::SeqCst);
        // Pudo empezar otro mientras este se iba.
        ensure_ticker();
    });
}

// --- Que el equipo no se duerma -----------------------------------------------------

/// Con `caffeinate`, como «mantener despierto» de Sistema, pero aparte: así no le
/// cambia el interruptor a la persona. `-w`: se apaga solo si la pill termina.
#[cfg(target_os = "macos")]
struct Awake(std::process::Child);

#[cfg(target_os = "macos")]
impl Awake {
    fn hold() -> Option<Self> {
        std::process::Command::new("caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| tracing::warn!(%error, "traspaso: caffeinate"))
            .ok()
            .map(Awake)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// En Windows el pedido es del hilo: uno propio lo sostiene hasta que se suelta.
#[cfg(windows)]
struct Awake(#[allow(dead_code)] mpsc::Sender<()>);

#[cfg(windows)]
impl Awake {
    fn hold() -> Option<Self> {
        use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
        let (tx, rx) = mpsc::channel::<()>();
        spawn("traspaso-despierto", move || {
            // SAFETY: solo cambia el estado de energía que pide este hilo.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
            let _ = rx.recv();
            // SAFETY: igual.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        });
        Some(Awake(tx))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
struct Awake;

#[cfg(not(any(windows, target_os = "macos")))]
impl Awake {
    fn hold() -> Option<Self> {
        None
    }
}

static AWAKE: Mutex<Option<Awake>> = Mutex::new(None);

/// Despierto mientras haya un traspaso andando o una copia escribiéndose.
pub(crate) fn sync_awake() {
    let mut held = AWAKE.lock_or_recover();
    let wanted = crate::backup::working() || MACHINE.lock_or_recover().awake(Instant::now());
    if wanted && held.is_none() {
        *held = Awake::hold();
    } else if !wanted {
        *held = None;
    }
}

// --- Revisión sin un segundo equipo -------------------------------------------------

/// `PILL_MIGRATE_DEMO=pedir|mandar|pasando|terminado` (solo en debug): cada estado
/// con datos falsos, sin tocar datos ni red. Solo «pedir» asoma el panel del notch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demo {
    Ask,
    Send,
    Running,
    Done,
}

pub const DEMO_PEER: &str = "demo";
pub const DEMO_NAME: &str = "Notebook del trabajo";

impl Demo {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pedir" => Some(Demo::Ask),
            "mandar" => Some(Demo::Send),
            "pasando" => Some(Demo::Running),
            "terminado" => Some(Demo::Done),
            _ => None,
        }
    }

    /// El traspaso falso; «mandar» no tiene: es el diálogo de antes de empezar.
    pub fn view(self) -> Option<View> {
        let (role, state, ask) = match self {
            Demo::Send => return None,
            Demo::Ask => (
                Role::Receiving,
                State::Waiting,
                Ask {
                    arriving: Tally { meetings: 55, captures: 120, texts: true, board: true, settings: true },
                    already: Tally { meetings: 12, captures: 40, ..Tally::default() },
                    bytes: 14_400_000_000,
                    checks: Checks { expiring: 9, expiring_captures: true, ..Checks::default() },
                },
            ),
            Demo::Running => (
                Role::Sending,
                State::Running { done: 12, total: 58, bytes: 2_900_000_000, total_bytes: 15_600_000_000, bps: 31_000_000 },
                Ask::default(),
            ),
            Demo::Done => (
                Role::Sending,
                State::Done {
                    passed: Tally { meetings: 62, captures: 120, texts: true, board: true, settings: false },
                    already: Tally { meetings: 5, ..Tally::default() },
                    failed: Tally::default(),
                },
                Ask::default(),
            ),
        };
        Some(View { role, peer: DEMO_PEER.into(), name: DEMO_NAME.into(), state, ask, online: true })
    }
}

pub fn demo() -> Option<Demo> {
    static DEMO: LazyLock<Option<Demo>> = LazyLock::new(|| {
        if !cfg!(debug_assertions) {
            return None;
        }
        std::env::var("PILL_MIGRATE_DEMO").ok().as_deref().and_then(Demo::parse)
    });
    *DEMO
}

#[cfg(test)]
mod tests {
    use super::*;
    use atic_core::migrate::FileInfo;
    use atic_core::Recording;

    const A: &str = "equipo-a";
    const B: &str = "equipo-b";
    const S: u64 = 7;

    fn item(id: &str, files: &[(&str, u64)]) -> Item {
        let mut recording = Recording::new(chrono::Utc::now());
        recording.id = id.to_string();
        Item { kind: Default::default(), phone_id: None, recording, files: files.iter().map(|(name, size)| FileInfo { name: name.to_string(), size: *size }).collect() }
    }

    fn meetings(n: usize) -> Tally {
        Tally { meetings: n, ..Tally::default() }
    }

    /// Un traspaso terminado solo de reuniones.
    fn done(passed: usize, already: usize, failed: usize) -> State {
        State::Done { passed: meetings(passed), already: meetings(already), failed: meetings(failed) }
    }

    fn data(id: &str, kind: Kind, files: &[(&str, u64)]) -> Item {
        Item { kind, ..item(id, files) }
    }

    /// Lo que falta: la reunión entera.
    fn all_of(item: &Item) -> Want {
        Want { id: item.recording.id.clone(), files: item.files.iter().map(|f| f.name.clone()).collect() }
    }

    /// Lo que la máquina quiere decirle al otro.
    fn said(effects: &[Effect]) -> Vec<MigrateMsg> {
        effects.iter().filter_map(|e| match e { Effect::Send { msg, .. } => Some(msg.clone()), _ => None }).collect()
    }

    fn gate(effects: &[Effect]) -> Option<bool> {
        effects.iter().find_map(|e| match e { Effect::Gate { open, .. } => Some(*open), _ => None })
    }

    /// Los dos equipos, con `A` mandando tres reuniones y `B` con la tercera ya
    /// guardada; la tarjeta de `B` puesta.
    fn offered(now: Instant) -> (Machine, Machine, Vec<Item>) {
        let items = vec![item("uno", &[("mic.wav", 100), ("transcript.json", 10)]), item("dos", &[("mic.wav", 50)]), item("tres", &[("mic.wav", 5)])];
        let (mut a, mut b) = (Machine::new(), Machine::new());
        assert!(a.start(S, B, "Trabajo", now));
        let mut said_a = said(&a.offered(S, items.clone(), now));
        let checking = b.message(A, "Personal", said_a.remove(0), now);
        assert!(matches!(checking[..], [Effect::Check { session: S, .. }]));
        assert!(b.view().is_none(), "nada a la vista mientras se revisa");
        let asked = b.checked(S, vec![all_of(&items[0]), all_of(&items[1])], Checks::default(), now);
        assert!(matches!(asked[..], [Effect::Ask]));
        (a, b, items)
    }

    /// Acepta `B` y `A` empieza a mandar.
    fn running(now: Instant) -> (Machine, Machine, Vec<Item>) {
        let (mut a, mut b, items) = offered(now);
        let out = b.accept(S, 0, now);
        assert_eq!(gate(&out), Some(true));
        // La puerta se abre antes de contestar.
        assert!(matches!(out[0], Effect::Gate { .. }));
        let sending = a.message(B, "Trabajo", said(&out).remove(0), now);
        let [Effect::SendFiles { want, .. }] = &sending[..] else { panic!("{sending:?}") };
        assert_eq!(want.len(), 2);
        (a, b, items)
    }

    /// Pasa una reunión de `A` a `B` y devuelve lo que hace `A` al enterarse.
    fn pass(a: &mut Machine, b: &mut Machine, id: &str, landed: Landed, now: Instant) -> Vec<Effect> {
        a.item_sent(B, S, id, now);
        let out = b.item_received(A, S, id, PathBuf::from(id), now);
        assert!(matches!(out[..], [Effect::Import { staged: Some(_), .. }]), "{out:?}");
        let out = b.imported(S, id, landed, now);
        a.message(B, "Trabajo", said(&out).remove(0), now)
    }

    #[test]
    fn el_traspaso_completo_de_un_equipo_al_otro() {
        let now = Instant::now();
        let (mut a, mut b, _) = offered(now);
        let card = b.view().unwrap();
        assert_eq!(card.state, State::Waiting);
        assert_eq!(card.ask, Ask { arriving: meetings(2), already: meetings(1), bytes: 160, checks: Checks::default() });
        assert_eq!(a.view().unwrap().state, State::Waiting);

        let out = b.accept(S, 0, now);
        a.message(B, "Trabajo", said(&out).remove(0), now);
        a.progress(B, S, "uno", true, 55, 110, 1000, now);
        assert_eq!(a.view().unwrap().state, State::Running { done: 0, total: 2, bytes: 55, total_bytes: 160, bps: 1000 });

        assert!(said(&pass(&mut a, &mut b, "uno", Landed::Added, now)).is_empty());
        let out = pass(&mut a, &mut b, "dos", Landed::Added, now);
        assert_eq!(a.view().unwrap().state, done(2, 1, 0));
        let out = b.message(A, "Personal", said(&out).remove(0), now);
        assert_eq!(gate(&out), Some(false));
        assert!(out.iter().any(|e| matches!(e, Effect::Clean)));
        assert_eq!(b.view().unwrap().state, done(2, 1, 0));
        assert!(!a.busy() && !b.busy() && !b.receiving());
        a.dismiss();
        assert!(a.view().is_none());
    }

    #[test]
    fn una_reunion_que_falla_no_detiene_las_demas() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        assert!(a.item_failed(B, S, "uno", true, "disco", now).is_empty());
        let out = pass(&mut a, &mut b, "dos", Landed::Added, now);
        assert_eq!(a.view().unwrap().state, done(1, 1, 1));
        // La que no llegó queda como fallida al otro lado.
        b.message(A, "Personal", said(&out).remove(0), now);
        assert_eq!(b.view().unwrap().state, done(1, 1, 1));
    }

    #[test]
    fn la_que_resulta_estar_ya_no_se_cuenta_como_pasada() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        pass(&mut a, &mut b, "uno", Landed::Already, now);
        let out = pass(&mut a, &mut b, "dos", Landed::Added, now);
        b.message(A, "Personal", said(&out).remove(0), now);
        assert_eq!(b.view().unwrap().state, done(1, 2, 0));
    }

    #[test]
    fn de_lo_pedido_solo_vale_lo_ofrecido() {
        let now = Instant::now();
        let items = vec![item("uno", &[("mic.wav", 100)])];
        let mut a = Machine::new();
        a.start(S, B, "Trabajo", now);
        a.offered(S, items.clone(), now);
        let want = vec![
            Want { id: "ajena".into(), files: vec!["mic.wav".into()] },
            Want { id: "uno".into(), files: vec!["mic.wav".into(), "../config.json".into()] },
            Want { id: "uno".into(), files: vec!["mic.wav".into()] },
        ];
        // De otro equipo o de otro traspaso no se hace caso.
        assert!(a.message("intruso", "x", MigrateMsg::Answer { session: S, accept: true, want: want.clone() }, now).is_empty());
        assert!(a.message(B, "Trabajo", MigrateMsg::Answer { session: S + 1, accept: true, want: want.clone() }, now).is_empty());
        let out = a.message(B, "Trabajo", MigrateMsg::Answer { session: S, accept: true, want }, now);
        let [Effect::SendFiles { want, .. }] = &out[..] else { panic!("{out:?}") };
        assert_eq!(want[..], [all_of(&items[0])]);
    }

    #[test]
    fn decir_que_no_no_abre_la_puerta() {
        let now = Instant::now();
        let (mut a, mut b, _) = offered(now);
        let out = b.cancel();
        assert_eq!(gate(&out), None);
        assert!(b.view().is_none());
        a.message(B, "Trabajo", said(&out).remove(0), now);
        assert_eq!(a.view().unwrap().state, State::Rejected);
    }

    #[test]
    fn sin_espacio_no_se_puede_aceptar() {
        let now = Instant::now();
        let (_, mut b, _) = offered(now);
        assert!(b.accept(S, 1, now).is_empty());
        assert_eq!(b.view().unwrap().ask.checks.missing, 1);
        assert_eq!(b.view().unwrap().state, State::Waiting);
        assert_eq!(shortage(Some(SPARE + 100), 100), 0);
        assert_eq!(shortage(Some(SPARE), 100), 100);
        assert_eq!(shortage(None, 100), 0);
        assert_eq!(shortage(Some(0), 0), 0);
        assert_eq!(shortage(Some(0), u64::MAX), u64::MAX);
    }

    #[test]
    fn lo_que_no_trae_archivos_lo_mete_el_que_recibe() {
        let now = Instant::now();
        let items = vec![item("vacia", &[])];
        let (mut a, mut b) = (Machine::new(), Machine::new());
        a.start(S, B, "Trabajo", now);
        let offer = said(&a.offered(S, items.clone(), now)).remove(0);
        b.message(A, "Personal", offer, now);
        b.checked(S, vec![all_of(&items[0])], Checks::default(), now);
        let out = b.accept(S, 0, now);
        assert!(out.iter().any(|e| matches!(e, Effect::Import { staged: None, .. })));
        let sending = a.message(B, "Trabajo", said(&out).remove(0), now);
        assert!(sending.is_empty(), "{sending:?}");
        let out = b.imported(S, "vacia", Landed::Added, now);
        assert!(out.iter().any(|e| matches!(e, Effect::Reload)));
        let out = a.message(B, "Trabajo", said(&out).remove(0), now);
        assert!(matches!(said(&out)[..], [MigrateMsg::Finished { .. }]));
    }

    #[test]
    fn si_ya_esta_todo_no_hay_nada_que_pasar() {
        let now = Instant::now();
        let items = vec![item("uno", &[("mic.wav", 100)])];
        let (mut a, mut b) = (Machine::new(), Machine::new());
        a.start(S, B, "Trabajo", now);
        let offer = said(&a.offered(S, items, now)).remove(0);
        b.message(A, "Personal", offer, now);
        b.checked(S, Vec::new(), Checks::default(), now);
        let out = b.accept(S, 0, now);
        assert_eq!(gate(&out), None);
        let out = a.message(B, "Trabajo", said(&out).remove(0), now);
        assert!(matches!(said(&out)[..], [MigrateMsg::Finished { .. }]));
        assert_eq!(a.view().unwrap().state, done(0, 1, 0));
        assert_eq!(b.view().unwrap().state, done(0, 1, 0));
    }

    #[test]
    fn un_traspaso_a_la_vez_y_volver_a_empezar_reemplaza() {
        let now = Instant::now();
        let (mut a, mut b, items) = running(now);
        assert!(!a.start(S + 1, "otro", "Otro", now));
        let offer = |session| MigrateMsg::Offer { session, items: items.clone() };
        let out = b.message("otro", "Otro", offer(S + 1), now);
        assert!(matches!(said(&out)[..], [MigrateMsg::Answer { accept: false, .. }]));
        // La misma oferta repetida se contesta igual.
        let out = b.message(A, "Personal", offer(S), now);
        assert!(matches!(said(&out)[..], [MigrateMsg::Answer { accept: true, .. }]));
        // El mismo equipo cerró Atic y empieza de nuevo.
        let out = b.message(A, "Personal", offer(S + 2), now);
        assert_eq!(gate(&out), Some(false));
        assert!(out.iter().any(|e| matches!(e, Effect::Check { session, .. } if *session == S + 2)), "{out:?}");
    }

    #[test]
    fn cortado_queda_en_pausa_y_al_volver_sigue() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        a.disconnected(B, now);
        assert_eq!(a.view().unwrap().state, State::Paused { done: 0, total: 2, bytes: 0, total_bytes: 160 });
        assert!(a.connected(B, now).is_empty());
        assert!(matches!(a.view().unwrap().state, State::Running { .. }));
        // Un aviso que no salió se manda al volver.
        b.item_received(A, S, "uno", PathBuf::from("uno"), now);
        let done = said(&b.imported(S, "uno", Landed::Added, now)).remove(0);
        b.unsent(A, done.clone(), now);
        assert!(matches!(b.view().unwrap().state, State::Paused { .. }));
        assert_eq!(said(&b.connected(A, now)), [done]);
    }

    #[test]
    fn la_oferta_se_repite_si_se_corto_esperando() {
        let now = Instant::now();
        let (mut a, _, _) = offered(now);
        a.tick(false, now);
        assert!(matches!(a.view().unwrap().state, State::Paused { .. }));
        assert!(matches!(said(&a.tick(true, now))[..], [MigrateMsg::Offer { .. }]));
    }

    #[test]
    fn cancelar_corta_en_los_dos_lados() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        let out = a.cancel();
        assert_eq!(a.view().unwrap().state, State::Cancelled);
        let out = b.message(A, "Personal", said(&out).remove(0), now);
        assert_eq!(gate(&out), Some(false));
        assert_eq!(b.view().unwrap().state, State::Cancelled);
        // Lo que alcance a llegar tarde ya no se importa.
        assert!(b.item_received(A, S, "uno", PathBuf::from("uno"), now).is_empty());
    }

    #[test]
    fn el_corte_que_llega_antes_que_el_aviso_queda_como_cancelado() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        pass(&mut a, &mut b, "uno", Landed::Added, now);
        a.item_failed(B, S, "dos", true, "el otro equipo lo canceló", now);
        a.message(B, "Trabajo", MigrateMsg::Cancel { session: S }, now);
        assert_eq!(a.view().unwrap().state, State::Cancelled);

        // Terminado entero, un aviso tardío no cambia nada.
        let (mut a, mut b, _) = running(now);
        pass(&mut a, &mut b, "uno", Landed::Added, now);
        pass(&mut a, &mut b, "dos", Landed::Added, now);
        a.message(B, "Trabajo", MigrateMsg::Cancel { session: S }, now);
        assert!(matches!(a.view().unwrap().state, State::Done { .. }));
    }

    #[test]
    fn lo_que_se_queda_pegado_se_da_por_perdido() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        assert!(a.tick(true, now + STALL - Duration::from_secs(1)).is_empty());
        let out = a.tick(true, now + STALL);
        assert!(matches!(said(&out)[..], [MigrateMsg::Finished { .. }]));
        assert_eq!(a.view().unwrap().state, done(0, 1, 2));

        // El que recibe: entró todo y el aviso de término nunca llegó.
        for id in ["uno", "dos"] {
            b.item_received(A, S, id, PathBuf::from(id), now);
            b.imported(S, id, Landed::Added, now);
        }
        assert_eq!(gate(&b.tick(true, now + NO_END)), Some(false));
        assert!(matches!(b.view().unwrap().state, State::Done { .. }));
    }

    #[test]
    fn apagar_mis_equipos_lo_deja_como_fallido() {
        let now = Instant::now();
        let (mut a, mut b, _) = running(now);
        assert!(a.awake(now) && b.awake(now));
        assert!(matches!(said(&a.stopped())[..], [MigrateMsg::Cancel { .. }]));
        assert_eq!(a.view().unwrap().state, State::Failed(Reason::Stopped));
        assert_eq!(gate(&b.stopped()), Some(false));
        assert!(!a.awake(now) && !b.awake(now) && !b.receiving());
    }

    #[test]
    fn cortado_mucho_rato_deja_dormir() {
        let now = Instant::now();
        let (mut a, _, _) = running(now);
        a.disconnected(B, now);
        assert!(a.awake(now));
        assert!(!a.awake(now + AWAKE_CUT));
    }

    /// De todo un poco, ofrecido y revisado: la tarjeta del que recibe puesta.
    fn everything_offered(now: Instant) -> (Machine, Machine, Vec<Item>) {
        let items = vec![
            item("uno", &[("mic.wav", 100)]),
            data("capturas", Kind::Captures, &[("a.png", 10), ("b.png", 20), ("c.png", 30)]),
            data("textos", Kind::Texts, &[("scratchpad.json", 1)]),
            data("tablero", Kind::Board, &[("note.json", 2)]),
            data("ajustes", Kind::Settings, &[("config.json", 3)]),
        ];
        let (mut a, mut b) = (Machine::new(), Machine::new());
        a.start(S, B, "Trabajo", now);
        let offer = said(&a.offered(S, items.clone(), now)).remove(0);
        b.message(A, "Personal", offer, now);
        // Una captura ya estaba aquí.
        let mut want: Vec<Want> = items.iter().map(all_of).collect();
        want[1].files.retain(|name| name != "c.png");
        b.checked(S, want, Checks::default(), now);
        (a, b, items)
    }

    #[test]
    fn lo_que_llega_se_cuenta_por_clase() {
        let now = Instant::now();
        let (_, b, _) = everything_offered(now);
        let ask = b.view().unwrap().ask;
        assert_eq!(ask.arriving, Tally { meetings: 1, captures: 2, texts: true, board: true, settings: true });
        assert_eq!(ask.already, Tally { captures: 1, ..Tally::default() });
        assert_eq!(ask.bytes, 100 + 10 + 20 + 1 + 2 + 3);
    }

    #[test]
    fn sin_ajustes_no_se_piden_ni_cuentan() {
        let now = Instant::now();
        let (mut a, mut b, _) = everything_offered(now);
        b.drop_settings();
        let ask = b.view().unwrap().ask;
        assert!(!ask.arriving.settings && !ask.already.settings, "{ask:?}");
        assert_eq!(ask.bytes, 133);
        let out = b.accept(S, 0, now);
        let sending = a.message(B, "Trabajo", said(&out).remove(0), now);
        let [Effect::SendFiles { want, .. }] = &sending[..] else { panic!("{sending:?}") };
        assert!(want.iter().all(|w| w.id != "ajustes"));
        assert_eq!(want.len(), 4);
    }

    #[test]
    fn el_final_dice_que_paso_y_que_fallo_de_cada_clase() {
        let now = Instant::now();
        let (mut a, mut b, _) = everything_offered(now);
        let out = b.accept(S, 0, now);
        a.message(B, "Trabajo", said(&out).remove(0), now);
        let mut last = Vec::new();
        for (id, landed) in [
            ("uno", Landed::Added),
            ("capturas", Landed::Completed),
            ("textos", Landed::Already),
            ("tablero", Landed::Failed("Flip".into())),
            ("ajustes", Landed::Completed),
        ] {
            last = pass(&mut a, &mut b, id, landed, now);
        }
        b.message(A, "Personal", said(&last).remove(0), now);
        let State::Done { passed, already, failed } = b.view().unwrap().state else { panic!() };
        assert_eq!(passed, Tally { meetings: 1, captures: 2, settings: true, ..Tally::default() });
        assert_eq!(already, Tally { captures: 1, texts: true, ..Tally::default() });
        assert_eq!(failed, Tally { board: true, ..Tally::default() });
    }

    #[test]
    fn con_flip_abierto_no_se_acepta() {
        let now = Instant::now();
        let (_, mut b, _) = everything_offered(now);
        b.rechecked(S, Checks { board_open: true, ..Checks::default() });
        assert!(b.accept(S, 0, now).is_empty());
        assert_eq!(b.view().unwrap().state, State::Waiting);
    }

    #[test]
    fn la_limpieza_automatica_mira_las_reuniones_antiguas_y_las_capturas() {
        let now = Utc::now();
        let mut old = item("vieja", &[("mic.wav", 1)]);
        old.recording.started_at = now - chrono::Duration::days(100);
        old.recording.added_at = Some(old.recording.started_at);
        let shots = data("capturas", Kind::Captures, &[("a.png", 1)]);
        // Las demás clases traen una fila de relleno: su fecha no cuenta.
        let mut texts = data("textos", Kind::Texts, &[("scratchpad.json", 1)]);
        texts.recording.started_at = now - chrono::Duration::days(100);
        let items = vec![old, item("nueva", &[]), shots, texts];
        let want: Vec<Want> = items.iter().map(all_of).collect();
        let on = Cleanup { meeting_days: 30, capture_hours: 24 };
        assert_eq!(expiring(on, &items, &want, now), (1, true));
        assert_eq!(expiring(Cleanup::default(), &items, &want, now), (0, false));
        // Sin pedir nada de eso, nada corre riesgo.
        assert_eq!(expiring(on, &items, &want[3..], now), (0, false));
    }

    #[test]
    fn el_resumen_de_lo_que_hay_para_llevar() {
        let all = vec![
            item("uno", &[("mic.wav", 100)]),
            data("capturas", Kind::Captures, &[("a.png", 10), ("a.json", 1)]),
            data("textos", Kind::Texts, &[("scratchpad.json", 2)]),
        ];
        let preview = Preview::of(&all, 7);
        assert_eq!((preview.meetings, preview.full, preview.text), (1, 100, 7));
        assert_eq!((preview.captures, preview.captures_bytes), (1, 11));
        assert_eq!((preview.texts, preview.board, preview.settings), (Some(2), None, None));
        let defaults = preview.defaults();
        assert!(!defaults.settings && preview.picks_something(&defaults));
        let only_board = Selection { meetings: None, captures: false, texts: false, board: true, settings: false };
        assert!(!preview.picks_something(&only_board));
        assert!(Preview::default().is_empty() && !preview.is_empty());
    }

    #[test]
    fn sin_reuniones_no_se_ofrece_nada() {
        let now = Instant::now();
        let mut a = Machine::new();
        a.start(S, B, "Trabajo", now);
        assert!(a.offered(S, Vec::new(), now).is_empty());
        assert_eq!(a.view().unwrap().state, done(0, 0, 0));
        assert!(!a.busy());
        a.start(S + 1, B, "Trabajo", now);
        a.prepare_failed(S + 1, Reason::Read);
        assert_eq!(a.view().unwrap().state, State::Failed(Reason::Read));
    }
}
