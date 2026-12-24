//! El hub de Atic: un servidor HTTP mínimo en localhost por el que `atic-mcp` le pide cosas
//! a la pill. Lo enciende la pill al arrancar (`start`) y vive lo que vive el proceso. Escribe
//! `hub.json` (puerto, token y pid) en los datos de Atic; `atic-mcp` lo lee en cada llamada.
//! La de desarrollo escribe `hub-dev.json` (y sus `hub-sessions-dev.json` y `pill-hub-dev.json`)
//! y se lo dice por el entorno al `atic-mcp` de sus conversaciones: cada compilación, su hub.
//!
//! Dos familias de rutas:
//! - **Acciones** (`/v1/actions`, `/v1/actions/run`): las atiende el registro de
//!   `crate::actions` en el hilo de la conexión, con Atic Code abierto o no.
//! - **Delegación** (las herramientas `atic_delegate`, `atic_wait`…, para que un agente le pida
//!   a Atic Code que abra conversaciones hijas con otro agente): se reenvían a Atic Code si está
//!   enganchado (`attach_code`); sin él contestan `code_closed`.
//!
//! Hay dos clases de token. El de `hub.json` lo puede leer cualquier programa del usuario
//! (y solo del usuario: el archivo se cierra a los demás): quien lo trae es alguien de fuera
//! (`Caller::External`) y solo maneja lo que se pidió desde fuera. Cada conversación de Atic
//! Code recibe además el suyo (`session_token`, que le llega a su `atic-mcp` por el entorno):
//! con él el hub sabe qué conversación pide, sin fiarse de lo que diga el cuerpo del pedido.
//! Los de conversación se guardan en `hub-sessions.json` (solo para el usuario, escrito
//! atómico): el `atic-mcp` de una conversación sobrevive a un reinicio de la pill y sigue
//! pidiendo con el suyo, así que el mapa tiene que sobrevivir también.
//!
//! - **Transporte** (este archivo, sin GPUI): un hilo acepta conexiones y otro por
//!   conexión lee el pedido (HTTP/1.1: línea, cabeceras y cuerpo por `Content-Length`),
//!   mira de quién es el token y, si es de delegación, lo pasa como `HubCall` por el canal
//!   con que Atic Code se enganchó al hilo de su ventana.
//! - **Atic Code** (`delegate.rs`): resuelve cada `HubCall` y contesta por su `reply`.
//!   Lo que espera a un hijo (`mode: "wait"`, `/v1/wait`) contesta más tarde; la
//!   conexión espera hasta `waitS` más un margen.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use serde_json::{json, Value};

use crate::actions;

/// El tope del cuerpo de un pedido.
const MAX_BODY: usize = 1 << 20;
/// El tope de la línea de pedido y de cada cabecera, y cuántas cabeceras se leen.
const MAX_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
/// Lo que se espera a que Atic Code conteste un pedido que no espera a un hijo.
const QUICK_LIMIT: Duration = Duration::from_secs(30);
/// Lo que se espera a un hijo por defecto y como mucho (`waitS`).
pub const WAIT_DEFAULT: u64 = 600;
pub const WAIT_MAX: u64 = 3600;
/// Lo que la conexión espera de más sobre `waitS`: Atic Code contesta `timeout` antes.
const WAIT_MARGIN: u64 = 30;

/// Un error del hub: va como `{"error":{"code","message","data"?}}`.
#[derive(Debug, Clone, PartialEq)]
pub struct HubFault {
    pub code: &'static str,
    pub message: String,
    pub data: Option<Value>,
}

impl HubFault {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    /// El estado HTTP de cada código.
    pub fn status(&self) -> u16 {
        match self.code {
            "unauthorized" => 401,
            "not_found" => 404,
            "method_not_allowed" => 405,
            "not_your_child" | "depth_exceeded" | "needs_user" => 403,
            "busy" | "unavailable" => 409,
            "denied" => 403,
            "too_many_children" => 429,
            "code_closed" | "backend_unavailable" => 503,
            "internal" | "failed" => 500,
            // `bad_request`, `unknown_backend`…
            _ => 400,
        }
    }

    fn body(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = &self.data {
            error["data"] = data.clone();
        }
        json!({ "error": error })
    }
}

pub type HubReply = Result<Value, HubFault>;

/// Quién hace un pedido, según el token que trae.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// Con el token de `hub.json`: una CLI de fuera de Atic Code.
    External,
    /// Con el token de una conversación de Atic Code: su clave.
    Session(String),
}

/// Un pedido para Atic Code: quién lo hace, qué ruta, sus parámetros y por dónde contestar.
pub struct HubCall {
    pub caller: Caller,
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub body: Value,
    pub reply: mpsc::Sender<HubReply>,
}

