//! «Ver la app» (`atic_app`): un agente abre una copia aparte de la app del proyecto, le toma
//! capturas y las ve, sin tocar la que usa la persona. No hay clics ni teclado.
//!
//! - `config.rs`: `.atic/app.json` y la aprobación de la persona, sin la que nada corre.
//! - `process.rs`: el árbol de procesos de la copia (solo se señala lo que nació aquí).
//! - `web.rs` y `shot.rs`: el navegador sin ventana y las capturas.
//! - `ui.rs`: el pedido del hub, la aprobación y las miniaturas.
//!
//! Todo esto corre en hilos propios: nunca en el de la interfaz. Hay una copia por conversación,
//! que se cierra con `stop`, al cerrar la conversación o Atic, o tras un rato sin uso.

mod config;
mod process;
mod shot;
mod ui;
mod web;

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use self::config::{AppFile, Kind, Plan, Project, Vars};
use self::process::{Log, Tree};
use super::hub::{HubFault, HubReply};

/// Lo más que una llamada espera a que la copia esté lista antes de contestar cómo va: así cabe
/// en el plazo de herramienta de cualquier agente.
const WAIT: Duration = Duration::from_secs(40);
/// Cuántas copias puede haber abiertas a la vez, entre todas las conversaciones.
const MAX_SESSIONS: usize = 3;
/// Cuánta salida va en las respuestas.
const LOG_CHARS: usize = 8000;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Quién pide: lo arma la ventana a partir de la conversación (nunca de lo que diga el agente).
#[derive(Clone, Debug)]
pub(super) struct Asker {
    pub key: String,
    /// La conversación padre, si quien pide es un subagente.
    pub parent: Option<String>,
    pub title: String,
    pub cwd: PathBuf,
    /// (checkout principal, worktree) de un subagente aislado.
    pub worktree: Option<(PathBuf, PathBuf)>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Request {
    action: Action,
    #[serde(default)]
    variant: Option<String>,
    /// Web: otra ruta del mismo servidor.
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    /// Escritorio: qué ventana (0 = la más grande).
    #[serde(default)]
    window: Option<usize>,
    #[serde(default)]
    region: Option<shot::Region>,
    /// `log`: cuántas líneas.
    #[serde(default)]
    lines: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Start,
    Screenshot,
    Log,
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// Espera a que termine otra compilación.
    Queued,
    Building,
    Starting,
    Ready,
    /// El proceso terminó (para una app de terminal es lo normal).
    Exited(String),
    Failed(String),
    Stopped,
}

impl Phase {
    fn pending(&self) -> bool {
        matches!(self, Phase::Queued | Phase::Building | Phase::Starting)
    }

    fn label(&self) -> &'static str {
        match self {
            Phase::Queued => "queued",
            Phase::Building => "building",
            Phase::Starting => "starting",
            Phase::Ready => "ready",
            Phase::Exited(_) => "exited",
            Phase::Failed(_) => "failed",
            Phase::Stopped => "stopped",
        }
    }
}

struct State {
    phase: Phase,
    tree: Option<Arc<Tree>>,
    used: Instant,
}

/// La copia de una conversación.
struct Session {
    plan: Plan,
    fingerprint: u64,
    variants: Vec<String>,
    worktree: PathBuf,
    /// Su carpeta temporal (`${TMP}`).
    dir: PathBuf,
    port: u16,
    log: Arc<Log>,
    state: Mutex<State>,
    changed: Condvar,
    stopped: AtomicBool,
}

impl Session {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    fn set(&self, phase: Phase) {
        let mut state = locked(&self.state);
        if state.phase != Phase::Stopped {
            state.phase = phase;
        }
        self.changed.notify_all();
    }

    fn touch(&self) {
        locked(&self.state).used = Instant::now();
    }

    /// La fase de ahora; una lista cuyo proceso se fue deja de estarlo.
    fn phase(&self) -> Phase {
        let (phase, tree) = {
            let state = locked(&self.state);
            (state.phase.clone(), state.tree.clone())
        };
        if phase == Phase::Ready && self.plan.kind != Kind::Terminal {
            if let Some(status) = tree.and_then(|tree| tree.exit()) {
                let gone = Phase::Exited(format!("la app terminó ({status})"));
                self.set(gone.clone());
                return gone;
            }
        }
        phase
    }

