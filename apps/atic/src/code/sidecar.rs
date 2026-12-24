//! El proceso del agente: `sidecar/agent.mjs`, un Node con el Claude Agent SDK (viene de la
//! referencia). Maneja todas las conversaciones y usa el `claude` instalado con la sesión del
//! usuario: nunca lee ni guarda credenciales.
//!
//! Corre como proceso propio (`--daemon`), desacoplado de la pill: cerrar la ventana, salir de
//! Atic o actualizarla no corta a los agentes, y al volver a abrir se retoman donde iban
//! (como t3code). La pill lo encuentra por `code-agent.json` en sus datos
//! (`{ port, token, pid, version }`) y se conecta por 127.0.0.1. La de desarrollo usa
//! `code-agent-dev.json`: nunca se conecta al agente de la instalada ni al revés.
//!
//! Protocolo (una línea JSON por mensaje):
//! - `{ hello: { token, client, since, persist } }` → saludo; responde
//!   `{ hello: { ok, version, pid, seq, fresh, sessions, alive } }`. Con `since` (el último
//!   `seq` visto) reenvía lo perdido; sin él manda una foto de las sesiones vivas, que llega
//!   a la vista como el evento `attached` para rearmar los chats.
//! - `{ id, method, params }` → petición; `{ id, result }` o `{ id, error }` ← respuesta.
//! - `{ event, key?, data, seq }` ← evento (streaming, permisos, fin de turno…).
//!
//! También corre los agentes ACP de Atic Code (`acp.rs`): `procSpawn { key, program, args,
//! cwd, meta }`, `procWrite { key, line }`, `procKill { key }`, y los eventos `procOut { line }`
//! y `procExit { code }`. El saludo trae `procs` (los vivos, con su `tag`, si trabajan y, en la
//! foto, sus primeras y últimas líneas). `setTag { key, tag }` guarda un JSON de la pill por
//! conversación que vuelve en la foto. Un proceso viejo no los conoce: responde error y los
//! agentes van en un tubo propio.
//!
//! Una sesión de Claude tiene un solo dueño entre los procesos de la instalada y la de
//! desarrollo (ver `agent.mjs`): si trabaja en el otro, el error trae
//! `code: "session_elsewhere"` y aquí llega marcado (`is_elsewhere`).
//!
//! Si el proceso es de otra versión (otro `agent.mjs`), se le pide `retire`: sigue atendiendo
//! hasta que nada trabaje y entonces se va; la próxima petición levanta el nuevo. Sin clientes
//! ni trabajo, se cierra solo a los 10 minutos.
//!
//! La conexión vive en un hilo propio: abrir o levantar el proceso no traba la interfaz. Las
//! respuestas llegan por un `oneshot`; los eventos, por un canal que la vista lee en su hilo.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use atic_core::MutexExt;
use futures::channel::{mpsc, oneshot};
use serde_json::{json, Value};

pub type Reply = Result<Value, String>;

/// Cierra el texto de un error con `code: "session_elsewhere"`: así se reconoce sin comparar el
/// texto. Es invisible donde el error se muestre tal cual.
const ELSEWHERE_MARK: char = '\u{2063}';

/// ¿La conversación está trabajando en otro Atic?
pub fn is_elsewhere(error: &str) -> bool {
    error.ends_with(ELSEWHERE_MARK)
}

/// El error de una respuesta del proceso del agente.
fn reply_error(message: &Value) -> String {
    if message.get("code").and_then(Value::as_str) == Some("session_elsewhere") {
        return format!("{}{ELSEWHERE_MARK}", crate::i18n::t("pill.code.elsewhere.text"));
    }
    message.get("error").and_then(Value::as_str).unwrap_or("error").to_string()
}

pub enum Incoming {
    Event { event: String, key: Option<String>, data: Value },
    /// Se cortó la conexión con el proceso: las conversaciones vivas se perdieron.
    Exit,
}

