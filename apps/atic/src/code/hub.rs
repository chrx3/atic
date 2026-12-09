//! El hub de Atic Code: un servidor HTTP mínimo en localhost por el que `atic-mcp`
//! (las herramientas `atic_delegate`, `atic_wait`…) le pide a Atic Code que abra
//! conversaciones hijas con otro agente. Escribe `hub.json` (puerto, token y pid) en
//! los datos de Atic; `atic-mcp` lo lee en cada llamada.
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
//!   mira de quién es el token y lo pasa como `HubCall` por un canal al hilo de la ventana.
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
            "busy" => 409,
            "too_many_children" => 429,
            "code_closed" | "backend_unavailable" => 503,
            "internal" => 500,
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

/// El servidor encendido. Al soltarlo (se cierra Atic Code) deja de atender y borra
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

fn hub_path() -> Option<PathBuf> {
    atic_core::AppDirs::new().ok().map(|dirs| dirs.hub_path())
}

/// `hub-sessions.json`, junto a `hub.json`: el mapa token→conversación que sobrevive a la
/// pill, con el mismo cuidado de permisos que `hub.json`.
fn sessions_path() -> Option<PathBuf> {
    hub_path().map(|path| path.with_file_name("hub-sessions.json"))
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
    let text = json!({ "port": port, "token": token, "pid": std::process::id() }).to_string();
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

/// Enciende el hub: escucha en un puerto libre de localhost, escribe `hub.json` y
/// devuelve el canal por donde llegan los pedidos. `None` si no pudo escuchar.
pub fn start() -> Option<(Server, UnboundedReceiver<HubCall>)> {
    // Una ventana para capturas (`CODE_OPEN`) no delega: si encendiera su hub, pisaría el
    // `hub.json` de la pill de verdad y al cerrarse lo borraría, y `atic_delegate` diría que
    // Atic Code no está abierto.
    if std::env::var_os("CODE_OPEN").is_some() {
        return None;
    }
    // Otra pill (la instalada o la de desarrollo al lado) ya tiene un hub que contesta: es el
    // suyo. Esta no lo pisa.
    if hub_alive() {
        tracing::info!("atic code: otra pill ya tiene el hub para delegar; este no se enciende");
        return None;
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
            tracing::warn!(%error, "atic code: no se pudo abrir el hub para delegar");
            return None;
        }
    };
    let port = listener.local_addr().ok()?.port();
    let Some(token) = new_token() else {
        tracing::warn!("atic code: el sistema no dio un token para el hub; no se enciende");
        return None;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (calls, incoming) = unbounded();
    let (thread_token, thread_stop) = (token.clone(), stop.clone());
    let spawned = std::thread::Builder::new().name("code-hub".into()).spawn(move || {
        for stream in listener.incoming() {
            if thread_stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let (token, calls) = (thread_token.clone(), calls.clone());
            // Una conexión por hilo: un `wait` largo no frena a los demás.
            let _ = std::thread::Builder::new().name("code-hub-call".into()).spawn(move || serve(stream, &token, &calls));
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "atic code: no se pudo lanzar el hilo del hub");
        return None;
    }
    write_hub_file(port, &token);
    HUB_ON.store(true, Ordering::Relaxed);
    // Lo que se acuñó antes de encender el hub (`session_token` sin hub propio no
    // escribe) queda persistido ahora, junto con lo recién cargado del archivo.
    let foto = {
        let sessions = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        foto_persistente(&sessions)
    };
    persistir_foto(foto);
    tracing::info!(port, "atic code: hub para delegar encendido");
    Some((Server { port, stop }, incoming))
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

/// Las rutas que se atienden: `Ok(true)` si la atiende Atic Code, `Ok(false)` si la
/// contesta el transporte (`health`).
pub fn route(method: &str, path: &str) -> Result<bool, HubFault> {
    const GETS: [&str; 4] = ["/v1/health", "/v1/agents", "/v1/models", "/v1/sessions"];
    const POSTS: [&str; 14] = ["/v1/delegate", "/v1/prompt", "/v1/wait", "/v1/cancel", "/v1/close", "/v1/permission", "/v1/spawn", "/v1/rename", "/v1/read", "/v1/health", "/v1/worktrees", "/v1/integrate", "/v1/integration", "/v1/discard"];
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
    Ok(path != "/v1/health")
}

/// Cuánto puede tardar Atic Code en contestar: lo que se espera al hijo y un margen.
pub fn answer_limit(path: &str, body: &Value) -> Duration {
    match path {
        "/v1/delegate" | "/v1/prompt" | "/v1/wait" => Duration::from_secs(wait_seconds(body) + WAIT_MARGIN),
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

/// Una conexión: lee el pedido, lo pasa a Atic Code y escribe lo que conteste.
fn serve(stream: TcpStream, token: &str, calls: &UnboundedSender<HubCall>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let peer = stream.peer_addr().ok();
    let mut reader = BufReader::new(&stream);
    let reply = match read_request(&mut reader) {
        Err(error) if error == "conexión cerrada" => return,
        Err(error) => Err(HubFault::new("bad_request", error)),
        Ok(request) => answer(request, token, calls, peer),
    };
    let _ = (&stream).write_all(&response(&reply));
    let _ = (&stream).flush();
}

fn answer(request: Request, token: &str, calls: &UnboundedSender<HubCall>, peer: Option<SocketAddr>) -> HubReply {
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
    if !route(&request.method, &request.path)? {
        return Ok(json!({ "ok": true }));
    }
    let body = if request.body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice::<Value>(&request.body).map_err(|e| HubFault::new("bad_request", format!("el cuerpo no es JSON: {e}")))?
    };
    let limit = answer_limit(&request.path, &body);
    let (reply, wait) = mpsc::channel();
    let call = HubCall { caller, method: request.method, path: request.path, query: request.query, body, reply };
    if calls.unbounded_send(call).is_err() {
        return Err(HubFault::new("code_closed", "Atic Code se cerró: ábrelo para delegar"));
    }
    wait.recv_timeout(limit).unwrap_or_else(|_| Err(HubFault::new("internal", "Atic Code no respondió a tiempo")))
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
}