/// El servidor encendido. Al soltarlo (`stop`, al salir la pill) deja de atender y borra
/// `hub.json` si es de este proceso.
pub struct Server {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        HUB_ON.store(false, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        remove_hub_file();
        // Despierta al hilo que acepta conexiones para que vea la marca y termine.
        let address = std::net::SocketAddr::from(([127u8, 0, 0, 1], self.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_millis(200));
    }
}

/// El servidor de este proceso, si lo encendió (`start`).
static SERVER: Mutex<Option<Server>> = Mutex::new(None);

/// Por dónde le llegan a Atic Code las rutas de delegación: el número del enganche y el canal
/// hacia su ventana. Vacío mientras Atic Code no está abierto.
static CODE: Mutex<Option<(u64, UnboundedSender<HubCall>)>> = Mutex::new(None);

/// El enganche de Atic Code al hub. Mientras viva, las rutas de delegación llegan a su ventana;
/// al soltarlo (se cierra Atic Code) se desengancha, salvo que otra ventana ya lo haya
/// reemplazado.
pub struct CodeLink {
    id: u64,
}

impl Drop for CodeLink {
    fn drop(&mut self) {
        let mut slot = CODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.as_ref().is_some_and(|(id, _)| *id == self.id) {
            *slot = None;
        }
    }
}

/// Engancha Atic Code al hub de este proceso: devuelve el enganche y el canal por donde llegan
/// los pedidos de delegación. `None` si este proceso no tiene el hub (otra pill lo tiene, o es
/// una ventana de capturas): no hay a quién atender. Si la pill no pudo encenderlo al arrancar
/// (la anterior seguía cerrándose), lo intenta de nuevo.
pub fn attach_code() -> Option<(CodeLink, UnboundedReceiver<HubCall>)> {
    if !start() {
        return None;
    }
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (calls, incoming) = unbounded();
    *CODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((id, calls));
    Some((CodeLink { id }, incoming))
}

/// ¿Hay un Atic Code enganchado que atienda la delegación?
pub fn code_attached() -> bool {
    CODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().is_some_and(|(_, calls)| !calls.is_closed())
}

/// Un token que nadie adivina: 32 bytes del generador del sistema. `None` si no los da.
fn new_token() -> Option<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Los tokens de las conversaciones: (token, clave). En memoria y en `hub-sessions.json`:
/// el de una conversación que sobrevive a la pill vuelve con ella al encender el hub
/// (y también por el `tag` del proceso del agente, `adopt_session_token`).
static SESSIONS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Si este proceso encendió el hub: solo él persiste los tokens de sesión. Una segunda
/// pill (la instalada o la de desarrollo) no enciende el suyo y no debe pisar el archivo.
static HUB_ON: AtomicBool = AtomicBool::new(false);

/// El token con que el `atic-mcp` de la conversación `key` se identifica ante el hub (el
/// mismo cada vez que se pide). `None` si el sistema no dio con qué armarlo: esa
/// conversación pide entonces como alguien de fuera.
pub fn session_token(key: &str) -> Option<String> {
    let (token, foto) = {
        let mut sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((token, _)) = sessions.iter().find(|(_, owner)| owner == key) {
            return Some(token.clone());
        }
        let token = new_token()?;
        sessions.push((token.clone(), key.to_string()));
        (token, foto_persistente(&sessions))
    };
    persistir_foto(foto);
    Some(token)
}

/// Quita el token de la conversación `key` (al cerrarla): deja de valer en memoria y en
/// `hub-sessions.json`, para que un `atic-mcp` huérfano no siga entrando como ella.
pub fn forget_session_token(key: &str) {
    let foto = {
        let mut sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let antes = sessions.len();
        sessions.retain(|(_, owner)| owner != key);
        (sessions.len() != antes).then(|| foto_persistente(&sessions))
    };
    if let Some(foto) = foto {
        persistir_foto(foto);
    }
}

/// Quita del mapa los tokens de las conversaciones que ya no existen (las que no están en
/// `alive`) y persiste el resto. Lo llama la vista tras el saludo del daemon, cuando ya se
/// sabe qué conversaciones hay: así el archivo no acumula tokens de sesiones cerradas sin
/// que esta pill las viera cerrar. En memoria poda siempre; al archivo escribe solo si
/// este proceso encendió el hub (el dueño del archivo es quien lo poda para todos).
pub fn prune_session_tokens(alive: &[String]) {
    let foto = {
        let mut sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        podar(&mut sessions, alive).then(|| foto_persistente(&sessions))
    };
    if let Some(foto) = foto {
        persistir_foto(foto);
    }
}

/// Quita de `sessions` las entradas cuya conversación no está en `alive`; `true` si cambió.
fn podar(sessions: &mut Vec<(String, String)>, alive: &[String]) -> bool {
    let antes = sessions.len();
    sessions.retain(|(_, key)| alive.iter().any(|known| known == key));
    sessions.len() != antes
}

/// Los procesos de los agentes ACP: (pid, clave de su conversación). Sirve para reconocer
/// a quien pide sin el token de su conversación (p. ej. Antigravity, que usa su propio
/// `atic` registrado a mano en vez del que le pasa Atic Code).
static AGENT_PIDS: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

/// Anota el proceso del agente de la conversación `key` (su pid propio: el que da el daemon
/// al lanzar un ACP, el del hijo local, y el de la foto al volver la pill). El pid del
/// daemon no se anota: es compartido por todas las sesiones de Claude y atribuiría pedidos
/// de una conversación nueva a una retomada.
pub fn register_agent_pid(key: &str, pid: u32) {
    let mut pids = AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    pids.retain(|(_, owner)| owner != key);
    pids.push((pid, key.to_string()));
}

/// El proceso anotado del agente de la conversación `key`.
pub fn agent_pid(key: &str) -> Option<u32> {
    AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().find(|(_, owner)| owner == key).map(|(pid, _)| *pid)
}

/// Quita el pid anotado de la conversación `key` (al cerrarla): un pid reutilizado no debe
/// atribuirle pedidos a una conversación que ya no está.
pub fn forget_agent_pid(key: &str) {
    let mut pids = AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    pids.retain(|(_, owner)| owner != key);
}

/// La conversación a la que pertenece alguno de los procesos de `chain` (un proceso y sus
/// ancestros, del más cercano al más lejano). El primer pid de la cadena que esté anotado
/// decide: si tiene dos dueños (p. ej. el proceso del daemon quedó anotado para una
/// conversación retomada y otra nueva corre bajo el mismo daemon), no se le atribuye a
/// ninguna y no se sigue subiendo — mejor «de fuera» que la conversación equivocada.
fn session_of_chain(chain: &[u32], pids: &[(u32, String)]) -> Option<String> {
    for pid in chain {
        let mut owners = pids.iter().filter(|(known, _)| known == pid).map(|(_, key)| key);
        let Some(first) = owners.next() else { continue };
        if owners.next().is_some() {
            return None;
        }
        return Some(first.clone());
    }
    None
}

/// ¿Tiene la forma de los tokens de `new_token`?
fn token_shaped(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Pone `token` como el de la conversación `key` en `sessions`; `false` si no tiene la forma
/// de un token o ya es el de otra conversación.
fn adopt_token(sessions: &mut Vec<(String, String)>, key: &str, token: &str) -> bool {
    if !token_shaped(token) || sessions.iter().any(|(known, owner)| known == token && owner != key) {
        return false;
    }
    sessions.retain(|(_, owner)| owner != key);
    sessions.push((token.to_string(), key.to_string()));
    true
}

/// Le devuelve su token a una conversación que siguió viva en el proceso del agente mientras
/// la pill se reiniciaba: su `atic-mcp` lo sigue trayendo en el entorno, y la pill lo dejó
/// guardado en ese proceso (`CodeView::sync_tag`), que solo se lo da a quien trae su token.
pub fn adopt_session_token(key: &str, token: &str) -> bool {
    let (adopted, foto) = {
        let mut sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let adopted = adopt_token(&mut sessions, key, token);
        (adopted, adopted.then(|| foto_persistente(&sessions)))
    };
    if let Some(foto) = foto {
        persistir_foto(foto);
    }
    adopted
}

/// El archivo `name` de esta compilación, junto a `hub.json`. La pill de desarrollo comparte los
/// datos con la instalada: con los mismos archivos solo una levantaba el hub, y las
/// conversaciones de la otra le pedían con un token que no conocía.
fn hub_file(name: &str) -> Option<PathBuf> {
    atic_core::AppDirs::new().ok().map(|dirs| dirs.hub_path().with_file_name(crate::dev::build_file(name)))
}

/// `hub.json`, o `hub-dev.json` en la de desarrollo.
fn hub_path() -> Option<PathBuf> {
    hub_file("hub.json")
}

/// Lo que se le suma al entorno del `atic-mcp` de cada conversación para que hable con el hub de
/// esta compilación. La publicada no suma nada: el suyo es el de siempre.
pub fn build_env() -> Option<(String, String)> {
    let path = crate::dev::is_dev_build().then(hub_path).flatten()?;
    Some(("ATIC_HUB_JSON".to_string(), path.to_string_lossy().into_owned()))
}

/// `hub-sessions.json`, junto a `hub.json`: el mapa token→conversación que sobrevive a la
/// pill, con el mismo cuidado de permisos que `hub.json`.
fn sessions_path() -> Option<PathBuf> {
    hub_file("hub-sessions.json")
}

/// El mapa de tokens como texto.
fn sessions_json(sessions: &[(String, String)]) -> String {
    let list: Vec<Value> = sessions.iter().map(|(token, key)| json!({ "key": key, "token": token })).collect();
    json!({ "sessions": list }).to_string()
}

/// El mapa de tokens desde su texto: solo entradas con forma de token, una por
/// conversación y una por token (las repetidas o mal formadas no entran).
fn sessions_from_json(text: &str) -> Vec<(String, String)> {
    let mut sessions: Vec<(String, String)> = Vec::new();
    let Some(list) = serde_json::from_str::<Value>(text).ok().and_then(|v| v.get("sessions").and_then(Value::as_array).cloned()) else {
        return sessions;
    };
    for entry in &list {
        let (Some(key), Some(token)) = (entry.get("key").and_then(Value::as_str), entry.get("token").and_then(Value::as_str)) else {
            continue;
        };
        adopt_token(&mut sessions, key, token);
    }
    sessions
}

/// Lo guardado en `hub-sessions.json`; vacío si no hay o no se puede leer.
fn read_sessions_file(path: &std::path::Path) -> Vec<(String, String)> {
    std::fs::read_to_string(path).map_or_else(|_| Vec::new(), |text| sessions_from_json(&text))
}

/// Carga en `SESSIONS` los tokens guardados en `path`: la misma carga que usa `start()`
/// al encender. Devuelve cuántos entraron.
fn load_sessions_from(path: &std::path::Path) -> usize {
    let saved = read_sessions_file(path);
    let mut sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut loaded = 0;
    for (token, key) in &saved {
        if adopt_token(&mut sessions, key, token) {
            loaded += 1;
        }
    }
    loaded
}

/// Una foto del mapa para persistirla, con su número de secuencia (tomada con el candado
/// de `SESSIONS` puesto, para que el orden de las fotos sea el orden de los cambios).
fn foto_persistente(sessions: &[(String, String)]) -> (u64, Vec<(String, String)>) {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    (SEQ.fetch_add(1, Ordering::Relaxed), sessions.to_vec())
}

/// El canal hacia el hilo que escribe `hub-sessions.json` fuera del hilo de la interfaz y
/// fuera del candado de `SESSIONS`, en orden (FIFO) y descartando fotos viejas que
/// llegaran tarde. `None` en el primer uso si no se pudo crear el hilo: se reintenta.
static PERSIST_TX: Mutex<Option<mpsc::Sender<(u64, Vec<(String, String)>)>>> = Mutex::new(None);

/// Pone la foto en la cola del hilo escritor. Solo si este proceso encendió el hub: sin
/// hub propio (otra pill delega) este mapa no manda y no se pisa el suyo. Nunca deja
/// tokens en el log (solo el error de IO).
fn persistir_foto(foto: (u64, Vec<(String, String)>)) {
    if !HUB_ON.load(Ordering::Relaxed) {
        return;
    }
    let mut slot = PERSIST_TX.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot.is_none() {
        let (tx, rx) = mpsc::channel::<(u64, Vec<(String, String)>)>();
        let spawned = std::thread::Builder::new().name("hub-sessions".into()).spawn(move || {
            let mut written = 0u64;
            for (seq, sessions) in rx {
                if seq <= written {
                    continue;
                }
                written = seq;
                let Some(path) = sessions_path() else { continue };
                if let Err(error) = write_restricted_atomic(&path, &sessions_json(&sessions)) {
                    tracing::warn!(%error, "atic code: no se pudo escribir hub-sessions.json");
                }
            }
        });
        if spawned.is_ok() {
            *slot = Some(tx);
        }
    }
    if let Some(tx) = slot.as_ref() {
        let _ = tx.send(foto);
    }
}

/// Crea `tmp` sin pisar nada (ni seguir un enlace ya plantado ahí), cerrado para los
/// demás, y le escribe `text`. `AlreadyExists` si algo ya ocupaba ese nombre.
fn write_new_restricted(tmp: &std::path::Path, text: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(tmp)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())
    }
    #[cfg(windows)]
    {
        // Primero se crea vacío y se restringe al usuario; el contenido va después de
        // eso. La ventana que queda es la de un archivo vacío sin contenido todavía.
        std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
        restrict_to_user(tmp)?;
        std::fs::write(tmp, text)
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)?.write_all(text.as_bytes())
    }
}