/// Lo que el hilo de la conexión hace por encargo.
enum Order {
    Call { id: u64, line: String },
    /// Conectarse si el proceso ya existe, sin levantarlo (al abrir la ventana).
    Attach,
    /// Pedirle que se cierre (si nada trabaja) y soltar la conexión.
    Shutdown,
    /// Pasarle el PATH fresco, si hay conexión (sin levantarlo).
    SetPath,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>;

pub struct Sidecar {
    outbox: Mutex<std_mpsc::Sender<Order>>,
    pending: Pending,
    next: AtomicU64,
    events: mpsc::UnboundedSender<Incoming>,
}

/// Un programa del PATH. En Windows también el PATH fresco del registro: lo que se
/// instala con Atic abierto (Node, Claude Code) se encuentra sin reiniciarla.
fn which(bin: &str) -> Option<PathBuf> {
    atic_agents::exe::resolve(bin)
}

/// El Node que corre el agente; en Windows también donde lo deja su instalador
/// (`winget`), por si el PATH todavía no lo tiene.
pub fn node_path() -> Option<PathBuf> {
    node_pick().ok()
}

/// Por qué no hay un Node que sirva: no hay ninguno, o los que hay no arrancan
/// (una librería rota tras actualizar Homebrew, p. ej.).
#[derive(Debug, PartialEq)]
pub enum NodeFault {
    Missing,
    Broken(String),
}

/// El Node que corre el agente: el primero que de verdad arranca. Que exista
/// en el PATH no basta: un Node roto se salta y se prueba el siguiente. Si
/// ninguno anda, dice si falta o si está roto.
pub fn node_pick() -> Result<PathBuf, NodeFault> {
    pick_node(&node_candidates(), node_works)
}

/// Todos los Node candidatos, en orden: los del PATH (con el fresco de
/// `exe.rs`: Homebrew, `/usr/local/bin`, el propio `~/.local/node/bin`, nvm,
/// fnm, volta…) y, en Windows, el del instalador por si el PATH aún no lo tiene.
pub fn node_candidates() -> Vec<PathBuf> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut out = atic_agents::exe::resolve_all("node");
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        let exe = dir.join("nodejs").join("node.exe");
        if exe.is_file() && !out.contains(&exe) {
            out.push(exe);
        }
    }
    out
}

/// El primer candidato que pasa `works`; `Broken` trae el detalle del último
/// que falló. Se prueban en orden: un Node roto no tapa a uno sano.
fn pick_node(candidates: &[PathBuf], works: impl Fn(&Path) -> Result<String, String>) -> Result<PathBuf, NodeFault> {
    let mut broken: Option<String> = None;
    for candidate in candidates {
        match works(candidate) {
            Ok(_) => return Ok(candidate.clone()),
            Err(detail) => broken = Some(detail),
        }
    }
    if candidates.is_empty() {
        Err(NodeFault::Missing)
    } else {
        Err(NodeFault::Broken(broken.unwrap_or_default()))
    }
}

/// Cuánto se espera a `node -v` al comprobar si un Node anda.
const NODE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Lo que dio comprobar un Node: si arranca (y su versión) o por qué no, con
/// la fecha de modificación del binario. Si se reinstala, cambia y se vuelve
/// a comprobar.
struct NodeCheck {
    mtime: Option<SystemTime>,
    ok: bool,
    detail: String,
}

static NODE_CACHE: std::sync::LazyLock<Mutex<HashMap<PathBuf, NodeCheck>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Lo guardado para `path` si su binario no cambió desde que se comprobó.
fn cached_verdict(cache: &HashMap<PathBuf, NodeCheck>, path: &Path, mtime: Option<SystemTime>) -> Option<Result<String, String>> {
    let known = cache.get(path)?;
    if known.mtime != mtime {
        return None;
    }
    Some(if known.ok { Ok(known.detail.clone()) } else { Err(known.detail.clone()) })
}

/// Comprueba que `path` arranque (`node -v`), con caché por ruta y fecha de
/// modificación: revisar cada pocos segundos no lanza procesos de más.
fn node_works(path: &Path) -> Result<String, String> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Some(verdict) = cached_verdict(&NODE_CACHE.lock_or_recover(), path, mtime) {
        return verdict;
    }
    let checked = atic_agents::exe::probe_run(path, "-v", NODE_CHECK_TIMEOUT);
    NODE_CACHE.lock_or_recover().insert(
        path.to_path_buf(),
        NodeCheck { mtime, ok: checked.is_ok(), detail: checked.as_ref().map_or_else(|e| e.clone(), |v| v.clone()) },
    );
    checked
}

/// El aviso accionable cuando el Node no arranca: en macOS suele bastar con
/// actualizarlo (`brew upgrade node`); en Windows, reinstalarlo.
fn broken_node_msg(detail: &str) -> String {
    let key = if cfg!(windows) { "pill.code.node.brokenWin" } else { "pill.code.node.brokenMac" };
    crate::i18n::tf(key, &[("error", &detail)])
}