    /// Espera hasta `limit` a que deje de estar en camino.
    fn wait(&self, limit: Duration) -> Phase {
        let state = locked(&self.state);
        let (state, _) = self.changed.wait_timeout_while(state, limit, |state| state.phase.pending()).unwrap_or_else(|poisoned| poisoned.into_inner());
        drop(state);
        self.phase()
    }

    /// Guarda el árbol recién lanzado; si mientras tanto pidieron cerrar, lo mata.
    fn adopt(&self, tree: Tree) -> Option<Arc<Tree>> {
        let tree = Arc::new(tree);
        let mut state = locked(&self.state);
        if self.stopped() {
            drop(state);
            tree.kill();
            return None;
        }
        state.tree = Some(tree.clone());
        Some(tree)
    }

    /// Cierra todo: procesos y carpeta temporal.
    fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        let tree = {
            let mut state = locked(&self.state);
            state.phase = Phase::Stopped;
            state.tree.take()
        };
        self.changed.notify_all();
        if let Some(tree) = tree {
            tree.kill();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

static SESSIONS: Mutex<Option<HashMap<String, Arc<Session>>>> = Mutex::new(None);
/// Una compilación a la vez entre todas las copias.
static BUILDING: Mutex<()> = Mutex::new(());
static NEXT_DIR: AtomicU64 = AtomicU64::new(1);
/// Las capturas de esta ejecución, por conversación (para su tarjeta).
static CAPTURES: Mutex<Option<HashMap<String, Vec<PathBuf>>>> = Mutex::new(None);

fn sessions<T>(with: impl FnOnce(&mut HashMap<String, Arc<Session>>) -> T) -> T {
    with(locked(&SESSIONS).get_or_insert_with(HashMap::new))
}

fn session_of(key: &str) -> Option<Arc<Session>> {
    sessions(|all| all.get(key).cloned())
}

/// Las capturas de una conversación en esta ejecución. No toca el disco.
pub(super) fn captures(key: &str) -> Vec<PathBuf> {
    locked(&CAPTURES).as_ref().and_then(|all| all.get(key).cloned()).unwrap_or_default()
}

fn remember(key: &str, path: &Path) {
    let mut all = locked(&CAPTURES);
    let list = all.get_or_insert_with(HashMap::new).entry(key.to_string()).or_default();
    list.push(path.to_path_buf());
    if list.len() > 12 {
        list.remove(0);
    }
}

/// Cierra la copia de una conversación (al cerrarla). No espera: matar toma un momento.
pub(super) fn close(key: &str) {
    ui::forget(key);
    let Some(session) = sessions(|all| all.remove(key)) else {
        return;
    };
    let _ = std::thread::Builder::new().name("atic-app-close".into()).spawn(move || session.stop());
}

/// Cierra todas las copias, antes de que Atic salga.
pub fn stop_all() {
    let all: Vec<_> = sessions(|all| all.drain().map(|(_, session)| session).collect());
    let closing: Vec<_> = all.into_iter().map(|session| std::thread::spawn(move || session.stop())).collect();
    for thread in closing {
        let _ = thread.join();
    }
}

/// Cierra las que llevan su rato sin uso.
fn start_reaper() {
    static REAPER: Once = Once::new();
    REAPER.call_once(|| {
        let _ = std::thread::Builder::new().name("atic-app-idle".into()).spawn(|| loop {
            std::thread::sleep(Duration::from_secs(20));
            let idle: Vec<_> = sessions(|all| {
                let keys: Vec<String> = all
                    .iter()
                    .filter(|(_, session)| {
                        let state = locked(&session.state);
                        !matches!(state.phase, Phase::Queued | Phase::Building) && idle_for(state.used.elapsed(), session.plan.idle_min)
                    })
                    .map(|(key, _)| key.clone())
                    .collect();
                keys.iter().filter_map(|key| all.remove(key)).collect()
            });
            for session in idle {
                tracing::info!(dir = %session.dir.display(), "atic_app: copia cerrada por inactividad");
                session.stop();
            }
        });
    });
}

fn idle_for(elapsed: Duration, idle_min: u64) -> bool {
    elapsed >= Duration::from_secs(idle_min * 60)
}

/// ¿Alguien atiende ya ese puerto en este equipo?
fn port_busy(port: u16) -> bool {
    ["127.0.0.1", "::1"].iter().any(|host| {
        let Ok(ip) = host.parse() else { return false };
        TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(200)).is_ok()
    })
}

fn free_port() -> Option<u16> {
    TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok().map(|address| address.port())
}

/// El comando de `words` en `cwd`: sin shell, con el PATH fresco y sin las variables internas de
/// Atic (sus tokens no son de la app del proyecto).
fn command(words: &[String], plan: &Plan) -> Result<Command, String> {
    let (program, args) = words.split_first().ok_or("comando vacío")?;
    let path = Path::new(program);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        plan.cwd.join(path)
    } else {
        atic_agents::exe::resolve(program).unwrap_or_else(|| path.to_path_buf())
    };
    let mut command = Command::new(resolved);
    command.args(args).current_dir(&plan.cwd);
    atic_agents::exe::apply_fresh_path(&mut command);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("ATIC_") {
            command.env_remove(name);
        }
    }
    command.envs(plan.env.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    Ok(command)
}