/// Escribe `text` en `path` sin que nadie lo vea a medias ni lo lea otro usuario: va a un
/// temporal de nombre al azar (creado con `create_new`, reintentando si ya existía algo
/// con ese nombre) en la misma carpeta, y de ahí toma el nombre de `path` de una vez.
fn write_restricted_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "hub-sessions.json".to_string());
    let mut attempt = 0;
    let tmp = loop {
        attempt += 1;
        let suffix = new_token().unwrap_or_default();
        let tmp = path.with_file_name(format!("{name}.tmp-{}-{attempt}-{suffix}", std::process::id()));
        match write_new_restricted(&tmp, text) {
            Ok(()) => break tmp,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => continue,
            Err(error) => return Err(error),
        }
    };
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

fn write_hub_file(port: u16, token: &str) {
    let Some(path) = hub_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = json!({ "port": port, "token": token, "pid": std::process::id(), "code": is_code_process() }).to_string();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let written = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path).and_then(|mut f| f.write_all(text.as_bytes()));
        if let Err(error) = written {
            tracing::warn!(%error, "atic code: no se pudo escribir hub.json");
        }
    }
    #[cfg(windows)]
    {
        // Primero vacío y cerrado a los demás usuarios; el token se escribe después.
        let written = std::fs::write(&path, "").and_then(|()| {
            if let Err(error) = restrict_to_user(&path) {
                tracing::warn!(%error, "atic code: no se pudo dejar hub.json solo para este usuario");
            }
            std::fs::write(&path, text)
        });
        if let Err(error) = written {
            tracing::warn!(%error, "atic code: no se pudo escribir hub.json");
        }
    }
    #[cfg(not(any(unix, windows)))]
    if let Err(error) = std::fs::write(&path, text) {
        tracing::warn!(%error, "atic code: no se pudo escribir hub.json");
    }
}

/// Deja el archivo con acceso solo para el usuario de este proceso: una lista de permisos
/// propia, con él como única entrada, que ya no hereda la de la carpeta (el `0o600` de Unix).
#[cfg(windows)]
fn restrict_to_user(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        AddAccessAllowedAce, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, SetFileSecurityW, SetSecurityDescriptorDacl, TokenUser, ACL, ACL_REVISION,
        DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // `SECURITY_DESCRIPTOR_REVISION` (está en otro módulo de `windows-sys`).
    const DESCRIPTOR_REVISION: u32 = 1;
    let failed = std::io::Error::last_os_error;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // Con espacio de sobra para el usuario y su SID (68 bytes a lo más) y para una lista de
    // una entrada; en `u64` y `u32` para que queden alineados.
    let mut user = [0u64; 32];
    let mut acl = [0u32; 64];
    // SAFETY: cada puntero apunta a un búfer local del tamaño que se declara y que vive hasta
    // el final de la función; el SID que devuelve `GetTokenInformation` vive dentro de `user`.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(failed());
        }
        let mut needed = 0u32;
        let read = GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), std::mem::size_of_val(&user) as u32, &mut needed);
        let error = failed();
        CloseHandle(token);
        if read == 0 {
            return Err(error);
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let list = acl.as_mut_ptr().cast::<ACL>();
        if InitializeAcl(list, std::mem::size_of_val(&acl) as u32, ACL_REVISION) == 0 || AddAccessAllowedAce(list, ACL_REVISION, FILE_ALL_ACCESS, sid) == 0 {
            return Err(failed());
        }
        let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let descriptor = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
        if InitializeSecurityDescriptor(descriptor, DESCRIPTOR_REVISION) == 0 || SetSecurityDescriptorDacl(descriptor, 1, list, 0) == 0 {
            return Err(failed());
        }
        // «Protegida»: no hereda las entradas de la carpeta.
        if SetFileSecurityW(wide.as_ptr(), DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, descriptor) == 0 {
            return Err(failed());
        }
    }
    Ok(())
}

/// ¿El `hub.json` que hay es de otra pill que sigue viva? Lo es si su puerto contesta.
fn hub_alive() -> bool {
    let Some(path) = hub_path() else { return false };
    let Some(saved) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        return false;
    };
    if saved["pid"] == json!(std::process::id()) {
        return false;
    }
    let Some(port) = saved["port"].as_u64().and_then(|p| u16::try_from(p).ok()) else {
        return false;
    };
    let address = std::net::SocketAddr::from(([127u8, 0, 0, 1], port));
    TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok()
}

/// Borra `hub.json` si es de este proceso (no el de otra pill).
fn remove_hub_file() {
    let Some(path) = hub_path() else { return };
    let ours = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| v["pid"] == json!(std::process::id()));
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

/// Enciende el hub: escucha en un puerto libre de localhost y escribe `hub.json`. Lo llama la
/// pill al arrancar; el servidor vive hasta `stop`. `true` si este proceso tiene el hub (ya lo
/// tenía o lo encendió ahora), `false` si no pudo o no le toca.
pub fn start() -> bool {
    if HUB_ON.load(Ordering::Relaxed) {
        return true;
    }
    // Una ventana para capturas (`CODE_OPEN`) no delega: si encendiera su hub, pisaría el
    // `hub.json` de la pill de verdad y al cerrarse lo borraría, y `atic_delegate` diría que
    // Atic Code no está abierto.
    if std::env::var_os("CODE_OPEN").is_some() {
        return false;
    }
    // En macOS, Atic Code es otro proceso (`Atic Code.app`) junto a la pill. La pill siempre
    // enciende su hub (las acciones viven en ella) y anota su dirección en `pill-hub.json`;
    // Atic Code enciende el suyo para la delegación y se queda con `hub.json` mientras viva,
    // reenviándole a la pill las acciones (`forward_to_pill`).
    let code_process = is_code_process();
    let alive = hub_alive();
    if alive && code_process && !hub_is_pills() {
        // Otro Atic Code (u otra pill que no es la nuestra) ya atiende: este no lo pisa.
        tracing::info!("hub: otro proceso ya tiene el hub; este no se enciende");
        return false;
    }
    if alive && !code_process && !hub_is_pills() && !hub_owner_is_code_app() {
        // Otra pill de esta misma compilación ya tiene un hub que contesta: es el suyo. Esta
        // no lo pisa (la instalada y la de desarrollo usan cada una sus archivos).
        tracing::info!("hub: otra pill ya tiene el hub; este no se enciende");
        return false;
    }
    // Los tokens de conversaciones que sobrevivieron a la pill anterior (su `atic-mcp`
    // sigue pidiendo con el suyo): se cargan al mapa antes de atender a nadie. Los que
    // resulten ser de conversaciones que ya no existen los poda la vista tras el saludo
    // del daemon (`prune_session_tokens`), cuando ya sabe cuáles hay.
    if let Some(path) = sessions_path() {
        load_sessions_from(&path);
    }
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(%error, "hub: no se pudo abrir el puerto");
            return false;
        }
    };
    let Some(port) = listener.local_addr().ok().map(|address| address.port()) else {
        return false;
    };
    let Some(token) = new_token() else {
        tracing::warn!("hub: el sistema no dio un token; no se enciende");
        return false;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (thread_token, thread_stop) = (token.clone(), stop.clone());
    let spawned = std::thread::Builder::new().name("code-hub".into()).spawn(move || {
        for stream in listener.incoming() {
            if thread_stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let token = thread_token.clone();
            // Una conexión por hilo: un `wait` largo no frena a los demás.
            let _ = std::thread::Builder::new().name("code-hub-call".into()).spawn(move || serve(stream, &token));
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "hub: no se pudo lanzar el hilo");
        return false;
    }
    if code_process || !alive {
        write_hub_file(port, &token);
    }
    if !code_process {
        if let Some(path) = pill_hub_path() {
            write_json_file(&path, port, &token);
        }
        watch_hub_file(port, token.clone(), stop.clone());
    }
    HUB_ON.store(true, Ordering::Relaxed);
    // Lo que se acuñó antes de encender el hub (`session_token` sin hub propio no
    // escribe) queda persistido ahora, junto con lo recién cargado del archivo.
    let foto = {
        let sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        foto_persistente(&sessions)
    };
    persistir_foto(foto);
    tracing::info!(port, "hub: encendido");
    *SERVER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Server { port, stop });
    true
}