/// `npm` junto al Node que se usa (`npm.cmd` en Windows) o, si no está ahí, el del PATH.
pub fn npm_path(node: Option<&Path>) -> Option<PathBuf> {
    node.and_then(|node| atic_agents::exe::beside_node(node, "npm")).or_else(|| which("npm"))
}

fn home() -> Option<PathBuf> {
    crate::paths::home().map(std::ffi::OsString::from).or_else(|| std::env::var_os("HOME")).map(PathBuf::from)
}

/// El binario de Claude Code: el del PATH o el del instalador nativo.
pub fn claude_path() -> Option<PathBuf> {
    which("claude").or_else(|| {
        let name = if cfg!(windows) { "claude.exe" } else { "claude" };
        home().map(|h| h.join(".local").join("bin").join(name)).filter(|p| p.is_file())
    })
}

/// El script del agente: `ATIC_CODE_SIDECAR` si está, el empaquetado junto al
/// ejecutable, o el del repositorio en desarrollo.
pub(crate) fn script_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ATIC_CODE_SIDECAR").map(PathBuf::from) {
        return Some(path);
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("sidecar").join("agent.mjs");
    bundled_script_path().or_else(|| Some(dev).filter(|p| p.is_file()))
}

/// El `agent.mjs` empaquetado: junto al exe (Windows) o en
/// `Contents/Resources` de la `.app` (macOS).
pub(crate) fn bundled_script_path() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    exe_dir
        .into_iter()
        .flat_map(|dir| [dir.join("sidecar").join("agent.mjs"), dir.join("../Resources/sidecar/agent.mjs")])
        .find(|p| p.is_file())
}

/// Dónde el proceso deja cómo encontrarlo.
fn discovery_path() -> Option<PathBuf> {
    // La pill de desarrollo tiene el suyo. Comparte los datos con la instalada, y con el mismo
    // archivo usaba el agente que lanzó la instalada (con su `agent.mjs`, y en macOS a nombre
    // de la instalada: su ícono seguía en el Dock).
    crate::paths::file(&crate::dev::build_file("code-agent.json"))
}