/// Compila (si hace falta), lanza y espera a que esté lista. Corre en su propio hilo.
fn run(session: Arc<Session>) {
    let plan = &session.plan;
    let spawn = |words: &[String]| -> Result<Option<Arc<Tree>>, String> {
        let mut command = command(words, plan)?;
        session.log.push(&format!("$ {}", words.join(" ")));
        let tree = Tree::spawn(&mut command, &session.log).map_err(|error| format!("no pude lanzar «{}»: {error}", words[0]))?;
        Ok(session.adopt(tree))
    };
    // El turno de compilación dura hasta que `run` queda lanzado: con una carpeta de
    // compilación compartida, otra copia podría compilar encima y esta abriría su binario.
    let turn = if let Some((words, timeout_s)) = &plan.build {
        let turn = loop {
            match BUILDING.try_lock() {
                Ok(turn) => break turn,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(200)),
            }
            if session.stopped() {
                return;
            }
        };
        session.set(Phase::Building);
        let tree = match spawn(words) {
            Ok(Some(tree)) => tree,
            Ok(None) => return,
            Err(error) => return session.set(Phase::Failed(error)),
        };
        let started = Instant::now();
        let status = loop {
            if let Some(status) = tree.exit() {
                break status;
            }
            if session.stopped() {
                return;
            }
            if started.elapsed() > Duration::from_secs(*timeout_s) {
                tree.kill();
                return session.set(Phase::Failed(format!("la compilación pasó de {timeout_s} s")));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        tree.kill();
        if !status.success() {
            return session.set(Phase::Failed(format!("la compilación falló ({status})")));
        }
        Some(turn)
    } else {
        None
    };
    if session.stopped() {
        return;
    }
    session.set(Phase::Starting);
    let mark = session.log.mark();
    let tree = match spawn(&plan.run) {
        Ok(Some(tree)) => tree,
        Ok(None) => return,
        Err(error) => return session.set(Phase::Failed(error)),
    };
    // Ya lanzada, tiene su binario: la espera a que esté lista no frena a las demás.
    drop(turn);
    let started = Instant::now();
    let terminal = plan.kind == Kind::Terminal;
    loop {
        if session.stopped() {
            return;
        }
        let logged = plan.ready_log.as_ref().map_or(true, |text| session.log.contains_since(mark, text));
        if let Some(status) = tree.exit() {
            // La última salida puede venir todavía por el caño.
            std::thread::sleep(Duration::from_millis(150));
            if terminal {
                return session.set(Phase::Exited(format!("terminó ({status})")));
            }
            return session.set(Phase::Failed(format!("la app terminó antes de estar lista ({status})")));
        }
        let serving = plan.ready_port.map_or(true, port_busy);
        let shown = !plan.ready_window || !atic_capture::windows::windows_of(&tree.pids()).is_empty();
        // Una de terminal sin condiciones solo está lista cuando termina (o al pasar el plazo).
        let conditions = !terminal || plan.ready_log.is_some() || plan.ready_port.is_some();
        if conditions && logged && serving && shown {
            std::thread::sleep(Duration::from_millis(plan.delay_ms));
            return session.set(Phase::Ready);
        }
        if started.elapsed() > Duration::from_secs(plan.ready_timeout_s) {
            if terminal {
                return session.set(Phase::Ready);
            }
            tree.kill();
            let missing = [(!logged, "el texto en la salida"), (!serving, "el puerto"), (!shown, "una ventana visible")];
            let missing: Vec<_> = missing.iter().filter(|(yes, _)| *yes).map(|(_, what)| *what).collect();
            return session.set(Phase::Failed(format!("no estuvo lista en {} s; faltó {}", plan.ready_timeout_s, missing.join(" y "))));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Atiende un `atic_app`. Bloquea: se llama desde un hilo propio.
pub(super) fn serve(asker: &Asker, body: Value) -> HubReply {
    let request: Request = serde_json::from_value(body).map_err(|error| HubFault::new("bad_request", format!("el cuerpo no tiene la forma esperada: {error}")))?;
    start_reaper();
    match request.action {
        Action::Stop => {
            let session = sessions(|all| all.remove(&asker.key));
            let was = session.is_some();
            if let Some(session) = session {
                session.stop();
            }
            Ok(json!({ "status": "stopped", "was_running": was }))
        }
        Action::Log => {
            let session = running(asker)?;
            let lines = request.lines.unwrap_or(80).clamp(1, 400);
            let mut answer = status_of(&session, &session.phase());
            answer["log"] = json!(session.log.tail(lines, 16_000));
            Ok(answer)
        }
        Action::Start => {
            let session = open(asker, request.variant.as_deref(), true)?;
            let phase = session.wait(WAIT);
            Ok(status_of(&session, &phase))
        }
        Action::Screenshot => screenshot(asker, request),
    }
}

fn running(asker: &Asker) -> Result<Arc<Session>, HubFault> {
    let session = session_of(&asker.key).ok_or_else(|| HubFault::new("not_found", "no hay una copia abierta en esta conversación: llama atic_app con action `start` (se cierra sola tras un rato sin uso)"))?;
    session.touch();
    Ok(session)
}

/// La copia de la conversación, aprobada y en marcha. `fresh` (un `start`) vuelve a compilar y
/// abrir una que ya estaba lista; una que todavía va en camino se deja seguir.
fn open(asker: &Asker, variant: Option<&str>, fresh: bool) -> Result<Arc<Session>, HubFault> {
    let fault = |message: String| HubFault::new("bad_request", message);
    let project = config::locate(&asker.cwd, asker.worktree.clone());
    let file = config::load(&project).map_err(fault)?;
    let fingerprint = file.fingerprint();
    let port = free_port().ok_or_else(|| HubFault::new("failed", "no hay un puerto libre"))?;
    let dir = std::env::temp_dir().join(format!("atic-app-{}-{}", std::process::id(), NEXT_DIR.fetch_add(1, Ordering::Relaxed)));
    let vars = Vars { repo: project.repo.clone(), worktree: project.worktree.clone(), tmp: dir.clone(), port };
    let plan = file.plan(variant, &vars).map_err(fault)?;
    if !config::is_trusted(&project.repo, &file) {
        ui::ask_approval(asker, project, file);
        return Err(HubFault::new(
            "needs_user",
            format!("la persona todavía no aprueba los comandos de `{}`: se lo estoy mostrando en Atic Code. No corre nada hasta que apruebe y no puedes aprobarlo tú. Sigue con lo demás o termina tu turno diciendo que falta esa aprobación", config::CONFIG_FILE),
        ));
    }
    if let Some(current) = session_of(&asker.key) {
        let same = current.plan.variant == plan.variant && current.fingerprint == fingerprint && current.worktree == project.worktree;
        if same && (current.phase().pending() || (!fresh && current.phase() == Phase::Ready)) {
            current.touch();
            return Ok(current);
        }
        sessions(|all| all.remove(&asker.key));
        current.stop();
    }
    launch(asker, &project, &file, plan, dir, port)
}

fn launch(asker: &Asker, project: &Project, file: &AppFile, plan: Plan, dir: PathBuf, port: u16) -> Result<Arc<Session>, HubFault> {
    let fault = |message: String| HubFault::new("failed", message);
    if let Some(url) = &plan.url {
        let (_, url_port) = web::local_origin(url).ok_or_else(|| fault(format!("`url` tiene que ser local y con puerto, como `http://127.0.0.1:${{PORT}}/`, no «{url}»")))?;
        if url_port != port && plan.ready_port != Some(url_port) {
            return Err(fault(format!("`url` apunta al puerto {url_port}, que no es el de este servidor: usa `${{PORT}}` o declara `ready.port`")));
        }
    }
    // Un puerto ya atendido es de otro (quizá el servidor que usa la persona): no se toca.
    if let Some(busy) = plan.ready_port.filter(|port| port_busy(*port)) {
        return Err(fault(format!("ya hay otro proceso atendiendo el puerto {busy}: usa `${{PORT}}` para que la copia tenga el suyo")));
    }
    std::fs::create_dir_all(&dir).map_err(|error| fault(format!("no pude crear la carpeta temporal: {error}")))?;
    let session = Arc::new(Session {
        fingerprint: file.fingerprint(),
        variants: file.variant_names(),
        worktree: project.worktree.clone(),
        dir,
        port,
        log: Arc::new(Log::default()),
        state: Mutex::new(State { phase: if plan.build.is_some() { Phase::Queued } else { Phase::Starting }, tree: None, used: Instant::now() }),
        changed: Condvar::new(),
        stopped: AtomicBool::new(false),
        plan,
    });
    // Cerrar (matar un árbol) toma un momento: fuera del candado.
    let added = sessions(|all| {
        let busy = all.iter().filter(|(key, other)| **key != asker.key && !matches!(other.phase(), Phase::Exited(_) | Phase::Failed(_))).count();
        (busy < MAX_SESSIONS).then(|| all.insert(asker.key.clone(), session.clone()))
    });
    match added {
        Some(Some(previous)) => previous.stop(),
        Some(None) => {}
        None => {
            session.stop();
            return Err(HubFault::new("busy", format!("ya hay {MAX_SESSIONS} copias abiertas en otras conversaciones: cierra una (action `stop`) o espera a que se cierren solas")));
        }
    }
    let runner = session.clone();
    std::thread::Builder::new().name("atic-app-run".into()).spawn(move || run(runner)).map_err(|error| fault(error.to_string()))?;
    Ok(session)
}

/// Cómo va la copia, para el agente.
fn status_of(session: &Session, phase: &Phase) -> Value {
    let plan = &session.plan;
    let mut answer = json!({ "status": phase.label(), "kind": plan.kind.as_str() });
    if !plan.variant.is_empty() {
        answer["variant"] = json!(plan.variant);
    }
    if !session.variants.is_empty() {
        answer["variants"] = json!(session.variants);
    }
    if let Some(url) = &plan.url {
        answer["url"] = json!(url);
    }
    match phase {
        Phase::Queued | Phase::Building | Phase::Starting => {
            answer["log"] = json!(session.log.tail(15, 2000));
            answer["hint"] = json!("Todavía no está lista. Llama `screenshot` (espera hasta que lo esté) o `log`; llamar `start` de nuevo no la reinicia mientras va en camino (si cambiaste el código, `stop` y `start`).");
        }
        Phase::Failed(reason) | Phase::Exited(reason) => {
            answer["reason"] = json!(reason);
            answer["log"] = json!(session.log.tail(60, LOG_CHARS));
        }
        Phase::Ready => answer["hint"] = json!("Lista. Mírala con `screenshot`; al terminar, `stop`."),
        Phase::Stopped => {}
    }
    answer
}

fn screenshot(asker: &Asker, request: Request) -> HubReply {
    let mut session = running(asker)?;
    let mut scheme = session.plan.scheme;
    if let Some(variant) = request.variant.as_deref().filter(|variant| *variant != session.plan.variant) {
        // Si solo cambia el tema del navegador, el mismo servidor sirve.
        let project = config::locate(&asker.cwd, asker.worktree.clone());
        let file = config::load(&project).map_err(|error| HubFault::new("bad_request", error))?;
        let vars = Vars { repo: project.repo.clone(), worktree: project.worktree.clone(), tmp: session.dir.clone(), port: session.port };
        let other = file.plan(Some(variant), &vars).map_err(|error| HubFault::new("bad_request", error))?;
        let same_server = session.plan.kind == Kind::Web
            && other.run == session.plan.run
            && other.env == session.plan.env
            && file.fingerprint() == session.fingerprint;
        if same_server {
            scheme = other.scheme;
        } else {
            session = open(asker, Some(variant), false)?;
            scheme = session.plan.scheme;
        }
    }
    let variant = request.variant.clone().unwrap_or_else(|| session.plan.variant.clone());
    let phase = session.wait(WAIT);
    if session.plan.kind == Kind::Terminal {
        let mut answer = status_of(&session, &phase);
        answer["log"] = json!(session.log.tail(request.lines.unwrap_or(200).clamp(1, 400), LOG_CHARS));
        answer["note"] = json!("una app de terminal no se fotografía: esta es su salida");
        return Ok(answer);
    }
    if phase != Phase::Ready {
        return Ok(status_of(&session, &phase));
    }
    let mut answer = status_of(&session, &phase);
    let image = match session.plan.kind {
        Kind::Desktop => {
            let tree = locked(&session.state).tree.clone().ok_or_else(|| HubFault::new("failed", "la copia se está cerrando"))?;
            let windows = atic_capture::windows::windows_of(&tree.pids());
            let index = request.window.unwrap_or(0);
            let window = windows.get(index).ok_or_else(|| {
                HubFault::new("unavailable", format!("la copia tiene {} ventanas visibles y pediste la {index}. Si no aparece ninguna, `run` tiene que lanzar el binario directo (no `open`, ni un lanzador que se vaya)", windows.len()))
            })?;
            let frame = atic_capture::windows::capture_owned(window.id).map_err(|error| capture_fault(&error))?;
            answer["windows"] = json!(windows.iter().enumerate().map(|(n, w)| json!({ "window": n, "title": w.title, "width": w.width, "height": w.height })).collect::<Vec<_>>());
            to_image(frame).ok_or_else(|| HubFault::new("failed", "la captura salió incompleta"))?
        }
        _ => {
            let base = session.plan.url.clone().unwrap_or_default();
            let url = web::target(&base, request.path.as_deref()).map_err(|error| HubFault::new("bad_request", error))?;
            let browser = web::find_browser().ok_or_else(|| {
                HubFault::new("unavailable", "no hay un navegador Chromium instalado (Chrome, Edge, Brave o Chromium): sin él no puedo fotografiar una app web. La variable ATIC_BROWSER apunta a otro")
            })?;
            let size = config::Size {
                width: request.width.unwrap_or(session.plan.size.width).clamp(config::MIN_SIDE, config::MAX_SIDE),
                height: request.height.unwrap_or(session.plan.size.height).clamp(config::MIN_SIDE, config::MAX_SIDE),
            };
            answer["url"] = json!(url);
            web::screenshot(&browser, &url, size, scheme, session.plan.external, &session.dir, &|| session.stopped()).map_err(|error| HubFault::new("failed", error))?
        }
    };
    let shot = shot::save(&asker.key, &variant, image, request.region).map_err(|error| HubFault::new("failed", error))?;
    remember(&asker.key, &shot.path);
    session.touch();
    if !variant.is_empty() {
        answer["variant"] = json!(variant);
    }
    answer["hint"] = json!("La captura va adjunta; la persona también la ve en el hilo.");
    answer["capture"] = json!(shot.path);
    let caption = format!("{}{} · {}×{}", if variant.is_empty() { "" } else { &variant }, if variant.is_empty() { session.plan.kind.as_str() } else { "" }, shot.width, shot.height);
    answer["images"] = json!([{ "mime": shot.mime, "data": base64::engine::general_purpose::STANDARD.encode(&shot.bytes), "caption": caption }]);
    Ok(answer)
}

fn capture_fault(error: &atic_capture::Error) -> HubFault {
    let message = match error {
        atic_capture::Error::Permission => "falta el permiso de Grabación de pantalla para esta app de Atic (Ajustes del sistema → Privacidad y seguridad). Pídele a la persona que lo active".to_string(),
        other => format!("no pude fotografiar la ventana: {other}"),
    };
    HubFault::new("unavailable", message)
}

/// El cuadro (BGRA) como imagen.
fn to_image(frame: atic_capture::Frame) -> Option<image::DynamicImage> {
    let (width, height) = (frame.width(), frame.height());
    let mut pixels = frame.bgra;
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    image::RgbaImage::from_raw(width, height, pixels).map(image::DynamicImage::ImageRgba8)
}

#[cfg(test)]
mod tests;