/// Apaga el hub (al salir la pill): deja de atender y borra `hub.json` (y `pill-hub.json`).
pub fn stop() {
    let server = SERVER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
    drop(server);
    if let Some(path) = pill_hub_path() {
        if read_hub_json(&path).is_some_and(|saved| saved["pid"] == json!(std::process::id())) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// ¿Este proceso es `Atic Code.app` (macOS), aparte de la pill?
fn is_code_process() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::platform::is_code_app()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// `pill-hub.json`, junto a `hub.json`: el hub de la pill, donde viven las acciones.
fn pill_hub_path() -> Option<PathBuf> {
    hub_file("pill-hub.json")
}

fn read_hub_json(path: &std::path::Path) -> Option<Value> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
}

/// ¿El `hub.json` vigente es el de la pill (el mismo pid que `pill-hub.json`)?
fn hub_is_pills() -> bool {
    let (Some(hub), Some(pill)) = (hub_path().and_then(|p| read_hub_json(&p)), pill_hub_path().and_then(|p| read_hub_json(&p))) else {
        return false;
    };
    hub["pid"].is_u64() && hub["pid"] == pill["pid"]
}

/// ¿El `hub.json` vigente es de un Atic Code (otro proceso que no anotó `pill-hub.json`)
/// cuyo hub contesta? La pill que arranca con Atic Code ya abierto no lo pisa, pero sí
/// enciende el suyo para las acciones.
fn hub_owner_is_code_app() -> bool {
    hub_path().and_then(|p| read_hub_json(&p)).is_some_and(|hub| hub["code"] == json!(true))
}

/// Escribe `{port, token, pid}` con los mismos cuidados que `hub.json`.
fn write_json_file(path: &std::path::Path, port: u16, token: &str) {
    let text = json!({ "port": port, "token": token, "pid": std::process::id(), "code": is_code_process() }).to_string();
    if let Err(error) = write_restricted_atomic(path, &text) {
        tracing::warn!(%error, file = %path.display(), "hub: no se pudo escribir el archivo del hub");
    }
}

/// La pill vuelve a anotarse en `hub.json` cuando Atic Code se cierra y lo borra (o la pill
/// que lo tenía se fue): sin esto, `atic-mcp` diría que no hay Atic.
fn watch_hub_file(port: u16, token: String, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new().name("hub-watch".into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(3));
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if !hub_alive() {
                let ours = hub_path().and_then(|p| read_hub_json(&p)).is_some_and(|saved| saved["pid"] == json!(std::process::id()));
                if !ours {
                    tracing::info!(port, "hub: la pill vuelve a atender hub.json");
                    write_hub_file(port, &token);
                }
            }
        }
    });
}

/// El código de un error que llegó de la pill, como `&'static str` de `HubFault`.
fn known_code(code: &str) -> &'static str {
    const CODES: [&str; 16] = [
        "unauthorized", "not_found", "method_not_allowed", "not_your_child", "depth_exceeded", "needs_user", "busy", "unavailable",
        "denied", "too_many_children", "code_closed", "backend_unavailable", "internal", "failed", "bad_request", "unknown_backend",
    ];
    CODES.iter().find(|known| **known == code).copied().unwrap_or("failed")
}

/// Un valor para la URL (`domain`, `q`): todo lo que no es letra, número o `-_.~` va
/// como `%XX`.
fn encode_query_value(value: &str) -> String {
    value.bytes().map(|byte| if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect()
}

/// Lo que se espera a la pill en una acción: la confirmación (45 s) y la acción misma.
const FORWARD_LIMIT: Duration = Duration::from_secs(80);

/// Atic Code (otro proceso) le pasa una ruta de acciones a la pill, que es donde viven el
/// celular, la música, el portapapeles… Va con el token de la pill y quién la pidió.
/// `None` si la pill no está (Atic Code solo): entonces la atiende el registro local.
fn forward_to_pill(request: &Request, caller: &Caller) -> Option<HubReply> {
    let saved = pill_hub_path().and_then(|p| read_hub_json(&p))?;
    if saved["pid"] == json!(std::process::id()) {
        return None;
    }
    let port = saved["port"].as_u64().and_then(|p| u16::try_from(p).ok())?;
    let token = saved["token"].as_str()?.to_string();
    let address = std::net::SocketAddr::from(([127u8, 0, 0, 1], port));
    let stream = TcpStream::connect_timeout(&address, Duration::from_millis(500)).ok()?;
    let _ = stream.set_read_timeout(Some(FORWARD_LIMIT));
    let mut path = request.path.clone();
    let mut pairs: Vec<_> = request.query.iter().collect();
    pairs.sort();
    if !pairs.is_empty() {
        let query: Vec<String> = pairs.iter().map(|(k, v)| format!("{}={}", encode_query_value(k), encode_query_value(v))).collect();
        path = format!("{path}?{}", query.join("&"));
    }
    let requester = match caller {
        Caller::Session(key) => format!("session:{key}"),
        Caller::External => "external".to_string(),
    };
    let head = format!(
        "{} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nX-Atic-Requester: {requester}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        request.method,
        request.body.len()
    );
    let mut stream = stream;
    if stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&request.body)).is_err() {
        return Some(Err(HubFault::new("unavailable", "La pill de Atic no recibió el pedido.")));
    }
    let mut raw = Vec::new();
    if stream.read_to_end(&mut raw).is_err() {
        // Cortada a medias, la respuesta no sirve aunque haya empezado bien.
        return Some(Err(HubFault::new("unavailable", "La pill de Atic no contestó a tiempo.")));
    }
    Some(parse_forwarded(&raw))
}

/// Corre una acción en la pill desde Atic Code (otro proceso en macOS), por su hub. `None`
/// si este proceso es la pill (o la pill no está): entonces se corre aquí mismo.
pub(crate) fn run_action_in_pill(id: &str, input: &Value) -> Option<HubReply> {
    if !is_code_process() {
        return None;
    }
    let body = serde_json::to_vec(&json!({ "id": id, "input": input })).ok()?;
    let request = Request { method: "POST".into(), path: "/v1/actions/run".into(), query: HashMap::new(), headers: HashMap::new(), body };
    forward_to_pill(&request, &Caller::External)
}

/// Le pide a la pill que levante el agente de Atic Code (`sidecar::start_in_pill`). `None` si
/// este proceso es la pill o la pill no está.
pub(super) fn start_agent_in_pill(version: &str) -> Option<HubReply> {
    if !is_code_process() {
        return None;
    }
    let body = serde_json::to_vec(&json!({ "version": version })).ok()?;
    let request = Request { method: "POST".into(), path: "/v1/agent-start".into(), query: HashMap::new(), headers: HashMap::new(), body };
    forward_to_pill(&request, &Caller::External)
}

/// Lo que contesta la pill a `start_agent_in_pill`: espera a que el agente esté listo. No es
/// para las conversaciones, que ya corren dentro de uno.
fn start_agent(caller: &Caller, body: &Value) -> HubReply {
    if !matches!(caller, Caller::External) {
        return Err(HubFault::new("denied", "Solo Atic Code levanta su agente."));
    }
    let version = body["version"].as_str().filter(|v| !v.is_empty()).ok_or_else(|| HubFault::new("bad_request", "falta version"))?;
    super::sidecar::ensure_running(Some(version)).map(|()| json!({ "ok": true })).map_err(|error| HubFault::new("unavailable", error))
}