/// La versión de un `agent.mjs`: un hash de su contenido. Si cambia (una actualización de
/// Atic), el proceso que corre se reemplaza cuando quede libre.
fn version_of(bytes: &[u8]) -> String {
    // FNV-1a de 64 bits: estable entre ejecuciones (no como el `DefaultHasher`).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Lo que dice `code-agent.json`.
#[derive(Debug, PartialEq)]
struct Discovery {
    port: u16,
    token: String,
    pid: u32,
    version: String,
}

fn parse_discovery(text: &str) -> Option<Discovery> {
    let value: Value = serde_json::from_str(text).ok()?;
    Some(Discovery {
        port: u16::try_from(value.get("port")?.as_u64()?).ok()?,
        token: value.get("token")?.as_str()?.to_string(),
        pid: u32::try_from(value.get("pid")?.as_u64()?).ok()?,
        version: value.get("version").and_then(Value::as_str).unwrap_or_default().to_string(),
    })
}

fn read_discovery() -> Option<Discovery> {
    parse_discovery(&std::fs::read_to_string(discovery_path()?).ok()?)
}

/// Desde qué evento pedir lo perdido: solo si es el mismo proceso de la vez anterior (los
/// números de un proceso nuevo empiezan de cero); si no, una foto de sus sesiones.
fn since_for(last_pid: Option<u32>, pid: u32, last_seq: u64) -> u64 {
    if last_pid == Some(pid) {
        last_seq
    } else {
        0
    }
}

/// El proceso que corre es de otro `agent.mjs` y hay que reemplazarlo cuando quede libre.
fn should_retire(running: &str, expected: &str) -> bool {
    !expected.is_empty() && running != expected
}

fn hello_line(token: &str, client: &str, since: u64, persist: bool) -> String {
    json!({ "hello": { "token": token, "client": client, "since": since, "persist": persist } }).to_string()
}

/// `setPath` con el PATH fresco y la ruta de Claude Code, como petición sin respuesta esperada.
fn set_path_line() -> String {
    let path = atic_agents::exe::merged_path_var().map(|p| p.to_string_lossy().into_owned());
    let claude = claude_path().map(|p| p.to_string_lossy().into_owned());
    json!({ "id": 0, "method": "setPath", "params": { "path": path, "claude": claude } }).to_string()
}

/// Dónde queda lo que el agente escribe al arrancar: si muere enseguida, ahí
/// está el error real (un Node roto vuelca su `dyld` por stderr). Va junto al
/// archivo de descubrimiento y se trunca en cada arranque.
fn stderr_log_path(discovery: &Path) -> PathBuf {
    discovery.with_extension("stderr.log")
}

/// Levanta el proceso desacoplado de la pill: sin consola, en su propio grupo y fuera del Job
/// de la pill (si la pill corre en uno), para que no muera con ella. Devuelve su pid.
fn spawn_daemon(script: &Path, version: &str, discovery: &Path) -> Result<u32, String> {
    let node = match node_pick() {
        Ok(node) => node,
        Err(NodeFault::Missing) => return Err(crate::i18n::t("pill.code.sidecar.noNode").to_string()),
        Err(NodeFault::Broken(detail)) => return Err(broken_node_msg(&detail)),
    };
    let stderr_log = stderr_log_path(discovery);
    let build = |breakaway: bool| {
        let mut command = Command::new(&node);
        command
            .arg(script)
            .arg("--daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(
                std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&stderr_log)
                    .ok()
                    .map(Stdio::from)
                    .unwrap_or_else(Stdio::null),
            )
            // No en la carpeta de la pill: el instalador tiene que poder reemplazarla.
            .current_dir(std::env::temp_dir())
            .env("ATIC_SIDECAR_VERSION", version)
            .env("ATIC_SIDECAR_DISCOVERY", discovery);
        if let Some(claude) = claude_path() {
            command.env("ATIC_CLAUDE_PATH", claude);
        }
        // Con el PATH fresco: los CLI de npm que lance buscan `node` ahí.
        atic_agents::exe::apply_fresh_path(&mut command);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
            let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | if breakaway { CREATE_BREAKAWAY_FROM_JOB } else { 0 };
            command.creation_flags(flags);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let _ = breakaway;
            command.process_group(0);
        }
        command
    };
    // Un Job que no deja salir rechaza `CREATE_BREAKAWAY_FROM_JOB`: se intenta sin él.
    let mut child = build(true).spawn().or_else(|_| build(false).spawn()).map_err(|e| crate::i18n::tf("pill.code.sidecar.startFailed", &[("error", &e)]))?;
    let pid = child.id();
    // Se recoge al salir (en Unix quedaría como zombi mientras la pill viva).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// Solo un hilo levanta el proceso a la vez (Atic Code y el chat del notch lo comparten).
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Deja corriendo el proceso antes de que se abra Atic Code: el mismo «encontrar o levantar»
/// de `Link::connect`, sin saludar ni pedir nada. Bloquea hasta que el proceso anota su
/// archivo (o 20 s): va en un hilo propio. Si nadie se conecta, el proceso se cierra solo a
/// los 10 minutos. Uno de otra versión que ya corre se deja: lo reemplaza la ventana, como siempre.
pub fn warm_up() {
    if let Err(error) = ensure_running(None) {
        tracing::debug!(%error, "atic code: no se adelantó el agente");
    }
}

/// Lo de `warm_up`, también cuando lo pide Atic Code desde su proceso (`start_in_pill`). Con
/// `wanted`, solo si el `agent.mjs` de aquí es de esa versión: levantar otro haría que la
/// ventana lo retirara y lo volviera a pedir sin fin.
pub(super) fn ensure_running(wanted: Option<&str>) -> Result<(), String> {
    let script = script_path().ok_or("sin agent.mjs")?;
    let expected = std::fs::read(&script).map(|bytes| version_of(&bytes)).unwrap_or_default();
    if wanted.is_some_and(|wanted| wanted != expected) {
        return Err("el agente de la pill es de otra versión".into());
    }
    if node_path().is_none() {
        return Err("sin Node".into());
    }
    let discovery = discovery_path().ok_or("sin carpeta de datos")?;
    // Con el candado tomado todo el rato, una ventana que se abre ahora espera aquí y después
    // encuentra este proceso en el archivo, en vez de levantar otro.
    let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = read_discovery() {
        // Basta con que el puerto conteste: el proceso cierra en silencio una conexión sin saludo.
        if TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], found.port)), Duration::from_secs(2)).is_ok() {
            tracing::debug!(pid = found.pid, "atic code: el agente ya corre");
            return Ok(());
        }
    }
    let pid = spawn_daemon(&script, &expected, &discovery)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if read_discovery().is_some_and(|d| d.pid == pid) {
            tracing::info!(pid, pedido = wanted.is_some(), "atic code: agente levantado por la pill");
            return Ok(());
        }
    }
    Err(format!("el agente {pid} no anotó su archivo a tiempo"))
}

/// En macOS, que el agente lo levante la pill y no `Atic Code.app`. macOS cuenta como parte de
/// una app todo lo que ella lanzó, aunque vaya en otro grupo de procesos: con el agente a su
/// nombre, al cerrar Atic Code su ícono seguía en el Dock, y «Forzar salida» ahí mataba al
/// agente con todas las conversaciones. La pill no tiene ícono. `false` si no se pudo (Atic
/// Code sola, o una pill de otra versión): entonces lo levanta este proceso, como en Windows.
fn start_in_pill(version: &str) -> bool {
    match super::hub::start_agent_in_pill(version) {
        Some(Ok(_)) => true,
        Some(Err(fault)) => {
            tracing::warn!(error = %fault.message, "atic code: la pill no levantó el agente; lo levanta Atic Code");
            false
        }
        None => false,
    }
}

/// El agente no anotó su archivo a tiempo: se mira lo que dejó en su stderr.
/// El error real se anota entero en el log de la pill y el aviso trae las
/// primeras líneas; si no dejó nada, el mensaje genérico de antes.
fn not_ready_error(discovery: &Path) -> String {
    let log = stderr_log_path(discovery);
    let first = std::fs::read_to_string(&log)
        .ok()
        .map(|text| text.trim().chars().take(300).collect::<String>())
        .filter(|text| !text.is_empty());
    match first {
        Some(first) => {
            tracing::error!(log = %log.display(), error = %first, "atic code: el agente no arrancó");
            crate::i18n::tf("pill.code.sidecar.startFailed", &[("error", &first)])
        }
        None => crate::i18n::t("pill.code.sidecar.notReady").into(),
    }
}

/// El hilo de la conexión: la abre (o levanta el proceso), escribe lo que se pide y lanza un
/// lector por conexión.
struct Link {
    client: &'static str,
    persist: bool,
    pending: Pending,
    events: mpsc::UnboundedSender<Incoming>,
    stream: Option<TcpStream>,
    alive: Arc<AtomicBool>,
    last_seq: Arc<AtomicU64>,
    last_pid: Option<u32>,
}

impl Link {
    fn connected(&self) -> bool {
        self.stream.is_some() && self.alive.load(Ordering::SeqCst)
    }

    fn fail(&self, id: u64, error: String) {
        if let Some(reply) = self.pending.lock_or_recover().remove(&id) {
            let _ = reply.send(Err(error));
        }
    }