/// La respuesta HTTP de la pill como `HubReply`.
fn parse_forwarded(raw: &[u8]) -> HubReply {
    let text = String::from_utf8_lossy(raw);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return Err(HubFault::new("unavailable", "La pill de Atic contestó algo que no se entiende."));
    };
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(500);
    let parsed = serde_json::from_str::<Value>(body.trim());
    if status == 200 {
        return parsed.map_err(|_| HubFault::new("unavailable", "La pill de Atic contestó algo que no se entiende."));
    }
    let value = parsed.unwrap_or(Value::Null);
    let code = value["error"]["code"].as_str().unwrap_or("failed");
    let message = value["error"]["message"].as_str().unwrap_or("La acción falló en la pill de Atic.");
    Err(HubFault::new(known_code(code), message.to_string()))
}

// --- HTTP ------------------------------------------------------------------------------

/// Un pedido HTTP ya leído.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    /// Los nombres van en minúscula.
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Una línea terminada en `\n` (sin `\r\n`), con tope.
fn read_line(reader: &mut impl BufRead) -> Result<String, String> {
    let mut line = Vec::new();
    let read = reader.by_ref().take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line).map_err(|e| format!("no se pudo leer el pedido: {e}"))?;
    if read == 0 {
        return Err("conexión cerrada".into());
    }
    if line.len() > MAX_LINE {
        return Err("línea demasiado larga".into());
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| "el pedido no es UTF-8".to_string())
}

/// `%XX` y `+` de un parámetro de la URL.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match (bytes[i], hex) {
            (_, Some(byte)) => {
                out.push(byte);
                i += 3;
                continue;
            }
            (b'+', None) => out.push(b' '),
            (byte, None) => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `a=1&b=dos` → mapa.
pub fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(name), percent_decode(value))
        })
        .collect()
}