    /// Se conecta al proceso que corre; si no hay y `spawn`, lo levanta y espera su archivo.
    fn connect(&mut self, spawn: bool) -> Result<(), String> {
        let script = script_path().ok_or_else(|| crate::i18n::t("pill.code.sidecar.noScript").to_string())?;
        let expected = std::fs::read(&script).map(|bytes| version_of(&bytes)).unwrap_or_default();
        let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = read_discovery() {
            match self.open(&found, &expected) {
                Ok(()) => return Ok(()),
                Err(error) => tracing::debug!(%error, "atic code: el agente anotado no responde"),
            }
        }
        if !spawn {
            return Err(String::new());
        }
        let discovery = discovery_path().ok_or_else(|| crate::i18n::t("pill.code.sidecar.noScript").to_string())?;
        if start_in_pill(&expected) {
            if let Some(found) = read_discovery() {
                match self.open(&found, &expected) {
                    Ok(()) => return Ok(()),
                    Err(error) => tracing::warn!(%error, "atic code: el agente que levantó la pill no responde"),
                }
            }
        }
        let pid = spawn_daemon(&script, &expected, &discovery)?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(found) = read_discovery().filter(|d| d.pid == pid) {
                return self.open(&found, &expected);
            }
            if Instant::now() > deadline {
                return Err(not_ready_error(&discovery));
            }
        }
    }

    /// Abre la conexión, saluda y deja un lector corriendo. La foto de las sesiones llega a la
    /// vista antes que cualquier otro evento de esta conexión.
    fn open(&mut self, found: &Discovery, expected: &str) -> Result<(), String> {
        let address = SocketAddr::from(([127, 0, 0, 1], found.port));
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).map_err(|e| e.to_string())?;
        let _ = stream.set_nodelay(true);
        let since = since_for(self.last_pid, found.pid, self.last_seq.load(Ordering::SeqCst));
        writeln!(stream, "{}", hello_line(&found.token, self.client, since, self.persist)).map_err(|e| e.to_string())?;
        // La foto lee el historial de cada sesión viva: puede tardar unos segundos.
        stream.set_read_timeout(Some(Duration::from_secs(60))).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        let hello = serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("hello").cloned()).filter(|h| h.get("ok").and_then(Value::as_bool) == Some(true));
        let Some(hello) = hello else {
            return Err("saludo rechazado".into());
        };
        stream.set_read_timeout(None).map_err(|e| e.to_string())?;
        // En Windows la copia de `try_clone` no hereda el cambio: sin esto, el lector cortaba
        // la conexión tras 60 s sin eventos y los chats quedaban como detenidos.
        reader.get_ref().set_read_timeout(None).map_err(|e| e.to_string())?;
        if self.last_pid != Some(found.pid) {
            self.last_seq.store(0, Ordering::SeqCst);
        }
        if let Some(seq) = hello.get("seq").and_then(Value::as_u64) {
            self.last_seq.fetch_max(seq, Ordering::SeqCst);
        }
        self.last_pid = Some(found.pid);
        let running = hello.get("version").and_then(Value::as_str).unwrap_or_default();
        // Solo la Atic Code de verdad (la que deja sesiones) pide el reemplazo; una ventana de
        // capturas o el notch no deciden por ella.
        if self.persist && should_retire(running, expected) {
            tracing::info!(running, expected, "atic code: el agente es de otra versión; se reemplaza cuando quede libre");
            let _ = writeln!(stream, "{}", json!({ "id": 0, "method": "retire", "params": {} }));
        }
        // El proceso pudo arrancar antes de que se instalara Node, un CLI o Claude Code (y
        // sobrevive a reiniciar Atic): se le pasa el PATH fresco en cada conexión. Uno viejo
        // sin `setPath` responde error al id 0, que nadie espera.
        let _ = writeln!(stream, "{}", set_path_line());
        let _ = self.events.unbounded_send(Incoming::Event { event: "attached".into(), key: None, data: hello });

        let alive = Arc::new(AtomicBool::new(true));
        let (pending, events, last_seq, reading) = (self.pending.clone(), self.events.clone(), self.last_seq.clone(), alive.clone());
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(seq) = message.get("seq").and_then(Value::as_u64) {
                    last_seq.fetch_max(seq, Ordering::SeqCst);
                }
                if let Some(id) = message.get("id").and_then(Value::as_u64) {
                    if let Some(reply) = pending.lock_or_recover().remove(&id) {
                        let result = match message.get("error") {
                            Some(error) if !error.is_null() => Err(reply_error(&message)),
                            _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = reply.send(result);
                    }
                } else if let Some(event) = message.get("event").and_then(Value::as_str) {
                    let key = message.get("key").and_then(Value::as_str).map(str::to_string);
                    let data = message.get("data").cloned().unwrap_or(Value::Null);
                    let _ = events.unbounded_send(Incoming::Event { event: event.to_string(), key, data });
                }
            }
            reading.store(false, Ordering::SeqCst);
            for (_, reply) in pending.lock_or_recover().drain() {
                let _ = reply.send(Err(crate::i18n::t("pill.code.sidecar.stopped").into()));
            }
            let _ = events.unbounded_send(Incoming::Exit);
        });
        self.alive = alive;
        self.stream = Some(stream);
        Ok(())
    }

    fn write(&mut self, line: &str) -> std::io::Result<()> {
        let stream = self.stream.as_mut().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?;
        writeln!(stream, "{line}").and_then(|_| stream.flush())
    }

    fn close(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn run(mut self, inbox: std_mpsc::Receiver<Order>) {
        for command in inbox {
            match command {
                Order::Call { id, line } => {
                    if !self.connected() {
                        if let Err(error) = self.connect(true) {
                            self.fail(id, error);
                            continue;
                        }
                    }
                    if let Err(error) = self.write(&line) {
                        self.close();
                        self.fail(id, crate::i18n::tf("pill.code.sidecar.talkFailed", &[("error", &error)]));
                    }
                }
                Order::Attach => {
                    if !self.connected() {
                        let _ = self.connect(false);
                    }
                }
                Order::SetPath => {
                    if self.connected() {
                        let _ = self.write(&set_path_line());
                    }
                }
                Order::Shutdown => {
                    if self.connected() {
                        let _ = self.write(&json!({ "id": 0, "method": "shutdown", "params": {} }).to_string());
                    }
                }
            }
        }
        // La vista se cerró: se suelta la conexión; el proceso y sus agentes siguen.
        self.close();
    }
}

impl Sidecar {
    /// `client` separa las sesiones de cada ventana en el proceso compartido («code»,
    /// «notch»); sin `persist`, las suyas se cierran cuando se desconecta.
    pub fn new(client: &'static str, persist: bool) -> (Arc<Self>, mpsc::UnboundedReceiver<Incoming>) {
        let (events, receiver) = mpsc::unbounded();
        let (outbox, inbox) = std_mpsc::channel();
        let pending: Pending = Arc::default();
        let link = Link {
            client,
            persist,
            pending: pending.clone(),
            events: events.clone(),
            stream: None,
            alive: Arc::new(AtomicBool::new(false)),
            last_seq: Arc::new(AtomicU64::new(0)),
            last_pid: None,
        };
        // Sin hilo (el sistema no dio uno) nadie lee los encargos: `inbox` se suelta con el
        // cierre y cada `call` responde que el agente se detuvo, en vez de botar la pill.
        if let Err(error) = std::thread::Builder::new().name(format!("atic-agente-{client}")).spawn(move || link.run(inbox)) {
            tracing::error!(%error, client, "atic code: no se pudo lanzar el hilo del agente");
        }
        let sidecar = Self { outbox: Mutex::new(outbox), pending, next: AtomicU64::new(0), events };
        (Arc::new(sidecar), receiver)
    }

    /// El canal por donde llegan los eventos a la vista (ACP manda los suyos por aquí).
    pub fn events(&self) -> mpsc::UnboundedSender<Incoming> {
        self.events.clone()
    }

    /// Se conecta si el proceso ya corre (con agentes de antes de cerrar la ventana o
    /// reiniciar Atic): sus conversaciones llegan como `attached`. No lo levanta.
    pub fn reattach(&self) {
        let _ = self.outbox.lock_or_recover().send(Order::Attach);
    }

    /// Manda una petición. La respuesta llega por el `oneshot`; si no se pudo mandar, llega
    /// el error.
    pub fn call(&self, method: &str, params: Value) -> oneshot::Receiver<Reply> {
        let (reply, receiver) = oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.pending.lock_or_recover().insert(id, reply);
        let line = json!({ "id": id, "method": method, "params": params }).to_string();
        if self.outbox.lock_or_recover().send(Order::Call { id, line }).is_err() {
            if let Some(reply) = self.pending.lock_or_recover().remove(&id) {
                let _ = reply.send(Err(crate::i18n::t("pill.code.sidecar.stopped").into()));
            }
        }
        receiver
    }

    /// Le pasa al proceso el PATH fresco y la ruta de Claude Code (tras instalar Node o un
    /// CLI con Atic abierta): lo que lance después los encuentra. No lo levanta.
    pub fn refresh_path(&self) {
        let _ = self.outbox.lock_or_recover().send(Order::SetPath);
    }