/// Lee un pedido HTTP/1.1: la línea, las cabeceras y el cuerpo por `Content-Length`.
pub fn read_request(reader: &mut impl BufRead) -> Result<Request, String> {
    let line = read_line(reader)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err("línea de pedido inválida".into());
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut headers = HashMap::new();
    loop {
        let header = read_line(reader)?;
        if header.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err("demasiadas cabeceras".into());
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = match headers.get("content-length") {
        Some(value) => value.parse::<usize>().map_err(|_| "Content-Length inválido".to_string())?,
        None => 0,
    };
    if length > MAX_BODY {
        return Err("el cuerpo es demasiado grande".into());
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|e| format!("el cuerpo llegó incompleto: {e}"))?;
    Ok(Request { method: method.to_ascii_uppercase(), path: path.to_string(), query: parse_query(query), headers, body })
}

/// El token de `Authorization: Bearer <token>`.
fn bearer(request: &Request) -> Option<&str> {
    request.headers.get("authorization").and_then(|v| v.strip_prefix("Bearer ")).map(str::trim)
}

/// Compara dos tokens sin cortar en la primera diferencia: lo que tarda no dice cuánto calzó.
fn same_token(given: &str, token: &str) -> bool {
    let (given, token) = (given.as_bytes(), token.as_bytes());
    given.len() == token.len() && given.iter().zip(token).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// De quién es el token: de fuera si es el de `hub.json` (`shared`), o de la conversación
/// que lo recibió. `None` si no es ninguno. Los mira todos, calce o no. El de `hub.json`
/// nunca pasa por el de una conversación, aunque alguien lo haya puesto como tal.
pub fn caller_of(given: &str, shared: &str, sessions: &[(String, String)]) -> Option<Caller> {
    let mut caller = None;
    for (token, key) in sessions {
        if same_token(given, token) {
            caller = Some(Caller::Session(key.clone()));
        }
    }
    if same_token(given, shared) {
        caller = Some(Caller::External);
    }
    caller
}

/// Quién hace el pedido, o `None` si su token no es de esta sesión de Atic Code.
fn identify(request: &Request, token: &str) -> Option<Caller> {
    let given = bearer(request)?;
    let sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    caller_of(given, token, &sessions)
}

/// Un pedido «de fuera» que en realidad viene de un agente que corre en una conversación
/// de Atic Code (su `atic-mcp` cuelga del proceso del agente): se le da esa conversación.
/// Solo en Unix: mira qué proceso tiene el otro extremo de la conexión (`lsof`) y sube por
/// sus padres (`ps`).
#[cfg(unix)]
fn session_of_peer(peer: SocketAddr) -> Option<String> {
    use std::process::Command;
    if AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_empty() {
        return None;
    }
    let lsof = if cfg!(target_os = "macos") { "/usr/sbin/lsof" } else { "lsof" };
    let listing = Command::new(lsof).args(["-nP", &format!("-iTCP:{}", peer.port()), "-sTCP:ESTABLISHED", "-Fp"]).output().ok()?;
    let own = std::process::id();
    let client = String::from_utf8_lossy(&listing.stdout).lines().filter_map(|line| line.strip_prefix('p')?.parse::<u32>().ok()).find(|pid| *pid != own)?;
    let mut chain = vec![client];
    while chain.len() < 16 {
        let parent = Command::new("/bin/ps").args(["-o", "ppid=", "-p", &chain[chain.len() - 1].to_string()]).output().ok()?;
        let Ok(parent) = String::from_utf8_lossy(&parent.stdout).trim().parse::<u32>() else { break };
        if parent <= 1 {
            break;
        }
        chain.push(parent);
    }
    let pids = AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    session_of_chain(&chain, &pids)
}

#[cfg(not(unix))]
fn session_of_peer(_peer: SocketAddr) -> Option<String> {
    None
}

/// Las rutas que se atienden: `Ok(true)` si la atiende Atic Code (delegación), `Ok(false)` si
/// la contesta el transporte (`health`) o el registro de acciones (`/v1/actions*`).
pub fn route(method: &str, path: &str) -> Result<bool, HubFault> {
    const GETS: [&str; 5] = ["/v1/health", "/v1/agents", "/v1/models", "/v1/sessions", "/v1/actions"];
    const POSTS: [&str; 20] = ["/v1/agent-start", "/v1/check", "/v1/actions/run", "/v1/delegate", "/v1/prompt", "/v1/wait", "/v1/cancel", "/v1/close", "/v1/permission", "/v1/spawn", "/v1/rename", "/v1/read", "/v1/health", "/v1/worktrees", "/v1/integrate", "/v1/integration", "/v1/discard", "/v1/request-test", "/v1/review", "/v1/app"];
    let known = GETS.contains(&path) || POSTS.contains(&path);
    if !known {
        return Err(HubFault::new("not_found", format!("no existe la ruta {path}")));
    }
    let allowed = match method {
        "GET" => GETS.contains(&path),
        "POST" => POSTS.contains(&path),
        _ => false,
    };
    if !allowed {
        return Err(HubFault::new("method_not_allowed", format!("{method} no vale para {path}")));
    }
    Ok(!matches!(path, "/v1/health" | "/v1/actions" | "/v1/actions/run" | "/v1/agent-start"))
}

/// Cuánto puede tardar Atic Code en contestar: lo que se espera al hijo y un margen.
pub fn answer_limit(path: &str, body: &Value) -> Duration {
    match path {
        // `spawn` contesta cuando el worktree (y su `setup`) está listo.
        "/v1/delegate" | "/v1/spawn" | "/v1/prompt" | "/v1/wait" | "/v1/check" => Duration::from_secs(wait_seconds(body) + WAIT_MARGIN),
        // `atic_app` espera a que la copia esté lista antes de contestar.
        "/v1/app" => Duration::from_secs(150),
        _ => QUICK_LIMIT,
    }
}

/// El `waitS` pedido, con su valor por defecto y su tope.
pub fn wait_seconds(body: &Value) -> u64 {
    body.get("waitS").and_then(Value::as_u64).unwrap_or(WAIT_DEFAULT).clamp(1, WAIT_MAX)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

/// La respuesta entera, lista para escribir.
pub fn response(reply: &HubReply) -> Vec<u8> {
    let (status, body) = match reply {
        Ok(value) => (200, value.to_string()),
        Err(fault) => (fault.status(), fault.body().to_string()),
    };
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reason(status),
        body.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Una conexión: lee el pedido, lo atiende (el registro de acciones, o Atic Code si es de
/// delegación) y escribe lo que conteste.
fn serve(stream: TcpStream, token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let peer = stream.peer_addr().ok();
    let mut reader = BufReader::new(&stream);
    let reply = match read_request(&mut reader) {
        Err(error) if error == "conexión cerrada" => return,
        Err(error) => Err(HubFault::new("bad_request", error)),
        Ok(request) => answer(request, token, peer),
    };
    let _ = (&stream).write_all(&response(&reply));
    let _ = (&stream).flush();
}

fn answer(request: Request, token: &str, peer: Option<SocketAddr>) -> HubReply {
    let Some(caller) = identify(&request, token) else {
        return Err(HubFault::new("unauthorized", "el token no es el de esta sesión de Atic Code"));
    };
    // Sin el token de su conversación, pero hijo del proceso de un agente de Atic Code: es de esa conversación.
    let caller = match (caller, peer) {
        (Caller::External, Some(peer)) => match session_of_peer(peer) {
            Some(key) => {
                tracing::info!(%key, "atic code: pedido sin token reconocido por el proceso de su agente");
                Caller::Session(key)
            }
            None => Caller::External,
        },
        (caller, _) => caller,
    };
    let is_action = matches!(request.path.as_str(), "/v1/actions" | "/v1/actions/run");
    // Desde Atic Code (otro proceso), las acciones las atiende la pill.
    if is_action && is_code_process() {
        if let Some(reply) = forward_to_pill(&request, &caller) {
            return reply;
        }
    }
    // Un pedido reenviado por Atic Code trae quién lo hizo; solo vale con el token de la pill
    // (`Caller::External`) y solo para acciones (la delegación no pasa por acá).
    let caller = match (&caller, request.headers.get("x-atic-requester")) {
        (Caller::External, Some(who)) if is_action => match who.strip_prefix("session:") {
            Some(key) if !key.is_empty() => Caller::Session(key.to_string()),
            _ => caller,
        },
        _ => caller,
    };
    let code = CODE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().map(|(_, calls)| calls.clone());
    dispatch(request, caller, code.as_ref(), actions::registry())
}

/// El cuerpo de un pedido como JSON (`{}` si viene vacío).
fn parse_body(request: &Request) -> Result<Value, HubFault> {
    if request.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(&request.body).map_err(|e| HubFault::new("bad_request", format!("el cuerpo no es JSON: {e}")))
}

/// Atiende un pedido ya autenticado. `code` es el canal de Atic Code, si está enganchado: sin
/// él, la delegación contesta `code_closed` y las acciones siguen funcionando.
fn dispatch(request: Request, caller: Caller, code: Option<&UnboundedSender<HubCall>>, registry: &actions::Registry) -> HubReply {
    if !route(&request.method, &request.path)? {
        if request.path == "/v1/health" {
            return Ok(json!({ "ok": true, "code": code.is_some_and(|calls| !calls.is_closed()) }));
        }
        let body = parse_body(&request)?;
        if request.path == "/v1/agent-start" {
            return start_agent(&caller, &body);
        }
        return actions::serve(registry, &request.path, &request.query, &body, &actions::Requester::from(&caller));
    }
    let body = parse_body(&request)?;
    let limit = answer_limit(&request.path, &body);
    let (reply, wait) = mpsc::channel();
    let call = HubCall { caller, method: request.method, path: request.path, query: request.query, body, reply };
    if code.map_or(true, |calls| calls.unbounded_send(call).is_err()) {
        return Err(code_closed());
    }
    wait.recv_timeout(limit).unwrap_or_else(|_| Err(HubFault::new("internal", "Atic Code no respondió a tiempo")))
}

/// El error de las rutas de delegación cuando Atic Code no está abierto.
fn code_closed() -> HubFault {
    HubFault::new("code_closed", "Atic Code no está abierto: ábrelo para delegar.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_que_se_retiene_un_pedido_de_fuera_calza_con_atic_mcp() {
        // `atic-mcp` (`RETENCION_EXTERNA_S` en `crates/atic-mcp/src/hub_client.rs`)
        // espera esto a un `delegate` sin `wait` pedido con el token de `hub.json`:
        // si cambia aquí, cambia allá, o el cliente corta antes y el subagente queda
        // creado con «error sending request».
        assert_eq!(answer_limit("/v1/delegate", &serde_json::json!({})), Duration::from_secs(600 + 30));
    }

    #[test]
    fn un_proceso_hijo_se_reconoce_por_el_de_su_agente() {
        let pids = vec![(100, "c1".to_string()), (200, "c2".to_string())];
        // `atic-mcp` (500) cuelga de `serve` (150), que cuelga del agente (100).
        assert_eq!(session_of_chain(&[500, 150, 100, 7], &pids), Some("c1".to_string()));
        // El más cercano gana.
        assert_eq!(session_of_chain(&[500, 200, 100], &pids), Some("c2".to_string()));
        assert_eq!(session_of_chain(&[500, 7], &pids), None);
        register_agent_pid("prueba-pid", 424242);
        register_agent_pid("prueba-pid", 424243);
        let known = AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().filter(|(_, key)| key == "prueba-pid").count();
        assert_eq!(known, 1, "un pid nuevo reemplaza al anterior de la misma conversación");
    }

    fn read(text: &str) -> Result<Request, String> {
        read_request(&mut std::io::Cursor::new(text.as_bytes().to_vec()))
    }

    #[test]
    fn un_pedido_http_se_lee_entero() {
        let body = r#"{"text":"hola"}"#;
        let raw = format!("POST /v1/delegate HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer abc\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let request = read(&raw).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/delegate");
        assert_eq!(request.headers["content-type"], "application/json");
        assert_eq!(request.body, body.as_bytes());
        assert_eq!(bearer(&request), Some("abc"));
    }

    #[test]
    fn un_get_trae_su_consulta_y_no_tiene_cuerpo() {
        let request = read("GET /v1/models?backend=codex&x=a%20b+c HTTP/1.1\r\nauthorization: Bearer t\r\n\r\n").unwrap();
        assert_eq!(request.path, "/v1/models");
        assert_eq!(request.query["backend"], "codex");
        assert_eq!(request.query["x"], "a b c");
        assert!(request.body.is_empty());
        assert_eq!(bearer(&request), Some("t"));
    }

    #[test]
    fn los_pedidos_rotos_se_rechazan() {
        assert!(read("").is_err());
        assert!(read("GET\r\n\r\n").is_err());
        assert!(read("POST /v1/wait HTTP/1.1\r\nContent-Length: diez\r\n\r\n").is_err());
        // El cuerpo anuncia más de lo que llega.
        assert!(read("POST /v1/wait HTTP/1.1\r\nContent-Length: 10\r\n\r\n{}").is_err());
        let huge = format!("POST /v1/wait HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert!(read(&huge).is_err());
        // Sin token, o con otro esquema, no pasa.
        let request = read("GET /v1/agents HTTP/1.1\r\nAuthorization: Basic abc\r\n\r\n").unwrap();
        assert_eq!(bearer(&request), None);
        assert_eq!(identify(&request, "abc"), None);
    }

    #[test]
    fn las_rutas_conocidas_y_sus_metodos() {
        assert_eq!(route("GET", "/v1/health"), Ok(false));
        assert_eq!(route("GET", "/v1/agents"), Ok(true));
        assert_eq!(route("GET", "/v1/sessions"), Ok(true));
        assert_eq!(route("POST", "/v1/delegate"), Ok(true));
        assert_eq!(route("POST", "/v1/permission"), Ok(true));
        assert_eq!(route("POST", "/v1/worktrees"), Ok(true));
        assert_eq!(route("POST", "/v1/integrate"), Ok(true));
        assert_eq!(route("POST", "/v1/integration"), Ok(true));
        assert_eq!(route("POST", "/v1/discard"), Ok(true));
        assert_eq!(route("POST", "/v1/request-test"), Ok(true));
        assert_eq!(route("GET", "/v1/request-test").unwrap_err().code, "method_not_allowed");
        assert_eq!(route("POST", "/v1/app"), Ok(true));
        assert_eq!(route("POST", "/v1/check"), Ok(true));
        // El registro de acciones y la salud los contesta el transporte, no Atic Code.
        assert_eq!(route("GET", "/v1/actions"), Ok(false));
        assert_eq!(route("POST", "/v1/actions/run"), Ok(false));
        assert_eq!(route("POST", "/v1/agent-start"), Ok(false));
        assert_eq!(route("GET", "/v1/actions/run").unwrap_err().code, "method_not_allowed");
        assert_eq!(route("POST", "/v1/actions").unwrap_err().code, "method_not_allowed");
        assert_eq!(route("GET", "/v1/nada").unwrap_err().code, "not_found");
        assert_eq!(route("GET", "/v1/delegate").unwrap_err().code, "method_not_allowed");
        assert_eq!(route("DELETE", "/v1/agents").unwrap_err().status(), 405);
    }

    #[test]
    fn la_espera_tiene_tope_y_margen() {
        assert_eq!(wait_seconds(&json!({})), WAIT_DEFAULT);
        assert_eq!(wait_seconds(&json!({ "waitS": 90 })), 90);
        assert_eq!(wait_seconds(&json!({ "waitS": 99999 })), WAIT_MAX);
        assert_eq!(answer_limit("/v1/wait", &json!({ "waitS": 60 })), Duration::from_secs(60 + WAIT_MARGIN));
        assert_eq!(answer_limit("/v1/cancel", &json!({ "waitS": 60 })), QUICK_LIMIT);
    }

    #[test]
    fn la_respuesta_lleva_largo_y_cierra() {
        let ok = String::from_utf8(response(&Ok(json!({ "ok": true })))).unwrap();
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(ok.contains("Content-Type: application/json\r\n"));
        assert!(ok.contains("Content-Length: 11\r\n"));
        assert!(ok.contains("Connection: close\r\n"));
        assert!(ok.ends_with("\r\n\r\n{\"ok\":true}"));
        let fault = String::from_utf8(response(&Err(HubFault::new("too_many_children", "basta")))).unwrap();
        assert!(fault.starts_with("HTTP/1.1 429 "));
        assert!(fault.ends_with(r#"{"error":{"code":"too_many_children","message":"basta"}}"#));
    }

    #[test]
    fn el_token_es_largo_y_distinto() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn el_token_dice_quien_pide() {
        let sessions = vec![("tok-c1".to_string(), "c1".to_string()), ("tok-c2".to_string(), "c2".to_string())];
        assert_eq!(caller_of("compartido", "compartido", &sessions), Some(Caller::External));
        assert_eq!(caller_of("tok-c2", "compartido", &sessions), Some(Caller::Session("c2".into())));
        // Ni un prefijo, ni uno más largo, ni la clave de la conversación sirven de token.
        assert_eq!(caller_of("tok-c", "compartido", &sessions), None);
        assert_eq!(caller_of("tok-c11", "compartido", &sessions), None);
        assert_eq!(caller_of("c1", "compartido", &sessions), None);
        assert_eq!(caller_of("", "compartido", &sessions), None);
    }

    #[test]
    fn cada_conversacion_tiene_su_token_y_lo_conserva() {
        let (a, b) = (session_token("prueba-a").unwrap(), session_token("prueba-b").unwrap());
        assert_ne!(a, b);
        assert_eq!(session_token("prueba-a").unwrap(), a);
        let sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        assert_eq!(caller_of(&a, "compartido", &sessions), Some(Caller::Session("prueba-a".into())));
        assert_eq!(caller_of(&b, "compartido", &sessions), Some(Caller::Session("prueba-b".into())));
    }

    #[test]
    fn una_conversacion_que_siguio_viva_recupera_su_token() {
        let token = "ab".repeat(32);
        let mut sessions = vec![("0".repeat(64), "c1".to_string())];
        assert!(adopt_token(&mut sessions, "c2", &token));
        assert_eq!(caller_of(&token, "compartido", &sessions), Some(Caller::Session("c2".into())));
        // Reemplaza al que la conversación tuviera en esta ejecución, y repetirlo no lo duplica.
        assert!(adopt_token(&mut sessions, "c1", &"cd".repeat(32)));
        assert!(adopt_token(&mut sessions, "c1", &"cd".repeat(32)));
        assert_eq!(caller_of(&"0".repeat(64), "compartido", &sessions), None);
        assert_eq!(sessions.len(), 2);
        // Ni el token de otra conversación ni algo que no es un token.
        assert!(!adopt_token(&mut sessions, "c3", &token));
        assert!(!adopt_token(&mut sessions, "c3", "corto"));
        assert!(!adopt_token(&mut sessions, "c3", &"zz".repeat(32)));
        assert_eq!(sessions.len(), 2);
    }

    #[test]
    fn el_token_de_hub_json_nunca_es_el_de_una_conversacion() {
        let shared = "ef".repeat(32);
        let mut sessions = Vec::new();
        assert!(adopt_token(&mut sessions, "c1", &shared));
        assert_eq!(caller_of(&shared, &shared, &sessions), Some(Caller::External));
    }

    #[test]
    fn los_tokens_persisten_y_se_reconocen_tras_reiniciar() {
        let path = std::env::temp_dir().join(format!("atic-hub-sessions-{}-{}.json", std::process::id(), "reinicio"));
        let _ = std::fs::remove_file(&path);
        let (viva, muerta) = ("prueba-viva", "prueba-muerta");
        let (tok1, tok2) = ("aa".repeat(32), "bb".repeat(32));
        let antes = vec![(tok1.clone(), viva.to_string()), (tok2.clone(), muerta.to_string())];
        write_restricted_atomic(&path, &sessions_json(&antes)).unwrap();
        // Una pill nueva: la misma carga que usa `start()` mete los dos en el mapa.
        assert_eq!(load_sessions_from(&path), 2);
        let sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        assert_eq!(caller_of(&tok1, "compartido", &sessions), Some(Caller::Session(viva.into())));
        assert_eq!(caller_of(&tok2, "compartido", &sessions), Some(Caller::Session(muerta.into())));
        // Tras el saludo, la poda (el núcleo de `prune_session_tokens`) deja solo a la
        // conversación que existe. Sobre una copia: podar el mapa global aquí borraría
        // los tokens que otros tests paralelos acuñaron.
        let mut recargados = read_sessions_file(&path);
        assert!(podar(&mut recargados, &[viva.to_string()]));
        assert_eq!(caller_of(&tok1, "compartido", &recargados), Some(Caller::Session(viva.into())));
        assert_eq!(caller_of(&tok2, "compartido", &recargados), None);
        assert!(!podar(&mut recargados, &[viva.to_string()]));
        forget_session_token(viva);
        forget_session_token(muerta);
        // El compartido, aunque quede guardado como de sesión, sigue siendo de fuera.
        let shared = "ef".repeat(32);
        let con_el_compartido = vec![(shared.clone(), "c1".to_string())];
        write_restricted_atomic(&path, &sessions_json(&con_el_compartido)).unwrap();
        assert_eq!(caller_of(&shared, &shared, &read_sessions_file(&path)), Some(Caller::External));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn al_archivo_entra_solo_lo_que_es_token() {
        let text = json!({ "sessions": [
            { "key": "c1", "token": "aa".repeat(32) },
            { "key": "c2", "token": "corto" },
            { "key": "c3", "token": "aa".repeat(32) },
            { "key": "c1", "token": "bb".repeat(32) },
            { "token": "cc".repeat(32) },
            "nada"
        ] })
        .to_string();
        let sessions = sessions_from_json(&text);
        // El primero vale; el token repetido es de otra conversación y la clave repetida reemplaza.
        assert_eq!(sessions, vec![("bb".repeat(32), "c1".to_string())]);
        assert!(sessions_from_json("no es json").is_empty());
        assert!(sessions_from_json("{}").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn el_archivo_de_tokens_queda_solo_para_el_usuario() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("atic-hub-sessions-{}-{}.json", std::process::id(), "permisos"));
        // Aunque ya existiera abierto para otros, la escritura atómica lo reemplaza cerrado.
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_restricted_atomic(&path, "{}").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn un_enlace_plantado_no_se_sigue_al_escribir() {
        let dir = std::env::temp_dir().join(format!("atic-hub-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victima.txt");
        std::fs::write(&victim, "original").unwrap();
        // Un temporal ya ocupado por un enlace a otro archivo: `create_new` no lo sigue.
        let planted = dir.join("temporal");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        let error = write_new_restricted(&planted, "token-que-no-debia-escribirse").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
        // Y si el destino mismo es un enlace, el `rename` lo reemplaza a él, no a su blanco.
        let dest = dir.join("hub-sessions.json");
        std::os::unix::fs::symlink(&victim, &dest).unwrap();
        write_restricted_atomic(&dest, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
        assert!(!dest.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "{}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn un_pid_de_dos_conversaciones_no_se_atribuye() {
        // El pid del daemon lo comparten las sesiones de Claude retomadas: con dos dueños
        // no se le da a ninguna; el pid propio de un agente sí sigue valiendo.
        let pids = vec![(100, "c1".to_string()), (100, "c2".to_string()), (200, "c3".to_string())];
        assert_eq!(session_of_chain(&[500, 100], &pids), None);
        assert_eq!(session_of_chain(&[500, 200, 100], &pids), Some("c3".to_string()));
    }

    #[test]
    fn un_pid_ambiguo_en_la_cadena_corta_la_busqueda() {
        // Una conversación nueva bajo el mismo daemon (pid 100, ya anotado para la
        // retomada): su pedido no se le atribuye a la retomada, y la búsqueda no sigue
        // subiendo hasta el pid propio de otro agente más arriba (200).
        let pids = vec![(100, "retomada".to_string()), (100, "nueva".to_string()), (200, "otro-agente".to_string())];
        assert_eq!(session_of_chain(&[500, 100], &pids), None);
        assert_eq!(session_of_chain(&[500, 100, 200], &pids), None);
        // Y sin el pid ambiguo en el camino, el propio sí vale.
        assert_eq!(session_of_chain(&[500, 200, 100], &pids), Some("otro-agente".to_string()));
    }

    #[test]
    fn cerrar_una_conversacion_le_quita_su_token_y_su_pid() {
        let token = session_token("prueba-cierre").unwrap();
        register_agent_pid("prueba-cierre", 424244);
        forget_session_token("prueba-cierre");
        forget_agent_pid("prueba-cierre");
        let sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        assert_eq!(caller_of(&token, "compartido", &sessions), None);
        let pids = AGENT_PIDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        assert!(pids.iter().all(|(_, key)| key != "prueba-cierre"));
    }

    #[cfg(windows)]
    #[test]
    fn el_archivo_queda_solo_para_el_usuario() {
        let path = std::env::temp_dir().join(format!("atic-hub-acl-{}.json", std::process::id()));
        std::fs::write(&path, "").unwrap();
        restrict_to_user(&path).unwrap();
        // El dueño lo sigue leyendo y escribiendo.
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn los_tokens_se_comparan_enteros() {
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "abd"));
        assert!(!same_token("abc", "abcd"));
        assert!(!same_token("", "abc"));
    }

    fn request(method: &str, path: &str, body: &str) -> Request {
        Request { method: method.to_string(), path: path.to_string(), query: HashMap::new(), headers: HashMap::new(), body: body.as_bytes().to_vec() }
    }

    fn apagada() -> Result<(), String> {
        Err("no hay celular conectado".to_string())
    }

    fn registry_con_una_apagada() -> actions::Registry {
        actions::Registry::new(vec![actions::Action {
            id: "prueba.apagada",
            title: "Apagada",
            description: "Una acción que no se puede usar ahora",
            input: json!({ "type": "object", "properties": {} }),
            risk: actions::Risk::Read,
            available: apagada,
            run: |input, _| Ok(input),
        }])
    }

    #[test]
    fn la_respuesta_reenviada_por_la_pill_se_entiende() {
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        assert_eq!(parse_forwarded(ok), Ok(json!({ "ok": true })));
        let denied = b"HTTP/1.1 403 Forbidden\r\n\r\n{\"error\":{\"code\":\"denied\",\"message\":\"no\"}}";
        let fault = parse_forwarded(denied).unwrap_err();
        assert_eq!((fault.code, fault.message.as_str()), ("denied", "no"));
        assert_eq!(parse_forwarded(b"basura").unwrap_err().code, "unavailable");
        assert_eq!(known_code("algo_raro"), "failed");
        assert_eq!(encode_query_value("a b/ñ"), "a%20b%2F%C3%B1");
    }

    #[test]
    fn sin_atic_code_la_delegacion_contesta_code_closed() {
        let registry = registry_con_una_apagada();
        let delegacion = [
            ("GET", "/v1/agents"),
            ("GET", "/v1/models"),
            ("GET", "/v1/sessions"),
            ("POST", "/v1/delegate"),
            ("POST", "/v1/prompt"),
            ("POST", "/v1/wait"),
            ("POST", "/v1/cancel"),
            ("POST", "/v1/close"),
            ("POST", "/v1/permission"),
            ("POST", "/v1/spawn"),
            ("POST", "/v1/rename"),
            ("POST", "/v1/read"),
            ("POST", "/v1/worktrees"),
            ("POST", "/v1/integrate"),
            ("POST", "/v1/integration"),
            ("POST", "/v1/discard"),
            ("POST", "/v1/request-test"),
            ("POST", "/v1/review"),
            ("POST", "/v1/check"),
        ];
        for (method, path) in delegacion {
            let fault = dispatch(request(method, path, "{}"), Caller::External, None, &registry).unwrap_err();
            assert_eq!(fault.code, "code_closed", "{method} {path}");
            assert_eq!(fault.message, "Atic Code no está abierto: ábrelo para delegar.");
            assert_eq!(fault.status(), 503);
        }
        // Un Atic Code que ya soltó su canal (se cerró) cuenta igual que ninguno.
        let (calls, incoming) = unbounded::<HubCall>();
        drop(incoming);
        let fault = dispatch(request("GET", "/v1/agents", ""), Caller::External, Some(&calls), &registry).unwrap_err();
        assert_eq!(fault.code, "code_closed");
        // La salud sigue contestando, y dice si Atic Code está.
        assert_eq!(dispatch(request("GET", "/v1/health", ""), Caller::External, None, &registry), Ok(json!({ "ok": true, "code": false })));
        assert_eq!(dispatch(request("GET", "/v1/health", ""), Caller::External, Some(&calls), &registry), Ok(json!({ "ok": true, "code": false })));
    }

    #[test]
    fn con_atic_code_enganchado_la_delegacion_le_llega_con_quien_pide() {
        let registry = registry_con_una_apagada();
        let (calls, mut incoming) = unbounded::<HubCall>();
        let atic_code = std::thread::spawn(move || {
            use futures::StreamExt;
            let call = futures::executor::block_on(incoming.next()).unwrap();
            let seen = json!({ "path": call.path, "caller": format!("{:?}", call.caller), "body": call.body });
            let _ = call.reply.send(Ok(seen));
        });
        // Mientras su ventana escucha, la salud dice que Atic Code está.
        assert_eq!(dispatch(request("GET", "/v1/health", ""), Caller::External, Some(&calls), &registry), Ok(json!({ "ok": true, "code": true })));
        let caller = Caller::Session("c1".to_string());
        let reply = dispatch(request("POST", "/v1/prompt", r#"{"text":"hola"}"#), caller, Some(&calls), &registry).unwrap();
        atic_code.join().unwrap();
        assert_eq!(reply, json!({ "path": "/v1/prompt", "caller": "Session(\"c1\")", "body": { "text": "hola" } }));
    }

    #[test]
    fn las_acciones_no_pasan_por_atic_code() {
        let registry = registry_con_una_apagada();
        // Sin Atic Code, el catálogo y las acciones responden.
        // El agente lo pide Atic Code, no una conversación, y de la misma versión que la pill:
        // con otra, la ventana lo retiraría y lo volvería a pedir sin fin.
        let start = |caller, body: &str| dispatch(request("POST", "/v1/agent-start", body), caller, None, &registry).unwrap_err().code;
        assert_eq!(start(Caller::Session("c1".to_string()), r#"{"version":"otra"}"#), "denied");
        assert_eq!(start(Caller::External, "{}"), "bad_request");
        assert_eq!(start(Caller::External, r#"{"version":"otra"}"#), "unavailable");

        let catalog = dispatch(request("GET", "/v1/actions", ""), Caller::External, None, &registry).unwrap();
        assert_eq!(catalog["actions"][0]["id"], json!("prueba.apagada"));
        assert_eq!(catalog["actions"][0]["available"], json!(false));
        let run = |body: &str| dispatch(request("POST", "/v1/actions/run", body), Caller::Session("c1".to_string()), None, &registry);
        assert_eq!(run(r#"{"id":"no.existe"}"#).unwrap_err().code, "not_found");
        assert_eq!(run(r#"{"id":"prueba.apagada","input":"texto"}"#).unwrap_err().code, "bad_request");
        assert_eq!(run("no es json").unwrap_err().code, "bad_request");
        let unavailable = run(r#"{"id":"prueba.apagada","input":{}}"#).unwrap_err();
        assert_eq!((unavailable.code, unavailable.message.as_str(), unavailable.status()), ("unavailable", "no hay celular conectado", 409));
    }

    #[test]
    fn el_enganche_de_atic_code_se_suelta_solo_si_sigue_siendo_el_suyo() {
        // El hub de este proceso no está encendido en las pruebas: el enganche se arma a mano.
        let (first, second) = (CodeLink { id: 9_000_001 }, CodeLink { id: 9_000_002 });
        let (calls, _incoming) = unbounded::<HubCall>();
        *CODE.lock().unwrap() = Some((9_000_002, calls));
        // Soltar el viejo (ya reemplazado) no desengancha al nuevo.
        drop(first);
        assert!(CODE.lock().unwrap().is_some());
        drop(second);
        assert!(CODE.lock().unwrap().is_none());
    }
}