    /// Le pide al proceso que se cierre si nada trabaja (p. ej. recién se instaló Claude Code
    /// y hay que levantarlo con la ruta nueva). La próxima petición levanta otro.
    pub fn shutdown(&self) {
        let _ = self.outbox.lock_or_recover().send(Order::Shutdown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_error_de_otro_atic_se_reconoce_por_su_codigo() {
        let coded = reply_error(&json!({ "id": 1, "error": "lo que sea", "code": "session_elsewhere" }));
        assert!(is_elsewhere(&coded));
        let plain = reply_error(&json!({ "id": 1, "error": "Esta conversación está trabajando en otro Atic" }));
        assert!(!is_elsewhere(&plain), "sin código no cuenta, diga lo que diga");
        assert_eq!(plain, "Esta conversación está trabajando en otro Atic");
    }

    #[test]
    fn lee_el_archivo_de_descubrimiento() {
        let found = parse_discovery(r#"{"port":51234,"token":"abc","pid":42,"version":"v1"}"#);
        assert_eq!(found, Some(Discovery { port: 51234, token: "abc".into(), pid: 42, version: "v1".into() }));
        assert_eq!(parse_discovery(r#"{"port":70000,"token":"abc","pid":42}"#), None, "puerto inválido");
        assert_eq!(parse_discovery(r#"{"token":"abc","pid":42}"#), None);
        assert_eq!(parse_discovery("roto"), None);
    }

    #[test]
    fn reanuda_por_secuencia_solo_con_el_mismo_proceso() {
        assert_eq!(since_for(Some(7), 7, 120), 120);
        assert_eq!(since_for(Some(7), 8, 120), 0, "un proceso nuevo numera desde cero");
        assert_eq!(since_for(None, 7, 0), 0, "la primera vez pide la foto");
    }

    #[test]
    fn reemplaza_el_proceso_solo_si_es_de_otra_version() {
        assert!(should_retire("aaa", "bbb"));
        assert!(!should_retire("aaa", "aaa"));
        assert!(!should_retire("aaa", ""), "sin script no se sabe: se deja");
    }

    #[test]
    fn la_version_es_estable_y_cambia_con_el_script() {
        assert_eq!(version_of(b"hola"), version_of(b"hola"));
        assert_ne!(version_of(b"hola"), version_of(b"hola!"));
        assert_eq!(version_of(b"").len(), 16);
    }

    #[test]
    fn el_saludo_lleva_token_cliente_y_secuencia() {
        let hello: Value = serde_json::from_str(&hello_line("t0k", "code", 9, true)).unwrap();
        assert_eq!(hello, json!({ "hello": { "token": "t0k", "client": "code", "since": 9, "persist": true } }));
    }

    #[test]
    fn elige_el_primer_node_que_arranca() {
        let roto = PathBuf::from("/brew/node");
        let sano = PathBuf::from("/home/.local/node/bin/node");
        let works = |p: &Path| {
            if p == sano { Ok("v22.0.0".to_string()) } else { Err("dyld: Library not loaded".to_string()) }
        };
        assert_eq!(pick_node(&[roto, sano.clone()], works), Ok(sano));
    }

    #[test]
    fn sin_candidatos_falta_y_si_fallan_todos_esta_roto() {
        let works = |_: &Path| Err::<String, String>("dyld: Library not loaded".to_string());
        assert_eq!(pick_node(&[], works), Err(NodeFault::Missing));
        let todos = [PathBuf::from("/a/node"), PathBuf::from("/b/node")];
        assert_eq!(
            pick_node(&todos, works),
            Err(NodeFault::Broken("dyld: Library not loaded".to_string())),
            "trae el detalle del último que falló"
        );
    }

    #[test]
    fn el_cache_del_node_vale_por_ruta_y_fecha() {
        let mut cache = HashMap::new();
        let path = PathBuf::from("/x/node");
        cache.insert(path.clone(), NodeCheck { mtime: None, ok: true, detail: "v22".to_string() });
        assert_eq!(cached_verdict(&cache, &path, None), Some(Ok("v22".to_string())));
        assert_eq!(
            cached_verdict(&cache, &path, Some(std::time::UNIX_EPOCH)),
            None,
            "si cambió el binario se vuelve a comprobar"
        );
        assert_eq!(cached_verdict(&cache, &PathBuf::from("/otro/node"), None), None);
        cache.insert(path.clone(), NodeCheck { mtime: None, ok: false, detail: "roto".to_string() });
        assert_eq!(cached_verdict(&cache, &path, None), Some(Err("roto".to_string())));
    }

    #[test]
    fn el_node_cacheado_no_vuelve_a_lanzarse() {
        let dir = std::env::temp_dir().join(format!("atic-node-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let falso = dir.join("node-cache-hit");
        std::fs::write(&falso, "no hace falta que ande").unwrap();
        let mtime = std::fs::metadata(&falso).and_then(|m| m.modified()).ok();
        NODE_CACHE.lock_or_recover().insert(falso.clone(), NodeCheck { mtime, ok: true, detail: "v99".to_string() });
        assert_eq!(node_works(&falso), Ok("v99".to_string()), "sale del caché sin lanzar nada");
        NODE_CACHE.lock_or_recover().remove(&falso);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
