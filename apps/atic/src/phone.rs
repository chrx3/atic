//! El canal con la app del celular (`atic-sync`), como `phone_sync.rs` de la
//! app de Tauri: vincular, el portapapeles compartido en los dos sentidos, lo
//! que suena en el PC, detener una grabación desde el celular y los agentes
//! en curso, con sus permisos para contestarlos desde ahí.
//!
//! Usa los mismos archivos y la misma clave que Atic (`phone.json`,
//! `phone-deleted.json` y el llavero), así que los celulares ya vinculados
//! siguen vinculados. Apagado por defecto: el canal solo se abre si ya hay
//! celulares o si se pide un QR en Ajustes → Celular. Solo con `native_pill`
//! (si no, el canal es de la app de Tauri).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use atic_core::{AppDirs, Config, MutexExt};
use atic_sync::desktop::{Desktop, DesktopConfig, DesktopEvent, PhoneRequest};
use atic_sync::{
    feature, ActivityKind, AgentAction, AgentActivity, AgentCard, AgentStatus, CallAction, ChangedFile, Choice, ClipItem, ClipKind, Decision,
    FileHeader, FileKind, MediaState, PcCommand, PcState, PermissionAsk, ProjectInfo, ProjectSession, RecordingState,
};
use serde::{Deserialize, Serialize};

use crate::media::{Control, Media};

mod chat_paths;
pub mod ops;
mod watch;

/// Lo que el celular le pide a la ventana de la pill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    StopRecording,
    /// Texto para el agente de esa sesión que no tiene consola: si vive en una
    /// conversación de Atic Code, va a ese chat, con sus imágenes (`mime` y bytes). Si
    /// no llega, se le avisa al celular `device` (`report_error`).
    Prompt { device: String, session: String, text: String, images: Vec<(String, Vec<u8>)>, steer: bool },
    /// Aceptar, abrir o detener el agente de esa sesión (`AgentAction`).
    AgentAction { session: String, action: AgentAction },
    /// Un enlace que el celular mandó a abrir aquí (ya revisado: `http` o `https`).
    OpenUrl(String),
    /// Algo de Atic Code que pide el celular `device`; se contesta con `reply_projects`,
    /// `reply_chat` o `reply_error`.
    Code { device: String, request: CodeRequest },
}

/// Lo que el celular le pide a Atic Code (lo atiende la ventana: `main.rs` y `code/link.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeRequest {
    ListProjects,
    /// Un chat nuevo en el espacio `workspace` con su primer mensaje.
    NewChat { req_id: String, workspace: u64, agent: Option<String>, model: Option<String>, text: String, images: Vec<(String, Vec<u8>)> },
    /// El modelo (vacío: el predeterminado) y el esfuerzo de la conversación de esa sesión.
    SetModel { session: String, model: String, effort: Option<String> },
    /// El modo de la conversación de esa sesión (`bypassPermissions` ya revisado).
    SetMode { session: String, mode: String },
    /// La respuesta a la solicitud `request` (permiso, pregunta o plan) de esa sesión.
    Reply { session: String, request: String, reply: crate::code::link::PhoneReply },
    /// Una operación con nombre (`phone/ops`): se contesta con `ops::answered(ticket, …)`.
    /// `open`: abrir Atic Code si está cerrada.
    Op { ticket: u64, op: String, input: String, open: bool },
}

/// «Dirigir» desde el celular: el mensaje entra en el turno en curso en vez de esperar en
/// la cola. El PC lo anuncia (con `prompt`) y el celular lo pide con [`STEER_MARK`] entre los
/// `clip_ids` del `Prompt`, que un PC viejo ignora (no es un id del historial): así no cambia
/// el protocolo ni la librería del celular.
const STEER: &str = "steer";
const STEER_MARK: &str = "atic:steer";

/// Saca la marca de «dirigir» de los `clip_ids` y dice si venía.
fn take_steer(clip_ids: &mut Vec<String>) -> bool {
    let before = clip_ids.len();
    clip_ids.retain(|id| id != STEER_MARK);
    clip_ids.len() != before
}

/// Lo nuevo que la pill atiende (`feature`): archivos, mirar un agente en
/// vivo y los avisos y llamadas del celular (en la bandeja del notch,
/// `tray.rs`), hacer sonar el celular, abrir enlaces en el otro y pedirle una
/// foto. Escribirle a un agente y controlar
/// el PC (también el panel táctil y el teclado) teclean en este PC, así que
/// van solo si se prendieron en Ajustes → Celular. El celular solo manda lo
/// prendido.
fn enabled_features(devices: &Devices) -> Vec<String> {
    let mut features = vec![
        feature::FILES,
        feature::NOTICES,
        feature::CALLS,
        feature::WATCH,
        feature::FIND,
        feature::LINKS,
        feature::PHOTO,
        feature::ACCESS,
        feature::AGENTS,
        // La pantalla del celular en una ventana del PC (`phone_screen.rs`): la
        // comparte el celular, a pedido de quien lo tiene en la mano.
        feature::SCREEN,
        feature::SCREEN_CONTROL,
        // Pedirle al celular que la comparta (y abra la app de un aviso): allá el
        // usuario confirma, así que no teclea ni toca nada en este PC.
        feature::SCREEN_REQUEST,
        // Pedirle que deje controlarlo («Pedir control» en esa ventana): allá decide el
        // usuario. Sin esto en la lista el pedido no salía (los dos lados lo tienen que anunciar).
        feature::CONTROL_REQUEST,
        // Ver los proyectos, los cambios y las herramientas con detalle. Crear chats y
        // cambiarles el modelo o el modo pide además `prompt`.
        feature::PROJECTS,
        feature::TOOLS,
        // Un archivo se ofrece antes de mandarlo: el celular lo acepta (o no) con el
        // nombre y el tamaño, y recién entonces viaja. Con un celular viejo va de corrido.
        feature::FILE_OFFER,
        // El celular cuenta si abrió el enlace que se le mandó (`PhoneRequest::UrlResult`).
        feature::LINK_RESULT,
        // La lista completa de skills y comandos con «/» de un agente (`PhoneRequest::ListCommands`).
        feature::COMMANDS,
        // Las operaciones con nombre (`phone/ops`); cuáles, van más abajo como `op:…`.
        feature::CODE_OPS,
        // La conversación por parches y su historial por páginas.
        feature::CHAT_PATCH,
        // Un archivo que se cortó sigue desde donde iba.
        feature::FILE_RESUME,
    ];
    // Bajar archivos de los proyectos: apagado hasta que se prenda en Ajustes → Celular.
    if devices.files {
        features.push(feature::PROJECT_FILES);
        // Buscar cualquier archivo del proyecto para bajarlo (mismo permiso que bajarlos).
        features.push(feature::PROJECT_SEARCH);
        // Imágenes y archivos que el agente nombró en la conversación, aunque estén fuera
        // del proyecto (`chat_paths`): mismo permiso, con lista de bloqueo.
        features.push(feature::CHAT_FILES);
    }
    if devices.prompt {
        features.push(feature::PROMPT);
        features.push(STEER);
        // Adjuntos de cualquier tipo para un agente (`ops::attachments`).
        features.push(feature::ATTACH_FILES);
    }
    // La cámara y el micrófono del celular: apagados de fábrica, porque son
    // entrada en vivo a este PC (y el celular pide permiso en cada sesión).
    if devices.camera {
        features.push(feature::CAMERA);
    }
    if devices.mic {
        features.push(feature::MIC);
    }
    // Pasar el mouse y el teclado del PC a este celular (`phone_cursor.rs`):
    // apagado de fábrica, como la cámara y el micrófono.
    if devices.cursor_in {
        features.push(feature::CURSOR_IN);
    }
    // Listar y ejecutar acciones del registro: prendido por defecto (decisión D3:
    // el celular emparejado es de confianza y confirma las sensibles en su pantalla).
    if devices.actions {
        features.push(feature::ACTIONS);
    }
    if devices.control {
        features.push(feature::CONTROL);
        features.push(feature::REMOTE);
        // El toque con dedos de verdad sobre la pantalla compartida: el mismo
        // permiso que el panel táctil (`REMOTE`).
        features.push(feature::TOUCH);
        // Atajos con modificadores y copiar/pegar: tan sensibles como controlarlo.
        features.push(feature::KEY_COMBOS);
        // Ver la pantalla del PC en el celular (y tocarla) es tan sensible como controlarlo.
        features.push(feature::SCREEN_OUT);
    }
    features.into_iter().map(str::to_string).chain(ops::features(devices)).collect()
}

/// Un aviso o la llamada del celular, como los muestra la bandeja del notch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alert {
    Notice {
        device: String,
        key: String,
        app: String,
        title: String,
        text: String,
        at_ms: i64,
        /// Se puede contestar desde aquí (WhatsApp, Telegram, Mensajes…).
        can_reply: bool,
        /// La foto del contacto o el ícono de la app (PNG de 64 px).
        icon: Option<Arc<gpui::Image>>,
    },
    /// `since_ms`: desde cuándo se habla; `None`, sonando.
    Call { device: String, name: String, incoming: bool, since_ms: Option<i64>, can_answer: bool, can_hang_up: bool },
    /// El celular `name` pide prender funciones que teclean en este PC
    /// (`feature::requestable`). Queda hasta que se conteste (`access_answer`).
    Access { device: String, name: String, features: Vec<String> },
}

/// Lo que el celular tiene a la vista ahora: sus avisos y su llamada.
static ALERTS: Mutex<Vec<Alert>> = Mutex::new(Vec::new());
/// Cambió algo en `ALERTS`: el notch lo pone al día en su próximo tick, sin
/// esperar el sondeo de cada segundo de la bandeja.
static ALERTS_CHANGED: AtomicBool = AtomicBool::new(false);

/// Los avisos y la llamada de los celulares, para la bandeja del notch.
pub fn alerts() -> Vec<Alert> {
    ALERTS.lock_or_recover().clone()
}

/// Si cambió algo desde la última vez que se preguntó.
pub fn take_alerts_changed() -> bool {
    ALERTS_CHANGED.swap(false, Ordering::Relaxed)
}

fn alerts_changed() {
    ALERTS_CHANGED.store(true, Ordering::Relaxed);
}

/// Contestar un aviso desde el PC (la respuesta rápida de la notificación).
/// `false` si el celular ya no está o no recibe respuestas.
pub fn notice_reply(device: &str, key: &str, text: &str) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.notice_reply(device, key.to_string(), text.to_string()))
}

/// «Descartar» un aviso: se va también del celular. `false` si el pedido no salió al celular.
pub fn notice_dismiss(device: &str, key: &str) -> bool {
    ALERTS.lock_or_recover().retain(|alert| !matches!(alert, Alert::Notice { device: d, key: k, .. } if d == device && k == key));
    alerts_changed();
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.notice_dismiss(device, key.to_string()))
}

/// Le pide al celular que muestre su pantalla en una ventana de este PC y, con
/// `open` (la clave de un aviso suyo), que abra la app de ese aviso. En el
/// celular hay que aceptar: Android confirma cada vez. `false` si no está
/// conectado o no tiene la versión que lo entiende.
pub fn request_screen(device: &str, open: Option<&str>) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.request_screen(device, open.map(str::to_string)))
}

/// Cuánto se espera la respuesta del celular a un pedido de cámara o micrófono
/// antes de dejar de mostrar «Esperando que aceptes…».
const CAMERA_WAIT: Duration = Duration::from_secs(30);

/// Pedidos de cámara/micrófono en espera, por celular: cuándo se pidieron.
static CAMERA_PENDING: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);

/// Si la espera terminó con este estado: el celular ya empezó a transmitir
/// (`Live`), o no va a transmitir (`Denied`, `Stopped`). Mientras está
/// `Starting`, todavía se espera la imagen.
fn wait_finished(status: atic_sync::CameraStatus) -> bool {
    !matches!(status, atic_sync::CameraStatus::Starting)
}

/// Si pasaron los 30 s desde el pedido sin respuesta.
fn wait_expired(at: Instant, now: Instant) -> bool {
    now.checked_duration_since(at).is_some_and(|elapsed| elapsed >= CAMERA_WAIT)
}

/// Ya llegó algo de ese celular (imagen o sonido): no hay nada que esperar.
pub(crate) fn camera_arrived(device: &str) {
    CAMERA_PENDING.lock_or_recover().remove(device);
}

/// Los celulares con un pedido de cámara/micrófono todavía en espera (los
/// vencidos los retira la tarea de [`request_camera`]).
fn camera_waiting() -> Vec<String> {
    let now = Instant::now();
    let pending = CAMERA_PENDING.lock_or_recover();
    let mut ids: Vec<String> = pending.iter().filter(|(_, at)| !wait_expired(**at, now)).map(|(id, _)| id.clone()).collect();
    ids.sort();
    ids
}

/// Le pide al celular su cámara y/o su micrófono. En el celular hay que
/// aceptar cada vez. `false` si no está conectado o no tiene la versión que
/// lo entiende (o la opción está apagada aquí).
pub fn request_camera(device: &str, camera: bool, mic: bool) -> bool {
    let sent = RUNNING
        .lock_or_recover()
        .as_ref()
        .is_some_and(|running| running.desktop.request_camera(device, camera, mic));
    if sent {
        let at = Instant::now();
        CAMERA_PENDING.lock_or_recover().insert(device.to_string(), at);
        // Sin respuesta a tiempo, el pedido se retira: aceptarlo mucho después
        // prendería una cámara que aquí ya nadie espera.
        if let Some(rt) = runtime() {
            let device = device.to_string();
            rt.spawn(async move {
                tokio::time::sleep(CAMERA_WAIT).await;
                let expired = {
                    let mut pending = CAMERA_PENDING.lock_or_recover();
                    pending.get(&device) == Some(&at) && pending.remove(&device).is_some()
                };
                if expired {
                    stop_camera(&device);
                }
            });
        }
    }
    sent
}

/// Le pide al celular que pare su cámara y su micrófono, y suelta lo que
/// llegaba de él (el micrófono remoto deja de existir). La ventana de la
/// cámara la cierra quien tiene la ventana a mano (`phone_camera`).
pub fn stop_camera(device: &str) -> bool {
    CAMERA_PENDING.lock_or_recover().remove(device);
    crate::phone_camera::release_mic(device);
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.stop_camera(device))
}

/// El nombre con que se muestra un celular vinculado, si se conoce.
pub fn device_name(device: &str) -> Option<String> {
    load_devices().devices.iter().find(|d| d.id == device).map(|d| d.shown_name())
}

/// «Permitir» o «Negar» lo que pidió el celular. Permitir lo prende como el
/// interruptor de Ajustes → Celular (para todos los celulares) y el celular lo
/// ve al tiro, sin reconectar.
pub fn access_answer(device: &str, allow: bool) {
    let features = {
        let mut alerts = ALERTS.lock_or_recover();
        let features = alerts.iter().find_map(|alert| match alert {
            Alert::Access { device: d, features, .. } if d == device => Some(features.clone()),
            _ => None,
        });
        alerts.retain(|alert| !matches!(alert, Alert::Access { device: d, .. } if d == device));
        features
    };
    alerts_changed();
    let Some(features) = features else {
        return;
    };
    tracing::info!(permitido = allow, ?features, "celular: pedido de permiso contestado");
    // Si no se pudo guardar, no quedó prendido: el celular oye que no.
    let allow = allow && {
        let devices = load_devices();
        let prompt = devices.prompt || features.iter().any(|f| f == feature::PROMPT);
        let control = devices.control || features.iter().any(|f| f == feature::CONTROL || f == feature::REMOTE || f == feature::TOUCH || f == feature::KEY_COMBOS);
        set_allowed(prompt, control).map_err(|error| tracing::warn!(%error, "celular: no se pudo guardar el permiso")).is_ok()
    };
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.answer_access(device, features, allow);
    }
}

/// Contestar o colgar la llamada del celular.
pub fn call_action(device: &str, answer: bool) {
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.call_action(device, if answer { CallAction::Answer } else { CallAction::HangUp });
    }
}

const TICK: Duration = Duration::from_millis(250);
/// Avisos del celular que guarda la bandeja a la vez.
const MAX_NOTICES: usize = 50;
/// Apps distintas que se recuerdan para el filtro de avisos.
const MAX_KNOWN_APPS: usize = 500;
const PC_REFRESH: Duration = Duration::from_secs(2);
const TOMBSTONE_DAYS: i64 = 60;
const THUMB_PX: u32 = 200;
const FULL_MAX_PX: u32 = 2560;

static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
/// Evita dos arranques a la vez (el del inicio y el de un QR pedido enseguida).
static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CLIPBOARD_ON: AtomicBool = AtomicBool::new(false);
/// Ya se guardó la copia de un `phone.json` que no se pudo leer.
static BAD_SAVED: AtomicBool = AtomicBool::new(false);
static PC_DIRTY: AtomicBool = AtomicBool::new(false);
/// Lo último que llegó del celular al portapapeles: el watcher lo va a ver
/// como copia nueva y no hay que devolvérselo.
static FROM_PHONE: Mutex<Option<String>> = Mutex::new(None);
static PENDING_IMPORTS: Mutex<Option<HashMap<String, (u64, bool)>>> = Mutex::new(None);
static THUMBS: Mutex<Option<HashMap<String, Option<(Vec<u8>, u32, u32)>>>> = Mutex::new(None);
/// Desde cuándo graba la pill (ms), si graba. Lo fija la ventana.
static RECORDING: Mutex<Option<i64>> = Mutex::new(None);
static MEDIA: OnceLock<Media> = OnceLock::new();
static COMMANDS: OnceLock<Sender<Command>> = OnceLock::new();
/// El celular cuya música se muestra: a él van los controles.
static PHONE_MEDIA_DEVICE: Mutex<Option<String>> = Mutex::new(None);
/// Los agentes tal como los ve el notch de Agentes; se publican si cambian.
static AGENTS: Mutex<Option<Vec<AgentCard>>> = Mutex::new(None);

struct Running {
    desktop: Arc<Desktop>,
    connected: HashSet<String>,
    pending: Option<(String, String)>,
    /// La instalación del que espera que lo acepten: si ya estaba, se avisa.
    pending_install: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Devices {
    devices: Vec<Device>,
    #[serde(default)]
    clipboard: bool,
    /// El celular puede escribirle a los agentes (lo teclea en su consola).
    #[serde(default)]
    prompt: bool,
    /// El celular controla el PC: volumen, bloquear, diapositivas.
    #[serde(default)]
    control: bool,
    /// Apps del celular cuyos avisos no se muestran aquí (por paquete, «com.whatsapp»).
    #[serde(default)]
    muted_apps: Vec<String>,
    /// Las apps de las que ya llegó algún aviso (paquete → nombre), para elegirlas en Ajustes.
    #[serde(default)]
    known_apps: BTreeMap<String, String>,
    /// El celular puede bajar archivos de los proyectos de los agentes (`project_files`).
    #[serde(default)]
    files: bool,
    /// El celular puede poner a Claude en «Omitir permisos».
    #[serde(default)]
    bypass: bool,
    /// El celular puede usar su cámara en este PC (`feature::CAMERA`): apagado de
    /// fábrica, se prende al pedirla (`allow_camera`); el celular pide permiso en cada sesión.
    #[serde(default)]
    camera: bool,
    /// El micrófono del celular en este PC (`feature::MIC`): apagado de fábrica.
    #[serde(default)]
    mic: bool,
    /// Pasar el mouse y el teclado del PC a este celular
    /// (`feature::CURSOR_IN`): apagado de fábrica, se prende con «Mouse» (`phone_use.rs`).
    /// Allá también hay que permitirlo.
    #[serde(default)]
    cursor_in: bool,
    /// Listar y correr acciones del registro (`feature::ACTIONS`): prendido de fábrica
    /// por decisión D3 (el celular emparejado es de confianza).
    #[serde(default = "default_true")]
    actions: bool,
    /// Abrir consolas de este PC desde el celular (`ops::terminal`): apagado de
    /// fábrica y aparte de `prompt`, porque con ellas se ejecuta cualquier cosa.
    #[serde(default)]
    terminal: bool,
}

impl Default for Devices {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            clipboard: false,
            prompt: false,
            control: false,
            muted_apps: Vec::new(),
            known_apps: BTreeMap::new(),
            files: false,
            bypass: false,
            camera: false,
            mic: false,
            cursor_in: false,
            actions: true,
            terminal: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    id: String,
    name: String,
    paired_at: i64,
    /// La instalación de la app que lo vinculó (`ANDROID_ID`): la misma app
    /// reinstalada trae otra clave pero la misma instalación, y lo reemplaza.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install: Option<String>,
    /// El nombre que le puso el usuario («S24 dev»). Sin él, el del celular.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
    /// El aparato, si tiene más de una app de Atic vinculada (la de Play y la de pruebas):
    /// el mismo valor en todas. Se aprende al verlas llegar juntas (`learn_same_phone`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phone: Option<String>,
}

impl Device {
    fn shown_name(&self) -> String {
        self.alias.clone().unwrap_or_else(|| self.name.clone())
    }
}

/// Suma el celular recién vinculado. Si ya estaba la misma instalación con otra
/// clave (la app se reinstaló), la reemplaza conservando su nombre propio.
/// Devuelve los ids reemplazados, para dejar de confiar en ellos.
fn add_paired(devices: &mut Devices, id: String, name: String, install: Option<String>, now: i64) -> Vec<String> {
    let same = |d: &Device| d.id == id || (install.is_some() && d.install == install);
    let alias = devices.devices.iter().filter(|d| same(d)).find_map(|d| d.alias.clone());
    let replaced: Vec<String> = devices.devices.iter().filter(|d| same(d) && d.id != id).map(|d| d.id.clone()).collect();
    let phone = devices.devices.iter().filter(|d| same(d)).find_map(|d| d.phone.clone());
    devices.devices.retain(|d| !same(d));
    devices.devices.push(Device { id, name, paired_at: now, install, alias, phone });
    replaced
}

/// Si dos conexiones salen del mismo aparato: comparten una dirección propia. `None` si no
/// se puede saber (una va por un relé, o una por IPv4 y la otra por IPv6).
fn same_place(a: &[IpAddr], b: &[IpAddr]) -> Option<bool> {
    if a.iter().any(|ip| b.contains(ip)) {
        return Some(true);
    }
    let v4 = |ips: &[IpAddr]| ips.iter().any(IpAddr::is_ipv4);
    (v4(a) && v4(b)).then_some(false)
}

/// Aprende qué vínculos son dos apps de Atic en el mismo celular: mismo nombre y misma
/// dirección, conectadas a la vez. Dos celulares iguales («Galaxy S24») llegan de
/// direcciones distintas y siguen aparte. `true` si algo cambió.
fn learn_same_phone(devices: &mut [Device], addrs: impl Fn(&str) -> Vec<IpAddr>) -> bool {
    let addrs: Vec<Vec<IpAddr>> = devices.iter().map(|d| addrs(&d.id)).collect();
    let mut changed = false;
    for a in 0..devices.len() {
        for b in a + 1..devices.len() {
            let Some(place) = same_place(&addrs[a], &addrs[b]) else { continue };
            let same = place && devices[a].name == devices[b].name;
            let together = devices[a].phone.is_some() && devices[a].phone == devices[b].phone;
            if same && !together {
                let phone = devices[a].phone.clone().unwrap_or_else(|| devices[a].id.clone());
                devices[a].phone = Some(phone.clone());
                devices[b].phone = Some(phone);
                changed = true;
            } else if !same && together {
                devices[b].phone = None;
                changed = true;
            }
        }
    }
    changed
}

/// De los celulares con más de una app vinculada, las que no son la que se usa: gana la que
/// está en uso, después la conectada que ofrece más funciones y al final la más nueva.
fn repeated(devices: &[Device], rank: impl Fn(&str) -> (bool, usize)) -> Vec<String> {
    let rank = |d: &Device| (rank(&d.id), d.paired_at);
    devices
        .iter()
        .enumerate()
        .filter(|(at, d)| {
            d.phone.is_some()
                && devices.iter().enumerate().any(|(other, o)| other != *at && o.phone == d.phone && (rank(o), other) > (rank(d), *at))
        })
        .map(|(_, d)| d.id.clone())
        .collect()
}

/// Cómo está un vínculo, para las listas donde se desvincula. El que repite un celular lo
/// dice: los dos se llaman igual.
pub(crate) fn link_state(status: &Status, id: &str, connected: bool) -> gpui::SharedString {
    use crate::i18n::t;
    let state = if connected { t("settings.phone.connected") } else { t("settings.phone.offline") };
    if status.repeated.iter().any(|x| x == id) {
        return format!("{state} · {}", t("pill.phoneSetup.sameOther")).into();
    }
    state.into()
}

/// Mira si dos de los conectados son el mismo celular y lo guarda (`Status::repeated`).
pub(crate) fn note_same_phone() {
    let desktop = match RUNNING.lock_or_recover().as_ref() {
        Some(running) if running.connected.len() > 1 => running.desktop.clone(),
        _ => return,
    };
    let mut devices = load_devices();
    if !learn_same_phone(&mut devices.devices, |id| desktop.phone_addrs(id)) {
        return;
    }
    let groups: Vec<_> = devices.devices.iter().filter(|d| d.phone.is_some()).map(|d| d.id.get(..10).unwrap_or(&d.id)).collect();
    tracing::info!(equipos = ?groups, "celular: vínculos del mismo aparato");
    if let Err(error) = save_devices(&devices) {
        tracing::warn!(%error, "celular: no se pudo guardar qué vínculos son del mismo aparato");
    }
}

/// Lo que muestra Ajustes → Celular.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub running: bool,
    pub clipboard: bool,
    pub prompt: bool,
    pub control: bool,
    /// Id, nombre y si está conectado.
    pub devices: Vec<(String, String, bool)>,
    /// Los que son otra app de Atic en un celular que ya está en `devices`: se listan para
    /// desvincularlos, pero lo que se usa del celular va una sola vez.
    pub repeated: Vec<String>,
    /// Un celular que escaneó el QR y espera que lo acepten: id y nombre.
    pub pending: Option<(String, String)>,
    /// Ese celular ya estaba vinculado (la app se reinstaló): con qué nombre.
    /// Al aceptarlo reemplaza a ese, no se suma otro.
    pub pending_replaces: Option<String>,
    /// Las apps del celular de las que llegaron avisos: paquete, nombre, si se muestran
    /// aquí y su ícono guardado (`app_icon_path`), si llegó alguno.
    pub apps: Vec<(String, String, bool, Option<PathBuf>)>,
    /// Los celulares conectados a los que se les puede pedir la pantalla (`request_screen`).
    pub can_screen: Vec<String>,
    /// Conectados que ofrecen su cámara: se les puede pedir.
    pub can_camera: Vec<String>,
    /// Conectados que ofrecen su micrófono.
    pub can_mic: Vec<String>,
    /// Conectados que dejan entrar el mouse de este PC (`feature::CURSOR_IN` allá).
    pub can_cursor: Vec<String>,
    /// Conectados a los que se les puede pedir que lo dejen entrar (`request_control`).
    pub can_ask_cursor: Vec<String>,
    /// A estos celulares se les pidió la cámara o el micrófono y se espera su respuesta.
    pub camera_waiting: Vec<String>,
    /// De estos celulares se está recibiendo cámara y/o micrófono ahora.
    pub camera_live: Vec<String>,
    /// Pasar el mouse y el teclado del PC al celular (`feature::CURSOR_IN`).
    pub cursor_in: bool,
    /// Listar y correr acciones del registro desde el celular (`feature::ACTIONS`).
    pub actions: bool,
    /// Bajar archivos de los proyectos desde el celular.
    pub files: bool,
    /// «Omitir permisos» desde el celular.
    pub bypass: bool,
    /// Abrir consolas desde el celular.
    pub terminal: bool,
    /// Cuántas consolas del celular hay abiertas.
    pub terminals: usize,
}

fn runtime() -> Option<&'static tokio::runtime::Runtime> {
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("celular")
                .enable_all()
                .build()
                .map_err(|error| tracing::warn!(%error, "celular: no arrancó el runtime"))
                .ok()
        })
        .as_ref()
}

fn data_file(name: &str) -> Option<PathBuf> {
    Some(AppDirs::new().ok()?.config_path().with_file_name(name))
}

fn load_devices() -> Devices {
    let path = data_file("phone.json");
    let raw = path.as_ref().and_then(|path| std::fs::read_to_string(path).ok());
    let devices: Devices = match raw.as_deref().map(serde_json::from_str::<Devices>) {
        Some(Ok(devices)) => devices,
        // Un archivo que no se entiende no se pisa en silencio: se rescata lo que
        // se pueda (los celulares vinculados, uno por uno) para que el próximo
        // guardado no obligue a vincularlos de nuevo, y queda una copia (una
        // vez por sesión: no se pisa con cada lectura).
        Some(Err(error)) => {
            let devices = raw.as_deref().map(salvage_devices).unwrap_or_else(|| Devices { actions: false, ..Devices::default() });
            if !BAD_SAVED.swap(true, Ordering::Relaxed) {
                tracing::error!(%error, rescatados = devices.devices.len(), "celular: phone.json no se pudo leer; queda una copia en phone.json.bad");
                if let Some(path) = &path {
                    let _ = std::fs::copy(path, path.with_extension("json.bad"));
                }
            }
            devices
        }
        None => Devices::default(),
    };
    CLIPBOARD_ON.store(devices.clipboard, Ordering::Relaxed);
    devices
}

/// Lo que se entiende de un `phone.json` dañado: cada celular que se lea
/// entero y los interruptores que sean `true`; lo demás, como recién instalado.
fn salvage_devices(raw: &str) -> Devices {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Devices { actions: false, ..Devices::default() };
    };
    let flag = |key: &str| value.get(key).and_then(serde_json::Value::as_bool).unwrap_or(false);
    Devices {
        devices: value
            .get("devices")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|device| serde_json::from_value(device.clone()).ok())
            .collect(),
        clipboard: flag("clipboard"),
        prompt: flag("prompt"),
        control: flag("control"),
        files: flag("files"),
        bypass: flag("bypass"),
        camera: flag("camera"),
        mic: flag("mic"),
        cursor_in: flag("cursor_in"),
        terminal: flag("terminal"),
        // Dañado, solo si estaba prendido a la vista: no se vuelve a prender solo.
        actions: flag("actions"),
        ..Devices::default()
    }
}

fn save_devices(devices: &Devices) -> Result<(), String> {
    let path = data_file("phone.json").ok_or("sin carpeta de datos")?;
    let json = serde_json::to_string_pretty(devices).map_err(|e| e.to_string())?;
    atic_core::write_atomic_str(&path, &json).map_err(|e| e.to_string())
}

/// Al arrancar la pill: guarda con qué controlar la música y por dónde mandar
/// comandos, y abre el canal si ya hay celulares (y la pill es la nativa).
pub fn start(media: Media) -> Receiver<Command> {
    let _ = MEDIA.set(media);
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = COMMANDS.set(tx);
    // La pill de desarrollo no sincroniza: lo hace la de siempre.
    let native = !crate::dev::on() && AppDirs::new().is_ok_and(|dirs| Config::load(&dirs.config_path()).native_pill);
    if native && !load_devices().devices.is_empty() {
        if let Some(rt) = runtime() {
            rt.spawn(async {
                if let Err(error) = ensure_running().await {
                    tracing::warn!(%error, "celular: no se pudo abrir el canal");
                }
            });
        }
    }
    rx
}

/// La pill empezó o terminó de grabar (`started_ms` desde 1970).
/// Al salir: corta el canal avisando, para que el celular muestre «sin
/// conexión» ya y no recién cuando la conexión vence sola.
pub fn stop() {
    // Antes de irse: que no quede ningún programa de las consolas del celular.
    ops::terminal::close_all_now();
    let Some(desktop) = RUNNING.lock_or_recover().take().map(|r| r.desktop) else { return };
    if let Some(rt) = runtime() {
        // El `timeout` (y soltar el canal) adentro del runtime: armado afuera, entra en pánico.
        rt.block_on(async move {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(300), desktop.close()).await;
        });
    }
}

pub fn set_recording(started_ms: Option<i64>) {
    let mut slot = RECORDING.lock_or_recover();
    // Se avisa en cada cuadro y la cuenta varía en milisegundos: mientras siga
    // grabando, vale el primer inicio.
    if slot.is_some() && started_ms.is_some() {
        return;
    }
    if *slot != started_ms {
        *slot = started_ms;
        PC_DIRTY.store(true, Ordering::Relaxed);
    }
}

pub fn status() -> Status {
    let devices = load_devices();
    // Antes de tomar `RUNNING`: las consolas lo toman para avisar, con las suyas tomadas.
    let terminals = ops::terminal::count();
    let guard = RUNNING.lock_or_recover();
    let connected = guard.as_ref().map(|r| r.connected.clone()).unwrap_or_default();
    // Lo que ofrece cada uno, esté o no prendido aquí: pedirlo lo prende (`phone_use.rs`).
    let offering = |f: &str| {
        guard.as_ref().map_or_else(Vec::new, |running| {
            connected.iter().filter(|id| running.desktop.phone_features(id).iter().any(|x| x == f)).cloned().collect::<Vec<_>>()
        })
    };
    let can_screen = offering(feature::SCREEN_REQUEST);
    let can_camera = offering(feature::CAMERA);
    let can_mic = offering(feature::MIC);
    let can_cursor = offering(feature::CURSOR_IN);
    let can_ask_cursor = offering(feature::CONTROL_REQUEST);
    let mut apps: Vec<(String, String, bool, Option<PathBuf>)> = devices
        .known_apps
        .iter()
        .map(|(package, name)| {
            let icon = app_icon_path(package).filter(|path| path.is_file());
            (package.clone(), name.clone(), !devices.muted_apps.contains(package), icon)
        })
        .collect();
    apps.sort_by_key(|(_, name, _, _)| name.to_lowercase());
    let pending_install = guard.as_ref().and_then(|r| r.pending_install.clone());
    let pending_replaces = pending_install
        .and_then(|install| devices.devices.iter().find(|d| d.install.as_deref() == Some(install.as_str())).map(Device::shown_name));
    let (camera_waiting, camera_live) = (camera_waiting(), crate::phone_camera::live_devices());
    let repeated = repeated(&devices.devices, |id| {
        let busy = camera_live.iter().chain(&camera_waiting).any(|x| x == id);
        (busy, guard.as_ref().map_or(0, |running| running.desktop.phone_features(id).len()))
    });
    Status {
        pending_replaces,
        repeated,
        running: guard.is_some(),
        clipboard: devices.clipboard,
        prompt: devices.prompt,
        control: devices.control,
        pending: guard.as_ref().and_then(|r| r.pending.clone()),
        apps,
        can_screen,
        cursor_in: devices.cursor_in,
        actions: devices.actions,
        can_camera,
        can_mic,
        can_cursor,
        can_ask_cursor,
        camera_waiting,
        camera_live,
        files: devices.files,
        bypass: devices.bypass,
        terminal: devices.terminal,
        terminals,
        devices: devices
            .devices
            .into_iter()
            .map(|d| {
                let on = connected.contains(&d.id);
                (d.id.clone(), d.shown_name(), on)
            })
            .collect(),
    }
}

/// Abre el canal si hace falta y devuelve el ticket del QR (vale 5 minutos).
/// Bloquea: llamar fuera del hilo de la ventana.
pub fn pair_start() -> Result<String, String> {
    let rt = runtime().ok_or("sin runtime")?;
    rt.block_on(async {
        let desktop = ensure_running().await?;
        Ok(desktop.pairing_ticket().await)
    })
}

pub fn pair_cancel() {
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.cancel_pairing();
    }
}

/// Acepta o rechaza al celular que escaneó el QR.
pub fn pair_answer(device_id: &str, accept: bool) -> Result<(), String> {
    let desktop = {
        let mut guard = RUNNING.lock_or_recover();
        let running = guard.as_mut().ok_or("el canal con el celular no está abierto")?;
        running.pending = None;
        running.pending_install = None;
        running.desktop.clone()
    };
    if desktop.approve_pairing(device_id, accept) {
        Ok(())
    } else {
        Err(crate::i18n::t("pill.phone.expired").into())
    }
}

pub fn set_clipboard(enabled: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.clipboard = enabled;
    save_devices(&devices)?;
    CLIPBOARD_ON.store(enabled, Ordering::Relaxed);
    PC_DIRTY.store(true, Ordering::Relaxed);
    Ok(())
}

/// Prende o apaga escribirle a los agentes y controlar el PC desde el
/// celular. Vale al tiro: lo que llegue después ya no pasa.
pub fn set_allowed(prompt: bool, control: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.prompt = prompt;
    devices.control = control;
    save_devices(&devices)?;
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
    }
    Ok(())
}

/// Deja que este PC reciba la cámara y/o el micrófono de los celulares: se prende con el
/// primer pedido (`phone_use.rs`) y queda así. No enciende nada: en el celular hay que
/// aceptar cada vez. `true` si recién se prendió algo.
pub fn allow_camera(camera: bool, mic: bool) -> Result<bool, String> {
    let mut devices = load_devices();
    if (!camera || devices.camera) && (!mic || devices.mic) {
        return Ok(false);
    }
    devices.camera |= camera;
    devices.mic |= mic;
    save_devices(&devices)?;
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
    }
    Ok(true)
}

/// Prende o apaga pasar el mouse y el teclado del PC a los celulares
/// (`phone_cursor.rs` lo pone en el lienzo de kvm). Vale al tiro: el
/// escritorio anuncia o deja de anunciar `CURSOR_IN` y el puente reconcilia.
pub fn set_cursor_access(on: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.cursor_in = on;
    save_devices(&devices)?;
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
    }
    crate::phone_cursor::refresh();
    Ok(())
}

/// Si pasar el mouse al celular está prendido aquí.
pub(crate) fn cursor_enabled() -> bool {
    load_devices().cursor_in
}

/// Prende o apaga listar y correr acciones del registro desde el celular
/// (`feature::ACTIONS`). Vale al tiro: el celular lo ve sin reconectar.
pub fn set_actions_access(on: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.actions = on;
    save_devices(&devices)?;
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
    }
    Ok(())
}

/// Si el puente debería andar: opción prendida, algún celular vinculado y
/// la pill de siempre (la de desarrollo no abre el canal del celular).
pub(crate) fn cursor_wanted() -> bool {
    let devices = load_devices();
    devices.cursor_in && !devices.devices.is_empty() && !crate::dev::on()
}

/// Copia del escritorio del celular, sin retener `RUNNING` (el puente la
/// usa fuera de todo candado de este módulo; ver `phone_cursor.rs`).
pub(crate) fn desktop_handle() -> Option<std::sync::Arc<Desktop>> {
    RUNNING.lock_or_recover().as_ref().map(|running| running.desktop.clone())
}

/// Los celulares vinculados (id y nombre mostrable), para el puente.
pub(crate) fn paired_phones() -> Vec<(String, String)> {
    load_devices()
        .devices
        .iter()
        .map(|device| (device.id.clone(), device.shown_name()))
        .collect()
}

/// Prende o apaga bajar archivos de los proyectos y «Omitir permisos» desde el
/// celular. Vale al tiro: el celular lo ve sin reconectar.
pub fn set_project_access(files: bool, bypass: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.files = files;
    devices.bypass = bypass;
    save_devices(&devices)?;
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
    }
    Ok(())
}

/// Prende o apaga abrir consolas desde el celular. Apagarlo cierra las que haya.
pub fn set_terminal_access(on: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.terminal = on;
    save_devices(&devices)?;
    // Guardado antes: una apertura que venga en camino ya no pasa.
    if !on {
        ops::terminal::close_all();
    }
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
    }
    Ok(())
}

/// «Cerrar todas»: las consolas que abrieron los celulares.
pub fn close_terminals() {
    ops::terminal::close_all();
}

/// Si hay un celular conectado que recibe archivos.
pub fn can_send_files() -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| !running.connected.is_empty())
}

/// Manda `path` a los celulares conectados (llega a Descargas/Atic, con un
/// aviso para abrirlo). `false` si no hay a quién; el resultado se avisa solo.
pub fn send_file(path: PathBuf) -> bool {
    send_file_to_devices(path, connected_ids())
}

/// Manda `path` a un solo celular conectado (`device`); `false` si no está
/// conectado o no hay canal abierto, sin caer en otro equipo. Como
/// [`send_file`], el envío sigue en segundo plano y el resultado se avisa solo.
pub fn send_file_to(path: PathBuf, device: &str) -> bool {
    if !connected_ids().iter().any(|id| id.as_str() == device) {
        return false;
    }
    send_file_to_devices(path, vec![device.to_string()])
}

/// El envío en sí, a los equipos indicados: quien llama decide a quiénes (todos
/// o uno solo) y aquí salen el archivo y los avisos de cómo terminó.
fn send_file_to_devices(path: PathBuf, devices: Vec<String>) -> bool {
    let Some(desktop) = RUNNING.lock_or_recover().as_ref().map(|running| running.desktop.clone()) else {
        return false;
    };
    let Some(rt) = runtime().filter(|_| !devices.is_empty()) else {
        return false;
    };
    rt.spawn(async move {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Todos a la vez: un celular que no contesta no atrasa a los demás.
        let attempts = devices.into_iter().map(|device| {
            let desktop = desktop.clone();
            let path = path.clone();
            let name = name.clone();
            async move {
                let result = desktop.send_file(&device, &path, mime_of(&path).to_string(), FileKind::File, None).await;
                let (title, body) = match &result {
                    Ok(()) => {
                        remember_sent(&path);
                        (crate::i18n::t("pill.phone.sentToPhone"), name)
                    }
                    Err(error) => {
                        // Que el celular no lo acepte, que pese demasiado o que nadie conteste
                        // no es una falla del canal: el motivo va en el aviso y no se mandó nada.
                        match error.downcast_ref::<atic_sync::SendRefused>() {
                            Some(refused) => tracing::info!(equipo = %device, %refused, "celular: no recibió el archivo"),
                            None => tracing::warn!(%error, "celular: no se pudo mandar el archivo"),
                        }
                        (crate::i18n::t("pill.phone.sendFailed"), format!("{name}: {error}"))
                    }
                };
                #[cfg(any(windows, target_os = "macos"))]
                crate::platform::tray_icon::notify(title, &body, false, None);
                #[cfg(not(any(windows, target_os = "macos")))]
                let _ = (title, body);
                result.map_err(|error| error.to_string())
            }
        });
        let outcome = send_outcome(futures::future::join_all(attempts).await);
        *SEND_RESULT.lock_or_recover() = Some(match outcome {
            Ok(()) => crate::i18n::t("pill.phone.sentToPhone").to_string(),
            Err(error) => format!("{}: {error}", crate::i18n::t("pill.phone.sendFailed")),
        });
    });
    true
}

/// Cómo terminó el último envío, para que el panel reemplace «Enviando…» (`take_send_result`).
static SEND_RESULT: Mutex<Option<String>> = Mutex::new(None);

/// El aviso del último envío terminado, una sola vez.
pub fn take_send_result() -> Option<String> {
    SEND_RESULT.lock_or_recover().take()
}

/// Un envío vale si llegó a al menos un celular; si no, el primer error.
fn send_outcome(results: Vec<Result<(), String>>) -> Result<(), String> {
    if results.iter().any(Result::is_ok) {
        return Ok(());
    }
    Err(results.into_iter().find_map(Result::err).unwrap_or_default())
}

/// El tipo del archivo por su extensión, para que el celular sepa con qué abrirlo.
fn mime_of(path: &std::path::Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "apk" => "application/vnd.android.package-archive",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}
/// Le pone un nombre propio a un celular vinculado; vacío vuelve al del celular.
pub fn rename(device_id: &str, alias: &str) -> Result<(), String> {
    let mut devices = load_devices();
    let alias = alias.trim();
    let device = devices.devices.iter_mut().find(|d| d.id == device_id).ok_or("ese celular ya no está vinculado")?;
    device.alias = (!alias.is_empty() && alias != device.name).then(|| alias.to_string());
    save_devices(&devices)?;
    // El nombre del lienzo («Dónde está cada equipo») sigue al nuevo.
    crate::phone_cursor::refresh();
    Ok(())
}

pub fn unpair(device_id: &str) -> Result<(), String> {
    let mut devices = load_devices();
    devices.devices.retain(|d| d.id != device_id);
    save_devices(&devices)?;
    // Su rectángulo en el lienzo de kvm sale con él.
    crate::computers::remove_phone_rect(device_id);
    crate::phone_cursor::forget(device_id);
    ops::terminal::close_device(device_id);
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.revoke(device_id).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Lo llama el watcher del historial con cada texto nuevo (ya sin lo sensible).
pub fn clipboard_copied(text: &str) {
    {
        let mut from_phone = FROM_PHONE.lock_or_recover();
        if from_phone.as_deref() == Some(text) {
            *from_phone = None;
            return;
        }
    }
    if !CLIPBOARD_ON.load(Ordering::Relaxed) {
        return;
    }
    if let Some(desktop) = RUNNING.lock_or_recover().as_ref().map(|r| r.desktop.clone()) {
        desktop.send_clip(text.to_string(), chrono::Utc::now().timestamp_millis());
    }
}

/// Le manda un texto a un celular (`device`) para que le quede en su
/// portapapeles, directo: no pasa por el portapapeles de este PC ni respeta el
/// interruptor de portapapeles compartido, a propósito — es un envío puntual,
/// como [`send_file_to`], no una copia más del historial compartido. `false`
/// si no hay canal, el texto no vale o el mensaje no salió a ese equipo.
pub fn send_text(device: &str, text: &str) -> bool {
    let Some(desktop) = RUNNING.lock_or_recover().as_ref().map(|running| running.desktop.clone()) else {
        return false;
    };
    desktop.send_clip_to(device, text.to_string(), chrono::Utc::now().timestamp_millis())
}

async fn ensure_running() -> Result<Arc<Desktop>, String> {
    // Usa la misma clave que la de siempre: dos canales con la misma
    // identidad se pelean al celular.
    if crate::dev::on() {
        return Err("La pill de desarrollo no abre el canal del celular: vincúlalo desde la de siempre.".into());
    }
    let _starting = STARTING.lock().await;
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        return Ok(running.desktop.clone());
    }
    let devices = load_devices();
    // El saludo lleva lo prendido. Lo que llega del celular espera en
    // `phone-inbox` hasta que se ordena.
    let inbox = data_file("phone-inbox");
    if let Some(inbox) = &inbox {
        let _ = std::fs::create_dir_all(inbox);
    }
    let (desktop, events) = Desktop::start(DesktopConfig {
        secret_key: load_or_create_key()?,
        name: desktop_name(),
        trusted: devices.devices.iter().map(|d| d.id.clone()).collect(),
        features: enabled_features(&devices),
        inbox,
    })
    .await
    .map_err(|e| format!("{e:#}"))?;
    desktop.on_video(crate::phone_screen::accept);
    desktop.on_camera(crate::phone_camera::accept);
    desktop.on_audio(|link| {
        let Some(rt) = runtime() else {
            return Err("Atic no está listo para el micrófono del celular.".into());
        };
        rt.spawn(crate::phone_camera::run_audio(link));
        Ok(())
    });
    desktop.on_screen_request(crate::phone_screen::share);
    let desktop = Arc::new(desktop);
    *RUNNING.lock_or_recover() = Some(Running { desktop: desktop.clone(), connected: HashSet::new(), pending: None, pending_install: None });
    if let Some(rt) = runtime() {
        rt.spawn(handle_events(events));
        rt.spawn(publish_loop(desktop.clone()));
    }
    Ok(desktop)
}

async fn handle_events(mut events: tokio::sync::mpsc::UnboundedReceiver<DesktopEvent>) {
    while let Some(event) = events.recv().await {
        match event {
            DesktopEvent::PairRequested { device_id, device_name, install_id } => {
                if let Some(running) = RUNNING.lock_or_recover().as_mut() {
                    running.pending = Some((device_id, device_name));
                    running.pending_install = install_id;
                }
            }
            DesktopEvent::Paired { device_id, device_name, install_id } => {
                let mut devices = load_devices();
                let replaced = add_paired(&mut devices, device_id, device_name, install_id, chrono::Utc::now().timestamp_millis());
                if let Err(error) = save_devices(&devices) {
                    tracing::warn!(%error, "celular: no se pudo guardar el vinculado");
                }
                let desktop = RUNNING.lock_or_recover().as_mut().map(|running| {
                    running.pending = None;
                    running.pending_install = None;
                    running.desktop.clone()
                });
                // La clave vieja del mismo celular ya no entra: es la app de antes de reinstalar.
                for old in replaced {
                    tracing::info!(equipo = %old, "celular: reemplazado por el mismo reinstalado");
                    ops::terminal::close_device(&old);
                    if let Some(desktop) = &desktop {
                        let _ = desktop.revoke(&old);
                    }
                }
            }
            DesktopEvent::Connected { device_id, device_name, features, install_id } => {
                tracing::info!(equipo = %device_id, nombre = %device_name, sabe = %features.join(","), "celular conectado");
                // Los vinculados antes de que la app mandara su instalación la aprenden
                // al conectarse: así la próxima reinstalación ya los reemplaza.
                if let Some(install) = install_id {
                    let mut devices = load_devices();
                    if let Some(device) = devices.devices.iter_mut().find(|d| d.id == device_id && d.install.as_deref() != Some(install.as_str())) {
                        device.install = Some(install);
                        if let Err(error) = save_devices(&devices) {
                            tracing::warn!(%error, "celular: no se pudo guardar su instalación");
                        }
                    }
                }
                if let Some(running) = RUNNING.lock_or_recover().as_mut() {
                    running.connected.insert(device_id.clone());
                }
                crate::phone_cursor::note_connected(&device_id, &features);
                // La conexión parte por un relé y encuentra el camino directo a los segundos.
                tokio::spawn(async {
                    for wait in [5, 25] {
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                        note_same_phone();
                    }
                });
            }
            DesktopEvent::Disconnected { device_id } => {
                tracing::info!(equipo = %device_id, "celular desconectado");
                if let Some(running) = RUNNING.lock_or_recover().as_mut() {
                    running.connected.remove(&device_id);
                }
                // Sin el celular, sus avisos y su llamada ya no se pueden atender.
                ALERTS.lock_or_recover().retain(|alert| match alert {
                    Alert::Notice { device, .. } | Alert::Call { device, .. } | Alert::Access { device, .. } => *device != device_id,
                });
                alerts_changed();
                stop_watch(&device_id);
                ops::terminal::disconnected(&device_id);
                CAMERA_PENDING.lock_or_recover().remove(&device_id);
                // Lo que sonaba en ese celular ya no se puede controlar.
                if PHONE_MEDIA_DEVICE.lock_or_recover().as_deref() == Some(device_id.as_str()) {
                    show_phone_media(device_id.clone(), None, None);
                }
                crate::phone_cursor::note_disconnected(&device_id);
            }
            DesktopEvent::Clip { item, .. } if CLIPBOARD_ON.load(Ordering::Relaxed) => {
                let text = item.text.trim().to_string();
                *FROM_PHONE.lock_or_recover() = Some(text.clone());
                if let Err(error) = atic_clipboard::set_system_text(text) {
                    tracing::warn!(%error, "celular: no se pudo pegar lo que mandó");
                }
            }
            DesktopEvent::ClipSync { device_id, items, deleted } if CLIPBOARD_ON.load(Ordering::Relaxed) => {
                merge_from_phone(&device_id, items, deleted);
            }
            DesktopEvent::ClipImage { id, data, .. } => {
                let meta = PENDING_IMPORTS.lock_or_recover().get_or_insert_with(HashMap::new).remove(&id);
                if let (Some((created_at, pinned)), true) = (meta, CLIPBOARD_ON.load(Ordering::Relaxed)) {
                    let result = tokio::task::spawn_blocking(move || {
                        crate::clipboard_owner::with_history(|history, dir| {
                            history.import_image(dir, &id, &data, created_at, pinned, crate::clipboard_owner::image_label)
                        })
                    })
                    .await;
                    if let Ok(Some(Err(error))) = result {
                        tracing::warn!(%error, "celular: no se pudo sumar una imagen");
                    }
                    PC_DIRTY.store(true, Ordering::Relaxed);
                }
            }
            DesktopEvent::ClipDelete { ids, .. } => {
                remember_deleted(&ids);
                crate::clipboard_owner::with_history(|history, dir| history.delete_ids(dir, &ids));
                PC_DIRTY.store(true, Ordering::Relaxed);
            }
            DesktopEvent::FetchImage { device_id, id } => {
                let desktop = RUNNING.lock_or_recover().as_ref().map(|r| r.desktop.clone());
                if let Some(desktop) = desktop {
                    let found = tokio::task::spawn_blocking({
                        let id = id.clone();
                        move || if CLIPBOARD_ON.load(Ordering::Relaxed) { full_image(&id) } else { None }
                    })
                    .await
                    .ok()
                    .flatten();
                    let (mime, data) = match found {
                        Some((mime, data)) => (mime, Some(data)),
                        None => ("image/png".to_string(), None),
                    };
                    desktop.send_image(&device_id, id, mime, data);
                }
            }
            DesktopEvent::Image { data, .. } if CLIPBOARD_ON.load(Ordering::Relaxed) => {
                let pasted = tokio::task::spawn_blocking(move || paste_image(&data)).await;
                if let Ok(Err(error)) = pasted {
                    tracing::warn!(%error, "celular: no se pudo pegar la imagen");
                }
            }
            DesktopEvent::Command { command, .. } => {
                run_command(command);
                PC_DIRTY.store(true, Ordering::Relaxed);
            }
            // Una solicitud de una conversación de Atic Code la contesta su ventana.
            DesktopEvent::Decide { device_id, agent_id, permission_id, decision } if chat_asks(&agent_id, &permission_id) => {
                let reply = crate::code::link::PhoneReply::Decision(decision);
                code_command(device_id, CodeRequest::Reply { session: agent_id, request: permission_id, reply });
            }
            DesktopEvent::Answer { device_id, agent_id, permission_id, answers } if chat_asks(&agent_id, &permission_id) => {
                tracing::info!(equipo = %device_id, respuestas = answers.len(), "celular: contesta una pregunta");
                let reply = crate::code::link::PhoneReply::Answers(answers);
                code_command(device_id, CodeRequest::Reply { session: agent_id, request: permission_id, reply });
            }
            DesktopEvent::Decide { agent_id, permission_id, decision, .. } => {
                let allow = decision != Decision::Deny;
                let decided =
                    tokio::task::spawn_blocking(move || crate::agent_prompts::decide(&agent_id, &permission_id, allow))
                        .await;
                if let Ok(Err(error)) = decided {
                    tracing::warn!(%error, "celular: no se pudo contestar el permiso");
                }
            }
            DesktopEvent::CameraState { device_id, state } => {
                crate::phone_camera::note_state(&device_id, state.clone());
                if wait_finished(state.status) {
                    CAMERA_PENDING.lock_or_recover().remove(&device_id);
                }
            }
            DesktopEvent::PhoneMedia { device_id, media, art } => show_phone_media(device_id, media, art),
            DesktopEvent::Phone { device_id, request } => handle_request(device_id, request).await,
            // El tamaño del celular tal como está girado: el puente ajusta
            // su rectángulo en el lienzo de kvm (`phone_cursor.rs`).
            DesktopEvent::PhoneDisplay { device_id, width, height } => {
                crate::phone_cursor::note_display(&device_id, width, height);
            }
            // El cursor salió del celular (lo tocó su dueño, se bloqueó…):
            // el puente lo trae de vuelta por el camino de kvm.
            DesktopEvent::CursorLeft { device_id, reason } => {
                crate::phone_cursor::note_cursor_left(&device_id, reason);
            }
            // Las preguntas con opciones se contestan en la consola.
            _ => {}
        }
    }
}

/// Anota de qué app llegó un aviso (Ajustes ofrece elegirla) y dice si se muestra aquí.
fn notice_allowed(package: &str, name: &str) -> bool {
    if package.is_empty() {
        return true;
    }
    let mut devices = load_devices();
    let known = devices.known_apps.get(package).map(String::as_str) == Some(name);
    if !known && (devices.known_apps.contains_key(package) || devices.known_apps.len() < MAX_KNOWN_APPS) {
        devices.known_apps.insert(package.to_string(), name.to_string());
        if let Err(error) = save_devices(&devices) {
            tracing::warn!(%error, "celular: no se pudo anotar la app del aviso");
        }
    }
    !devices.muted_apps.iter().any(|muted| muted == package)
}

/// Dónde se guarda el ícono de una app del celular (el PNG de 64 px que trae cada aviso),
/// para mostrarlo en Ajustes aunque sus avisos estén ocultos. `None` si el paquete no
/// parece un nombre de paquete de Android.
fn app_icon_path(package: &str) -> Option<PathBuf> {
    let valid = !package.is_empty()
        && !package.starts_with('.')
        && package.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
    valid.then(|| data_file("phone-apps").map(|dir| dir.join(format!("{package}.png"))))?
}

/// Guarda el ícono de la app si cambió (por su tamaño: no se reescribe con cada aviso).
fn save_app_icon(package: &str, png: &[u8]) {
    let Some(path) = app_icon_path(package) else { return };
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() == png.len() as u64) {
        return;
    }
    let saved = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| atic_core::write_atomic(&path, png));
    if let Err(error) = saved {
        tracing::warn!(%error, "celular: no se pudo guardar el ícono de la app");
    }
}

/// Muestra u oculta aquí los avisos de una app del celular. Al ocultarla, sus
/// avisos que ya estaban en la bandeja se quitan.
pub fn set_app_muted(package: &str, muted: bool) -> Result<(), String> {
    let mut devices = load_devices();
    devices.muted_apps.retain(|app| app != package);
    if muted {
        devices.muted_apps.push(package.to_string());
    }
    save_devices(&devices)?;
    if let Some(name) = devices.known_apps.get(package).filter(|_| muted) {
        ALERTS.lock_or_recover().retain(|alert| !matches!(alert, Alert::Notice { app, .. } if app == name));
        alerts_changed();
    }
    Ok(())
}

/// Lo nuevo que pide el celular (solo llega lo de `enabled_features`).
async fn handle_request(device: String, request: PhoneRequest) {
    match request {
        PhoneRequest::Notice(notice) => {
            if let Some(png) = notice.icon.as_deref() {
                save_app_icon(&notice.app, png);
            }
            if !notice_allowed(&notice.app, &notice.app_name) {
                return;
            }
            crate::events::emit(
                "phone.notice",
                serde_json::json!({ "device": device, "app": notice.app_name, "title": notice.title, "text": notice.text }),
            );
            let alert = Alert::Notice {
                device: device.clone(),
                key: notice.key.clone(),
                app: notice.app_name,
                title: notice.title,
                text: notice.text,
                at_ms: notice.posted_at_ms,
                can_reply: notice.can_reply,
                icon: notice.icon.map(|png| Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, png))),
            };
            let mut alerts = ALERTS.lock_or_recover();
            alerts.retain(|old| !matches!(old, Alert::Notice { device: d, key, .. } if *d == device && *key == notice.key));
            alerts.push(alert);
            // Una ráfaga de avisos no crece sin fin: quedan los más nuevos.
            let notices = alerts.iter().filter(|a| matches!(a, Alert::Notice { .. })).count();
            if notices > MAX_NOTICES {
                let mut extra = notices - MAX_NOTICES;
                alerts.retain(|a| {
                    if extra > 0 && matches!(a, Alert::Notice { .. }) {
                        extra -= 1;
                        return false;
                    }
                    true
                });
            }
            alerts_changed();
        }
        PhoneRequest::NoticeRemoved { key } => {
            ALERTS.lock_or_recover().retain(|alert| !matches!(alert, Alert::Notice { device: d, key: k, .. } if *d == device && *k == key));
            alerts_changed();
        }
        PhoneRequest::Call(state) => {
            // Sin el nombre: solo el paso (sonando, en curso, terminó).
            tracing::info!(
                sonando = state.as_ref().map(|s| s.incoming),
                en_curso = state.as_ref().map(|s| s.since_ms.is_some()),
                "celular: llamada"
            );
            let mut alerts = ALERTS.lock_or_recover();
            alerts.retain(|alert| !matches!(alert, Alert::Call { device: d, .. } if *d == device));
            if let Some(state) = state {
                alerts.push(Alert::Call {
                    device,
                    name: state.name,
                    incoming: state.incoming,
                    since_ms: state.since_ms,
                    can_answer: state.can_answer,
                    can_hang_up: state.can_hang_up,
                });
            }
            alerts_changed();
        }
        PhoneRequest::Prompt { agent_id, text, images, mut clip_ids } => {
            let steer = take_steer(&mut clip_ids);
            // Un subagente solo recibe mensajes de la conversación que lo delegó.
            if is_subagent(&agent_id) {
                tracing::warn!(%agent_id, "celular: mensaje para un subagente; se escribe en la conversación principal");
                return;
            }
            let mut images: Vec<(String, Vec<u8>)> = images.into_iter().map(|i| (i.mime, i.data)).collect();
            // Las del historial del PC se leen aquí, si se comparte el portapapeles.
            if !clip_ids.is_empty() && CLIPBOARD_ON.load(Ordering::Relaxed) {
                let found = tokio::task::spawn_blocking(move || clip_ids.iter().filter_map(|id| full_image(id)).collect::<Vec<_>>()).await;
                images.extend(found.unwrap_or_default());
            }
            // Con imágenes, primero una conversación de Atic Code: la consola no
            // las recibe (si no la hay, la ventana teclea el texto en la consola).
            if !images.is_empty() {
                tracing::info!(imagenes = images.len(), "celular: mensaje con imágenes para un agente");
                if let Some(tx) = COMMANDS.get() {
                    let _ = tx.send(Command::Prompt { device: device.clone(), session: agent_id, text, images, steer });
                }
                return;
            }
            // Las imágenes no se pudieron leer y no queda texto: nada que mandar.
            if text.trim().is_empty() {
                return;
            }
            let typed = tokio::task::spawn_blocking({
                let (session, text) = (agent_id.clone(), text.clone());
                move || crate::agent_prompts::type_text(&session, &text)
            })
            .await;
            // Sin consola puede ser una conversación de Atic Code: la resuelve la ventana.
            if !matches!(typed, Ok(Ok(()))) {
                if let Some(tx) = COMMANDS.get() {
                    let _ = tx.send(Command::Prompt { device: device.clone(), session: agent_id, text, images: Vec::new(), steer });
                }
            }
        }
        PhoneRequest::AgentAction { agent_id, action } => {
            if let Some(tx) = COMMANDS.get() {
                let _ = tx.send(Command::AgentAction { session: agent_id, action });
            }
        }
        PhoneRequest::File { header, path } => {
            let _ = tokio::task::spawn_blocking(move || receive_file(&device, header, path)).await;
        }
        PhoneRequest::Input(event) => crate::platform::control::input(event),
        PhoneRequest::Access { features } => {
            let devices = load_devices();
            let name = devices.devices.iter().find(|d| d.id == device).map(|d| d.name.clone()).unwrap_or_default();
            // Lo ya prendido no se vuelve a preguntar.
            let missing: Vec<String> = features
                .into_iter()
                .filter(|f| match f.as_str() {
                    feature::PROMPT => !devices.prompt,
                    feature::CONTROL | feature::REMOTE | feature::TOUCH | feature::KEY_COMBOS => !devices.control,
                    _ => false,
                })
                .collect();
            tracing::info!(equipo = %device, ?missing, "celular: pide permiso");
            if missing.is_empty() {
                // Ya estaba: se contesta que sí y el celular se pone al día.
                if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                    running.desktop.enable(enabled_features(&devices), data_file("phone-inbox"));
                    running.desktop.answer_access(&device, Vec::new(), true);
                }
                return;
            }
            let mut alerts = ALERTS.lock_or_recover();
            alerts.retain(|alert| !matches!(alert, Alert::Access { device: d, .. } if *d == device));
            alerts.push(Alert::Access { device, name, features: missing });
            alerts_changed();
        }
        PhoneRequest::OpenUrl { url } => {
            if let Some(tx) = COMMANDS.get() {
                let _ = tx.send(Command::OpenUrl(url));
            }
        }
        // Lo que pasó con un enlace de `open_on_phone`: queda anotado para quien lo mandó
        // (la acción `phone.link_status`); quien lo mandó desde la pill ya mostró «abriendo».
        PhoneRequest::UrlResult { url, opened } => {
            tracing::info!(equipo = %device, %url, opened, "celular: resultado del enlace");
            note_link_result(&device, &url, Some(opened));
        }
        // La foto que se pidió con «Foto» (`take_photo`): al portapapeles aunque
        // el compartido esté apagado (se pidió desde aquí), y el historial la
        // recoge. Una que nadie pidió no pisa lo copiado.
        PhoneRequest::Photo { data, .. } => {
            if !photo_was_asked(&device) {
                tracing::warn!(equipo = %device, "celular: llegó una foto que nadie pidió; no se pega");
                return;
            }
            let pasted = tokio::task::spawn_blocking(move || paste_image(&data)).await;
            let (title, body) = match pasted {
                Ok(Ok(())) => (crate::i18n::t("pill.phone.photoArrived"), crate::i18n::t("pill.phone.photoCopied").to_string()),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "celular: no se pudo pegar la foto");
                    (crate::i18n::t("pill.phone.photoFailed"), error)
                }
                Err(_) => return,
            };
            #[cfg(any(windows, target_os = "macos"))]
            crate::platform::tray_icon::notify(title, &body, false, None);
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = (title, body);
        }
        PhoneRequest::Watch { agent_id } => {
            stop_watch(&device);
            if let Some(agent_id) = agent_id {
                let task = tokio::spawn(watch_agent(device.clone(), agent_id));
                WATCHES.lock_or_recover().insert(device, task.abort_handle());
            }
        }
        PhoneRequest::ListProjects => code_command(device, CodeRequest::ListProjects),
        PhoneRequest::NewChat { req_id, project_id, agent, model, text, images } => {
            let Ok(workspace) = project_id.parse::<u64>() else {
                reply_chat(&device, req_id, Err(crate::i18n::t("pill.phone.code.noProject").into()));
                return;
            };
            tracing::info!(equipo = %device, workspace, imagenes = images.len(), "celular: chat nuevo en Atic Code");
            let images = images.into_iter().map(|i| (i.mime, i.data)).collect();
            code_command(device, CodeRequest::NewChat { req_id, workspace, agent, model, text, images });
        }
        PhoneRequest::SetModel { agent_id, model, effort } => code_command(device, CodeRequest::SetModel { session: agent_id, model, effort }),
        PhoneRequest::SetMode { agent_id, mode } => {
            if mode == "bypassPermissions" && !bypass_allowed() {
                tracing::warn!(equipo = %device, "celular: pidió «Omitir permisos» sin permiso en el PC");
                reply_error(&device, Some(agent_id), crate::i18n::t("pill.phone.code.bypassOff").into());
                return;
            }
            code_command(device, CodeRequest::SetMode { session: agent_id, mode });
        }
        // Una carpeta del proyecto (el explorador de Archivos del celular).
        PhoneRequest::ListChanges { agent_id } if agent_id.starts_with(TREE) => {
            let id = agent_id.clone();
            let Ok(listed) = tokio::task::spawn_blocking(move || list_tree(&id)).await else {
                return;
            };
            match listed {
                Ok((root, entries)) => {
                    let branch = tokio::task::spawn_blocking({
                        let root = root.clone();
                        move || crate::code::git::branch_of(&root)
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                        running.desktop.send_changes(&device, agent_id, &root, branch, entries);
                    }
                }
                Err(reason) => reply_error(&device, Some(agent_id), reason),
            }
        }
        PhoneRequest::ListChanges { agent_id } => {
            // Una guardada (cerrada) también: su carpeta es la de su proyecto.
            let root = AGENT_DIRS.lock_or_recover().get(&agent_id).cloned().or_else(|| SAVED.lock_or_recover().get(&agent_id).map(|s| s.root.clone()));
            let Some(root) = root else {
                reply_error(&device, Some(agent_id), crate::i18n::t("pill.phone.code.noFolder").into());
                return;
            };
            let Ok((branch, files)) = tokio::task::spawn_blocking({
                let root = root.clone();
                move || project_changes(&root)
            })
            .await
            else {
                return;
            };
            if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                running.desktop.send_changes(&device, agent_id, &root, branch, files);
            }
        }
        // El canal ya lo revisó y lo mandó: aquí solo se avisa en el PC.
        PhoneRequest::FileFetched { rel_path, size, error, .. } => {
            tracing::info!(equipo = %device, %rel_path, size, ?error, "celular: bajó un archivo del proyecto");
            let name = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
            let (title, body) = match error {
                None => (crate::i18n::t("pill.phone.fetched"), name),
                Some(error) => (crate::i18n::t("pill.phone.fetchFailed"), format!("{name}: {error}")),
            };
            #[cfg(any(windows, target_os = "macos"))]
            crate::platform::tray_icon::notify(title, &body, false, None);
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = (title, body);
        }
        // Un archivo por su ruta (una captura, algo de Descargas): solo de la carpeta del agente
        // o nombrado por él en la conversación, y nunca algo sensible (`chat_paths`).
        PhoneRequest::FetchPath { agent_id, path, req_id } => {
            let root = agent_root(&agent_id);
            let checked = if load_devices().files {
                let wanted = path.clone();
                let agent = agent_id.clone();
                tokio::task::spawn_blocking(move || {
                    chat_paths::check(&chat_paths::Env::current(), &wanted, root.as_deref(), |key| chat_paths::was_mentioned(&agent, key))
                })
                .await
                .unwrap_or(Err(chat_paths::Refusal::NotFound))
            } else {
                Err(chat_paths::Refusal::Disabled)
            };
            if let Err(refusal) = &checked {
                tracing::info!(equipo = %device, %path, ?refusal, "celular: archivo por ruta rechazado");
            }
            let found = checked.map(|file| atic_sync::desktop::FetchedPath { path: file.path, size: file.size }).map_err(chat_paths::Refusal::reason);
            if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                running.desktop.answer_fetch_path(&device, agent_id, req_id, path.replace('\\', "/"), found);
            }
        }
        // Las skills del disco y los comandos que la sesión dijo tener, sin repetir.
        PhoneRequest::ListCommands { agent_id, req_id } => {
            let session = session_commands(&agent_id);
            let root = agent_root(&agent_id);
            let Ok(commands) = tokio::task::spawn_blocking(move || crate::code::link::slash_commands(&session, root.as_deref())).await else {
                return;
            };
            if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                running.desktop.send_commands(&device, req_id, commands);
            }
        }
        // En tarea aparte: git o la ventana pueden tardar y el celular sigue pidiendo cosas.
        PhoneRequest::CodeOp { req_id, op, input } => {
            tokio::spawn(ops::serve(device, req_id, op, input));
        }
        PhoneRequest::ChatHistory { agent_id, req_id, before, limit } => {
            tokio::spawn(watch::history(device, agent_id, req_id, before, limit));
        }
        // En tarea aparte para no bloquear el bucle del celular mientras corren acciones lentas.
        // Como mucho `PHONE_ACTIONS_MAX` a la vez: un celular con un bucle no copa la pill.
        PhoneRequest::ListActions { req_id } => {
            if !load_devices().actions {
                return;
            }
            tokio::spawn(async move {
                let Ok(actions) = tokio::task::spawn_blocking(|| phone_actions_from(&crate::actions::registry().catalog(None, None))).await else {
                    return;
                };
                if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                    running.desktop.send_actions(&device, req_id, actions);
                }
            });
        }
        PhoneRequest::RunAction { req_id, id, input } => {
            if !load_devices().actions {
                return;
            }
            if id.starts_with("phone.") {
                if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                    running.desktop.send_action_result(
                        &device,
                        req_id,
                        false,
                        None,
                        Some("bad_request".to_string()),
                        Some("Las acciones del dominio phone no se ejecutan desde el propio celular.".to_string()),
                    );
                }
                return;
            }
            let parsed = match parse_action_input(&input) {
                Ok(value) => value,
                Err(message) => {
                    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                        running.desktop.send_action_result(&device, req_id, false, None, Some("bad_request".to_string()), Some(message));
                    }
                    return;
                }
            };
            let Some(slot) = PhoneActionSlot::take() else {
                if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                    running.desktop.send_action_result(
                        &device,
                        req_id,
                        false,
                        None,
                        Some("unavailable".to_string()),
                        Some("El PC ya está corriendo varias acciones pedidas desde el celular: espera a que terminen.".to_string()),
                    );
                }
                return;
            };
            tracing::info!(equipo = %device, action = %id, "celular: ejecuta una acción");
            tokio::spawn(async move {
                let who = crate::actions::Requester::Phone(device.clone());
                let outcome = tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    crate::actions::run(&id, parsed, &who)
                })
                .await;
                let (ok, result, code, message) = match outcome {
                    Ok(Ok(reply)) => (true, Some(action_result_payload(reply)), None, None),
                    Ok(Err(fault)) => (false, None, Some(fault.code.to_string()), Some(fault.message)),
                    Err(_) => (false, None, Some("failed".to_string()), Some("La acción se interrumpió antes de terminar.".to_string())),
                };
                if let Some(running) = RUNNING.lock_or_recover().as_ref() {
                    running.desktop.send_action_result(&device, req_id, ok, result, code, message);
                }
            });
        }
    }
}

/// Cuántas acciones pedidas desde el celular pueden correr a la vez.
const PHONE_ACTIONS_MAX: usize = 4;
static PHONE_ACTIONS_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Un cupo de `PHONE_ACTIONS_MAX`: se suelta al soltarse.
struct PhoneActionSlot;

impl PhoneActionSlot {
    fn take() -> Option<Self> {
        PHONE_ACTIONS_RUNNING
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < PHONE_ACTIONS_MAX).then_some(n + 1))
            .ok()
            .map(|_| PhoneActionSlot)
    }
}

impl Drop for PhoneActionSlot {
    fn drop(&mut self) {
        PHONE_ACTIONS_RUNNING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Arma la lista de acciones para el celular: sin el dominio `phone`, que no tiene sentido
/// pedirse a sí mismo desde el propio celular.
fn phone_actions_from(catalog: &serde_json::Value) -> Vec<atic_sync::ActionInfo> {
    catalog
        .get("actions")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id").and_then(serde_json::Value::as_str)?;
            if id.starts_with("phone.") {
                return None;
            }
            // El celular lo lee una persona: título, resumen corto y nombres de campo de las
            // traducciones (`pill.actions.*`), no la descripción larga que leen los agentes.
            let text = |kind: &str| crate::i18n::find(&format!("pill.actions.{kind}.{id}"));
            Some(atic_sync::ActionInfo {
                id: id.to_string(),
                title: text("title").or_else(|| item.get("title").and_then(serde_json::Value::as_str)).unwrap_or(id).to_string(),
                description: text("summary")
                    .or_else(|| item.get("description").and_then(serde_json::Value::as_str))
                    .unwrap_or_default()
                    .to_string(),
                risk: item.get("risk").and_then(serde_json::Value::as_str).unwrap_or("act").to_string(),
                available: item.get("available").and_then(serde_json::Value::as_bool).unwrap_or(false),
                reason: item.get("reason").and_then(serde_json::Value::as_str).map(str::to_string),
                input: item
                    .get("input")
                    .map(|input| for_people(id, input).to_string())
                    .unwrap_or_else(|| r#"{"type":"object","properties":{}}"#.to_string()),
            })
        })
        .collect()
}

/// El schema de entrada con lo que el celular muestra: `title` y una ayuda corta por campo
/// (`pill.actions.field.*` y `pill.actions.hint.*`), y `x-enum-titles` para las opciones
/// (`pill.actions.option.<campo>.<valor>`). Lo que no tiene traducción queda como está.
fn for_people(id: &str, schema: &serde_json::Value) -> serde_json::Value {
    let mut schema = schema.clone();
    let Some(props) = schema.get_mut("properties").and_then(serde_json::Value::as_object_mut) else {
        return schema;
    };
    for (name, prop) in props.iter_mut() {
        let Some(prop) = prop.as_object_mut() else { continue };
        if let Some(title) = crate::i18n::find(&format!("pill.actions.field.{id}.{name}")) {
            prop.insert("title".into(), title.into());
        }
        if let Some(hint) = crate::i18n::find(&format!("pill.actions.hint.{id}.{name}")) {
            prop.insert("description".into(), hint.into());
        }
        let titles: Option<Vec<serde_json::Value>> = prop.get("enum").and_then(serde_json::Value::as_array).map(|values| {
            values
                .iter()
                .map(|value| {
                    let raw = value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string());
                    crate::i18n::find(&format!("pill.actions.option.{name}.{raw}")).map_or(serde_json::Value::String(raw), Into::into)
                })
                .collect()
        });
        if let Some(titles) = titles {
            prop.insert("x-enum-titles".into(), titles.into());
        }
    }
    schema
}

/// Parsea el JSON de entrada que llega desde el celular (vacío o `null` valen como `{}`).
fn parse_action_input(raw: &str) -> Result<serde_json::Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::json!({}));
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|error| format!("entrada JSON inválida: {error}"))?;
    if value.is_null() {
        return Ok(serde_json::json!({}));
    }
    if !value.is_object() {
        return Err("la entrada debe ser un objeto JSON".to_string());
    }
    Ok(value)
}

/// Desenvuelve el `result` interno de `crate::actions::run`, porque `ActionResult` ya lleva
/// `ok: true` y `req_id`.
fn action_result_payload(reply: serde_json::Value) -> String {
    reply.get("result").cloned().unwrap_or(reply).to_string()
}

fn code_command(device: String, request: CodeRequest) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(Command::Code { device, request });
    }
}

/// Se puede poner a Claude en «Omitir permisos» desde el celular: se prendió en
/// Ajustes → Celular o el PC ya está en ese modo.
pub(crate) fn bypass_allowed() -> bool {
    load_devices().bypass
        || AGENTS.lock_or_recover().as_ref().is_some_and(|cards| cards.iter().any(|c| c.chat && c.permission_mode.as_deref() == Some("bypassPermissions") && !c.subagent))
}

/// Contesta `ListProjects` con lo que leyó la ventana (`code::link::projects_for_phone`).
/// La rama de cada proyecto se pregunta a git fuera del hilo de la ventana.
pub fn reply_projects(device: String, found: crate::code::link::PhoneProjects) {
    let Some(rt) = runtime() else {
        return;
    };
    let crate::code::link::PhoneProjects { projects, agents, models } = found;
    rt.spawn(async move {
        let projects = tokio::task::spawn_blocking(move || {
            let mut saved = HashMap::new();
            let projects = projects
                .into_iter()
                .take(atic_sync::MAX_PROJECTS)
                .map(|mut p| {
                    // Sin el historial de la ventana, el del disco.
                    if let (true, Some(root)) = (p.from_disk, &p.root) {
                        for s in crate::code::link::saved_on_disk(root, SAVED_ON_DISK) {
                            if !p.sessions.iter().any(|o| o.id == s.id) {
                                p.sessions.push(s);
                            }
                        }
                        p.sessions.sort_by_key(|s| std::cmp::Reverse(if s.open && s.updated_ms.is_none() { i64::MAX } else { s.updated_ms.unwrap_or(0) }));
                    }
                    if let Some(root) = &p.root {
                        for s in p.sessions.iter().filter(|s| !s.open) {
                            saved.insert(s.id.clone(), Saved { workspace: p.id, root: root.clone(), title: s.title.clone() });
                        }
                    }
                    p
                })
                .map(|p| ProjectInfo {
                    id: p.id.to_string(),
                    name: p.name,
                    branch: p.root.as_deref().and_then(crate::code::git::branch_of),
                    root: p.root.map(|r| r.display().to_string()).unwrap_or_default(),
                    sessions: p
                        .sessions
                        .into_iter()
                        .map(|s| ProjectSession { id: s.id, title: s.title, updated_ms: s.updated_ms, branch: s.branch, open: s.open, busy: s.busy, unread: s.unread, agent: s.agent })
                        .collect(),
                })
                .collect::<Vec<_>>();
            // Se suman: con un reemplazo, las que salieron en `sessions.list` (más atrás que
            // esta lista) dejaban de poder abrirse. Las de un proyecto que ya no está sí salen.
            let here: std::collections::HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
            let mut known = SAVED.lock_or_recover();
            known.retain(|_, s| here.contains(s.workspace.to_string().as_str()));
            known.extend(saved);
            drop(known);
            projects
        })
        .await
        .unwrap_or_default();
        let choices = |list: Vec<(String, String)>| list.into_iter().map(|(id, name)| Choice { id, name }).collect::<Vec<_>>();
        fn named(list: &[(&str, &str)], name: fn(&str) -> &'static str) -> Vec<Choice> {
            list.iter().map(|(id, _)| Choice { id: id.to_string(), name: name(id).to_string() }).collect()
        }
        let efforts = named(&crate::code::config::EFFORTS, crate::code::config::effort_name);
        let modes = named(&crate::code::config::MODES, crate::code::config::mode_name);
        let bypass = tokio::task::spawn_blocking(bypass_allowed).await.unwrap_or(false);
        if let Some(running) = RUNNING.lock_or_recover().as_ref() {
            running.desktop.send_projects(&device, projects, choices(agents), choices(models), efforts, modes, bypass);
        }
    });
}

/// Contesta `NewChat`: la clave de la conversación nueva o por qué no se creó.
pub fn reply_chat(device: &str, req_id: String, result: Result<String, String>) {
    if let Err(error) = &result {
        tracing::warn!(equipo = %device, %error, "celular: no se creó el chat");
    }
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.chat_created(device, req_id, result);
    }
}

/// Avisa al celular que lo que pidió sobre un agente no se pudo hacer.
pub fn reply_error(device: &str, agent_id: Option<String>, reason: String) {
    tracing::info!(equipo = %device, ?agent_id, %reason, "celular: pedido de Atic Code rechazado");
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.code_error(device, agent_id, reason);
    }
}

/// Para lo que el celular pidió sobre un agente y se sabe después si se pudo (lo atiende
/// Atic Code, que puede ser otro proceso): avisa con `reply_error` si falló.
pub fn report_error(device: String, agent_id: String) -> impl FnOnce(Result<(), String>) + Send + 'static {
    move |result| {
        if let Err(reason) = result {
            reply_error(&device, Some(agent_id), reason);
        }
    }
}

/// Los archivos cambiados de `root` (git) más los artefactos de la última semana que git
/// no muestra (los ignora, como `build/outputs`). Corre git y lee el disco: va aparte.
fn project_changes(root: &std::path::Path) -> (Option<String>, Vec<ChangedFile>) {
    let (branch, entries) = crate::code::git::changes_in(root).unwrap_or_default();
    let mut files: Vec<ChangedFile> = entries
        .into_iter()
        .map(|(rel, status, added, removed)| {
            let path = root.join(&rel);
            let size = std::fs::metadata(&path).ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
            ChangedFile {
                mime: atic_sync::project::mime_for(&rel).to_string(),
                binary: size > 0 && looks_binary(&path),
                blocked: atic_sync::project::is_blocked(&rel),
                rel_path: rel,
                status: status.to_string(),
                added: added.min(u32::MAX as usize) as u32,
                removed: removed.min(u32::MAX as usize) as u32,
                size,
                ignored: false,
            }
        })
        .collect();
    let week = std::time::SystemTime::now() - Duration::from_secs(7 * 24 * 3600);
    let artifacts = atic_sync::project::find_artifacts(root, week, CHANGE_ARTIFACTS + 1);
    let more_artifacts = artifacts.len() > CHANGE_ARTIFACTS;
    for artifact in artifacts.into_iter().take(CHANGE_ARTIFACTS) {
        if files.iter().any(|f| f.rel_path == artifact.rel_path) {
            continue;
        }
        files.push(ChangedFile {
            mime: atic_sync::project::mime_for(&artifact.rel_path).to_string(),
            binary: true,
            blocked: false,
            rel_path: artifact.rel_path,
            status: "I".into(),
            added: 0,
            removed: 0,
            size: artifact.size,
            ignored: true,
        });
    }
    say_cut(&mut files, "", more_artifacts);
    (branch, files)
}

/// Cuántos artefactos recientes acompañan a los cambios.
const CHANGE_ARTIFACTS: usize = 50;

/// La lista viaja con un tope de entradas ([`atic_sync::MAX_CHANGED_FILES`]): si no cabe todo,
/// la última lo dice. Va marcada como bloqueada, para que el celular no ofrezca bajarla.
/// `more`: ya venía cortada de antes (no se sabe por cuántas).
fn say_cut(files: &mut Vec<ChangedFile>, prefix: &str, more: bool) {
    let fits = files.len() <= atic_sync::MAX_CHANGED_FILES;
    if fits && !more {
        return;
    }
    let room = atic_sync::MAX_CHANGED_FILES - 1;
    let text = if fits {
        crate::i18n::t("pill.phone.op.git.more").to_string()
    } else {
        crate::i18n::tf("pill.phone.op.git.moreFiles", &[("count", &(files.len() - room))])
    };
    files.truncate(room);
    files.push(ChangedFile {
        rel_path: format!("{prefix}{text}"),
        status: String::new(),
        added: 0,
        removed: 0,
        size: 0,
        mime: "text/plain".into(),
        binary: false,
        ignored: false,
        blocked: true,
    });
}

/// Un archivo con un byte nulo al comienzo es binario (lo mismo que mira git).
fn looks_binary(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 8000];
    std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).is_ok_and(|n| head[..n].contains(&0))
}

/// Dónde trabaja cada agente (id de la tarjeta → carpeta): la raíz de su proyecto
/// para los cambios y los archivos que pide el celular.
static AGENT_DIRS: std::sync::LazyLock<Mutex<HashMap<String, PathBuf>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
/// Las conversaciones guardadas (cerradas) que se le mostraron al celular: id de la
/// sesión → su proyecto, carpeta y título. Con esto se listan sus cambios y archivos y,
/// si se le escribe, se retoma en Atic Code (`historic`).
static SAVED: std::sync::LazyLock<Mutex<HashMap<String, Saved>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Debug)]
struct Saved {
    workspace: u64,
    root: PathBuf,
    title: String,
}

/// La carpeta de trabajo de un agente: la de su tarjeta o, si es una conversación guardada,
/// la de su proyecto.
fn agent_root(agent_id: &str) -> Option<PathBuf> {
    AGENT_DIRS.lock_or_recover().get(agent_id).cloned().or_else(|| SAVED.lock_or_recover().get(agent_id).map(|s| s.root.clone()))
}

/// Los comandos con «/» que dijo tener cada sesión (id de la sesión → nombre y descripción),
/// de las conversaciones de Atic Code abiertas (`set_agents`). Con las skills del disco
/// arman la lista del celular (`PhoneRequest::ListCommands`).
static SESSION_COMMANDS: LazyLock<Mutex<HashMap<String, Vec<(String, String)>>>> = LazyLock::new(Default::default);

fn session_commands(agent_id: &str) -> Vec<(String, String)> {
    SESSION_COMMANDS.lock_or_recover().get(agent_id).cloned().unwrap_or_default()
}

/// Lo que se mira en vivo, al celular: antes de mandarlo se anotan las rutas que el agente
/// nombró, que son las que el celular puede pedir fuera del proyecto (`chat_paths`).
fn send_entries(device: &str, agent_id: &str, entries: Vec<atic_sync::AgentEntry>, reset: bool) -> bool {
    chat_paths::note_entries(agent_id, &entries);
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.agent_entries(device, agent_id.to_string(), entries, reset))
}

/// Una conversación guardada que el celular vio: su proyecto y su título.
pub fn historic(session: &str) -> Option<(u64, String)> {
    SAVED.lock_or_recover().get(session).map(|s| (s.workspace, s.title.clone()))
}

/// El explorador de Archivos del celular pide una carpeta por `ListChanges` con este
/// id: `tree:<espacio>:<carpeta>:<ruta>`. `<carpeta>` es el índice de la carpeta del
/// espacio (vacío: la lista de carpetas, si hay más de una) y `<ruta>`, la subcarpeta
/// relativa con `/`. Lo listado se puede bajar con ese mismo id (`FetchFile`).
const TREE: &str = "tree:";
/// El tipo de una entrada que es carpeta; una carpeta del espacio lleva su índice en `added`.
const DIR_MIME: &str = "inode/directory";
const ROOT_MIME: &str = "inode/x-atic-root";
/// Lo que no se muestra en el explorador (el PC tampoco lo lista).
const TREE_HIDDEN: &[&str] = &[".git"];
/// Como `<ruta>`, busca por nombre en toda la carpeta (`tree:5:0:?find=chat.rs`): el
/// celular abre así una ruta del chat que no está donde dice (`chat.rs`,
/// `src/code/chat.rs` cuando vive en `apps/atic/src/code/chat.rs`). Un celular viejo
/// no lo pide; un PC viejo lo toma por una carpeta que no existe y contesta un error.
const TREE_FIND: &str = "?find=";
/// Cuántas entradas se recorren al buscar, como mucho (el tope del índice del panel Archivos).
const TREE_WALK_MAX: usize = 60_000;

/// Los archivos que se llaman `name` en `root`, recorrida como el panel Archivos
/// (respeta `.gitignore`, sin `.git`), con su ruta desde `root`: lo modificado hace
/// menos primero. Un nombre con carpeta o `..` no se busca.
fn find_in_tree(root: &std::path::Path, name: &str) -> Vec<ChangedFile> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return Vec::new();
    }
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut found: Vec<(std::time::SystemTime, ChangedFile)> = Vec::new();
    let mut walker = walker.flatten();
    for entry in walker.by_ref().take(TREE_WALK_MAX) {
        if entry.file_name() != name || !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let meta = entry.metadata().ok();
        found.push((
            meta.as_ref().and_then(|m| m.modified().ok()).unwrap_or(std::time::UNIX_EPOCH),
            ChangedFile {
                rel_path: rel.to_string_lossy().replace('\\', "/"),
                status: String::new(),
                added: 0,
                removed: 0,
                size: meta.map_or(0, |m| m.len()),
                mime: atic_sync::project::mime_for(name).into(),
                binary: false,
                ignored: false,
                blocked: false,
            },
        ));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut files: Vec<ChangedFile> = found.into_iter().map(|(_, file)| file).collect();
    say_cut(&mut files, "", walker.next().is_some());
    files
}

/// Lista una carpeta para el explorador del celular: su raíz y sus entradas (carpetas
/// primero, después archivos, por nombre). Lee el disco: fuera del hilo de la ventana.
fn list_tree(id: &str) -> Result<(PathBuf, Vec<ChangedFile>), String> {
    let mut parts = id.strip_prefix(TREE).unwrap_or_default().splitn(3, ':');
    let (Some(ws), Some(index), Some(sub)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(crate::i18n::t("pill.phone.code.noFolder").into());
    };
    let workspaces = crate::kit::workspaces::Workspaces::load();
    let folders = ws.parse::<u64>().ok().and_then(|ws| workspaces.get(ws)).map(|w| w.folders.clone()).unwrap_or_default();
    let Some(first) = folders.first().cloned() else {
        return Err(crate::i18n::t("pill.phone.code.noFolder").into());
    };
    // Con varias carpetas, primero cuáles hay.
    if index.is_empty() && folders.len() > 1 {
        let roots = folders
            .iter()
            .enumerate()
            .map(|(i, f)| ChangedFile {
                rel_path: format!("{}/", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.display().to_string())),
                status: String::new(),
                added: i as u32,
                removed: 0,
                size: 0,
                mime: ROOT_MIME.into(),
                binary: false,
                ignored: false,
                blocked: false,
            })
            .collect();
        return Ok((first, roots));
    }
    let root = index.parse::<usize>().ok().and_then(|i| folders.get(i).cloned()).unwrap_or(first);
    if let Some(name) = sub.strip_prefix(TREE_FIND) {
        let found = find_in_tree(&root, name);
        return Ok((root, found));
    }
    let dir = if sub.is_empty() {
        root.clone()
    } else {
        let clean = atic_sync::project::clean_parts(sub).ok_or_else(|| crate::i18n::t("pill.phone.code.noFolder").to_string())?;
        clean.iter().fold(root.clone(), |p, part| p.join(part))
    };
    let prefix = if sub.is_empty() { String::new() } else { format!("{}/", sub.trim_end_matches('/')) };
    let read = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
    let mut entries: Vec<ChangedFile> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if TREE_HIDDEN.contains(&name.as_str()) {
                return None;
            }
            let meta = e.metadata().ok()?;
            let is_dir = meta.is_dir();
            Some(ChangedFile {
                rel_path: if is_dir { format!("{prefix}{name}/") } else { format!("{prefix}{name}") },
                status: String::new(),
                added: 0,
                removed: 0,
                size: if is_dir { 0 } else { meta.len() },
                mime: if is_dir { DIR_MIME.into() } else { atic_sync::project::mime_for(&name).into() },
                binary: false,
                ignored: false,
                blocked: false,
            })
        })
        .collect();
    entries.sort_by_key(|f| (f.mime != DIR_MIME, f.rel_path.to_lowercase()));
    say_cut(&mut entries, &prefix, false);
    Ok((root, entries))
}

/// Cuántas conversaciones guardadas por proyecto se leen del disco.
const SAVED_ON_DISK: usize = 40;
/// Desde cuándo trabaja cada agente en su turno: al terminar se buscan los artefactos
/// que dejó (`artifacts_after_turn`).
static TURNS: std::sync::LazyLock<Mutex<HashMap<String, std::time::SystemTime>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
/// Los artefactos ya avisados (agente, ruta y fecha): uno que no cambió no se repite.
static ANNOUNCED: std::sync::LazyLock<Mutex<HashSet<(String, String, std::time::SystemTime)>>> = std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));
/// Artefactos que se avisan por turno, como mucho.
const MAX_ARTIFACTS_PER_TURN: usize = 5;
/// Holgura hacia atrás al marcar el inicio de un turno: el barrido que lo ve trabajando
/// llega un poco después de que empezó.
const TURN_SLACK: Duration = Duration::from_secs(30);

/// Qué agentes empezaron o terminaron un turno según las tarjetas de ahora: los que
/// terminaron, con desde cuándo trabajaban. Olvida a los que ya no están.
fn turn_changes(turns: &mut HashMap<String, std::time::SystemTime>, cards: &[AgentCard], now: std::time::SystemTime) -> Vec<(String, std::time::SystemTime)> {
    let mut ended = Vec::new();
    for card in cards {
        let working = card.status == AgentStatus::Working;
        match (working, turns.contains_key(&card.id)) {
            (true, false) => {
                turns.insert(card.id.clone(), now - TURN_SLACK);
            }
            (false, true) => {
                if let Some(start) = turns.remove(&card.id) {
                    ended.push((card.id.clone(), start));
                }
            }
            _ => {}
        }
    }
    turns.retain(|id, _| cards.iter().any(|c| &c.id == id));
    ended
}

/// Busca, fuera del hilo de la ventana, los artefactos que dejó el turno de `agent_id`
/// y se los avisa a los celulares que bajan archivos de proyecto.
fn artifacts_after_turn(agent_id: String, root: PathBuf, since: std::time::SystemTime) {
    let Some(desktop) = RUNNING.lock_or_recover().as_ref().map(|r| r.desktop.clone()) else {
        return;
    };
    if !load_devices().files {
        return;
    }
    let Some(rt) = runtime() else {
        return;
    };
    rt.spawn(async move {
        let found = tokio::task::spawn_blocking({
            let root = root.clone();
            move || atic_sync::project::find_artifacts(&root, since, MAX_ARTIFACTS_PER_TURN)
        })
        .await
        .unwrap_or_default();
        for artifact in found {
            let key = (agent_id.clone(), artifact.rel_path.clone(), artifact.modified);
            if !ANNOUNCED.lock_or_recover().insert(key) {
                continue;
            }
            let sent = desktop.artifact_ready(&agent_id, &root, &artifact.rel_path, artifact.size);
            tracing::info!(%agent_id, ruta = %artifact.rel_path, celulares = sent, "celular: artefacto nuevo avisado");
        }
    });
}

/// Lo que mira cada celular en vivo: su tarea, para cortarla.
static WATCHES: std::sync::LazyLock<Mutex<HashMap<String, tokio::task::AbortHandle>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
/// Al empezar a mirar, cuántas líneas hacia atrás.
const WATCH_LINES: usize = 200;
/// Cada cuánto se mira si el agente escribió algo.
const WATCH_EVERY: Duration = Duration::from_millis(700);

fn stop_watch(device: &str) {
    if let Some(task) = WATCHES.lock_or_recover().remove(device) {
        task.abort();
    }
}

fn agent_output(device: &str, agent_id: &str, lines: Vec<String>, reset: bool) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.agent_output(device, agent_id.to_string(), lines, reset))
}

/// Manda al celular las últimas líneas de la sesión `agent_id` y después lo
/// que va escribiendo, hasta que deja de mirar o se desconecta.
async fn watch_agent(device: String, agent_id: String) {
    // Uno que entiende parches recibe solo lo que cambia, venga de donde venga.
    if watch::wanted(&device) {
        return watch::run(device, agent_id).await;
    }
    let id = agent_id.clone();
    let Ok(Some(mut transcript)) = tokio::task::spawn_blocking(move || crate::agents::Transcript::open(&id)).await else {
        // Sin registro en disco (OpenCode, Cursor, Grok…): lo que tiene Atic Code.
        return watch_chat(device, agent_id).await;
    };
    if rich_phone(&device) {
        return watch_entries(device, agent_id, transcript).await;
    }
    let mut lines = transcript.read();
    let skip = lines.len().saturating_sub(WATCH_LINES);
    lines.drain(..skip);
    if !agent_output(&device, &agent_id, lines, true) {
        return;
    }
    loop {
        tokio::time::sleep(WATCH_EVERY).await;
        let lines = transcript.read();
        if !lines.is_empty() && !agent_output(&device, &agent_id, lines, false) {
            return;
        }
    }
}

/// Un celular que dibuja la conversación como chat la recibe por partes, con
/// Markdown e imágenes; uno viejo, en líneas.
fn rich_phone(device: &str) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|r| r.desktop.phone_features(device).iter().any(|f| f == feature::AGENTS))
}

/// Al empezar a mirar por partes, en cuántas de las últimas van las imágenes (achicarlas
/// cuesta: las de más atrás van sin ellas).
pub(crate) const WATCH_ENTRIES: usize = 60;

/// Cuántas partes hacia atrás al empezar a mirar: las de una conversación de Atic Code
/// (en memoria, sin imágenes) y las de un registro de Claude o Codex (`watch_entries`).
/// Con 60, lo más viejo de una sesión larga no se veía en el celular. 200 partes de las
/// sesiones largas de Atic Code son unos 200–450 KB: caben bajo el tope de 1 MB de
/// `cap_entries`, que sigue mandando.
pub(crate) const CODE_WATCH_ENTRIES: usize = 200;

/// Las conversaciones de Atic Code que algún celular mira y no tienen registro en
/// disco. La ventana deja aquí sus partes cada segundo (`publish_chat`).
static CHAT_WATCH: std::sync::LazyLock<Mutex<HashMap<String, ChatWatch>>> = std::sync::LazyLock::new(Default::default);

#[derive(Default)]
struct ChatWatch {
    /// Cuántas tareas la miran (dos celulares pueden mirar la misma).
    watchers: usize,
    /// `None` mientras la ventana no la busca; `Some(None)` si no la encontró.
    seen: Option<Option<crate::agents::ChatEntries>>,
    /// Sube con cada cambio de `seen`.
    version: u64,
}

/// Mientras vive, la conversación sigue en `CHAT_WATCH`. Se suelta también cuando
/// se corta la tarea (`stop_watch`): cortarla suelta lo que tenía.
struct ChatWatchGuard(String);

impl ChatWatchGuard {
    fn new(session: &str) -> Self {
        CHAT_WATCH.lock_or_recover().entry(session.to_string()).or_default().watchers += 1;
        Self(session.to_string())
    }
}

impl Drop for ChatWatchGuard {
    fn drop(&mut self) {
        let mut watches = CHAT_WATCH.lock_or_recover();
        if let Some(watch) = watches.get_mut(&self.0) {
            watch.watchers = watch.watchers.saturating_sub(1);
            if watch.watchers == 0 {
                watches.remove(&self.0);
            }
        }
    }
}

/// Las sesiones que algún celular mira sin registro en disco: la ventana de Atic
/// Code busca sus conversaciones (`code::link::publish_watched`).
pub fn watched_chats() -> Vec<String> {
    CHAT_WATCH.lock_or_recover().keys().cloned().collect()
}

/// Lo que la ventana encontró de la sesión `session` (`None`: no es suya).
pub fn publish_chat(session: &str, found: Option<crate::agents::ChatEntries>) {
    let mut watches = CHAT_WATCH.lock_or_recover();
    if let Some(watch) = watches.get_mut(session) {
        if watch.seen.as_ref() != Some(&found) {
            watch.seen = Some(found);
            watch.version += 1;
        }
    }
}

/// Cuánto se espera a que la ventana diga si tiene la conversación: pasa cada segundo.
const CHAT_WAIT: Duration = Duration::from_secs(4);
/// Cada cuánto, a lo más, se manda la conversación entera mientras llega una respuesta.
const CHAT_RESET_EVERY: Duration = Duration::from_secs(2);

/// `watch_agent` desde la conversación en memoria de Atic Code: lo que escribe un agente
/// ACP no queda en un archivo. Con el mismo ritmo que el registro (`WATCH_EVERY`).
async fn watch_chat(device: String, agent_id: String) {
    let not_found = || {
        agent_output(&device, &agent_id, vec![crate::i18n::t("pill.phone.agentNotFound").into()], true);
    };
    // Un celular viejo la pide en líneas: para esa no hay.
    if !rich_phone(&device) {
        return not_found();
    }
    let _guard = ChatWatchGuard::new(&agent_id);
    let mut sent: Option<crate::agents::ChatEntries> = None;
    let mut version = 0;
    let started = Instant::now();
    let mut last_reset = started;
    loop {
        let seen = {
            let watches = CHAT_WATCH.lock_or_recover();
            watches.get(&agent_id).filter(|w| w.version != version).map(|w| (w.version, w.seen.clone()))
        };
        match seen {
            Some((now_version, Some(Some(now)))) => {
                let update = chat_update(sent.as_ref(), &now);
                // Mandar todo de nuevo (un texto que sigue llegando) a lo más cada
                // `CHAT_RESET_EVERY`; mientras, se vuelve a mirar en la próxima vuelta.
                let resets = update.as_ref().is_some_and(|(_, reset)| *reset);
                if !(resets && sent.is_some() && last_reset.elapsed() < CHAT_RESET_EVERY) {
                    version = now_version;
                    if let Some((entries, reset)) = update {
                        if reset {
                            last_reset = Instant::now();
                        }
                        if !send_entries(&device, &agent_id, entries, reset) {
                            return;
                        }
                    }
                    sent = Some(now);
                }
            }
            // Se cerró la conversación (o la ventana) mientras se miraba: queda lo que se vio.
            Some((now_version, _)) if sent.is_some() => version = now_version,
            Some((_, Some(None))) => return not_found(),
            _ if sent.is_none() && started.elapsed() >= CHAT_WAIT => return not_found(),
            _ => {}
        }
        tokio::time::sleep(WATCH_EVERY).await;
    }
}

/// Lo que hay que mandar al celular para pasar de `sent` a `now`: lo nuevo al final y
/// el estado nuevo de las herramientas, o todo de nuevo (`reset`) si cambió otra cosa
/// (un texto que sigue llegando, un Rewind). `None`: no cambió nada.
fn chat_update(sent: Option<&crate::agents::ChatEntries>, now: &crate::agents::ChatEntries) -> Option<(Vec<atic_sync::AgentEntry>, bool)> {
    let all = || Some((now.entries.iter().map(|(_, entry)| entry.clone()).collect::<Vec<_>>(), true));
    let Some(sent) = sent else {
        return all();
    };
    fn find<'a>(entries: &'a [(crate::agents::ChatKey, atic_sync::AgentEntry)], key: &crate::agents::ChatKey) -> Option<&'a atic_sync::AgentEntry> {
        entries.iter().find(|(k, _)| k == key).map(|(_, entry)| entry)
    }
    // Lo mandado que ya no está: bien si quedó antes de las últimas; si no, se borró algo.
    if sent.entries.iter().any(|(key, _)| key.0 >= now.start && find(&now.entries, key).is_none()) {
        return all();
    }
    let last = sent.entries.last().map(|(key, _)| *key);
    let mut updates = Vec::new();
    for (key, entry) in &now.entries {
        match find(&sent.entries, key) {
            Some(old) if old == entry => {}
            Some(old) => match tool_progress(old, entry) {
                Some(update) => updates.push(update),
                None => return all(),
            },
            None if last.is_none_or(|last| *key > last) => updates.push(entry.clone()),
            None => return all(),
        }
    }
    (!updates.is_empty()).then_some((updates, false))
}

/// Si de `old` a `new` solo cambió el estado o la salida de una herramienta, la entrada
/// que la completa en el celular (mismo id, sin texto: `AgentEntry::tool`).
fn tool_progress(old: &atic_sync::AgentEntry, new: &atic_sync::AgentEntry) -> Option<atic_sync::AgentEntry> {
    let (Some(before), Some(after)) = (&old.tool, &new.tool) else {
        return None;
    };
    let same = old.text == new.text
        && !after.id.is_empty()
        && before.id == after.id
        && before.verb == after.verb
        && before.target == after.target
        && before.diff == after.diff;
    same.then(|| atic_sync::AgentEntry {
        kind: atic_sync::EntryKind::Tool,
        text: String::new(),
        images: Vec::new(),
        tool: Some(atic_sync::ToolCall { verb: String::new(), target: String::new(), diff: None, ..after.clone() }),
    })
}

/// `watch_agent` por partes (`AgentEntries`). Leer achica imágenes: va aparte.
async fn watch_entries(device: String, agent_id: String, transcript: crate::agents::Transcript) {
    let mut transcript = Some(transcript);
    let mut first = true;
    let mut secrets = HashSet::new();
    loop {
        if !first {
            tokio::time::sleep(WATCH_EVERY).await;
        }
        let Some(mut current) = transcript.take() else {
            return;
        };
        let Ok((back, mut entries)) = tokio::task::spawn_blocking(move || {
            // Al empezar, las últimas `CODE_WATCH_ENTRIES` (las conversaciones de Claude de
            // Atic Code vienen por aquí), con imágenes solo en las últimas `WATCH_ENTRIES`:
            // achicar las de toda la historia cada vez que se mira costaría.
            let entries = if first { current.first_entries(CODE_WATCH_ENTRIES, WATCH_ENTRIES) } else { current.read_entries(None) };
            (current, entries)
        })
        .await
        else {
            return;
        };
        transcript = Some(back);
        if !first && entries.is_empty() {
            continue;
        }
        drop_secret_outputs(&mut entries, &mut secrets);
        if !send_entries(&device, &agent_id, entries, first) {
            return;
        }
        first = false;
    }
}

/// La salida de una herramienta que toca un archivo con claves llega aparte de su llamada: se
/// le saca antes de que reemplace el aviso en el celular (por parches ya va junta).
fn drop_secret_outputs(entries: &mut [atic_sync::AgentEntry], secrets: &mut HashSet<String>) {
    for tool in entries.iter_mut().filter_map(|entry| entry.tool.as_mut()) {
        if tool.detail.as_deref() == Some(crate::agents::hidden()) {
            secrets.insert(tool.id.clone());
        } else if secrets.contains(&tool.id) {
            tool.detail = None;
        }
    }
}

/// Lo último que mandó el celular con Compartir (archivos sueltos, no
/// reuniones), lo más nuevo primero: «Recibido del celular» en el notch.
static RECEIVED: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);
const MAX_RECEIVED: usize = 8;

/// Lo recibido que sigue en su lugar (lo movido o borrado sale de la lista).
pub fn received() -> Vec<PathBuf> {
    let mut slot = RECEIVED.lock_or_recover();
    let list = slot.get_or_insert_with(|| {
        data_file("phone-received.json")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    });
    list.retain(|path| path.exists());
    list.clone()
}

/// Lo último que se mandó al celular desde el PC, lo más nuevo primero (`phone-sent.json`).
static SENT: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);

/// Lo que se mandó al celular y sigue en el disco: el panel Celular lo muestra junto a lo recibido.
pub fn sent() -> Vec<PathBuf> {
    let mut slot = SENT.lock_or_recover();
    let list = slot.get_or_insert_with(|| {
        data_file("phone-sent.json")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    });
    list.retain(|path| path.exists());
    list.clone()
}

fn remember_sent(path: &std::path::Path) {
    let mut list = sent();
    push_recent(&mut list, path.to_path_buf(), MAX_RECEIVED);
    if let Some(file) = data_file("phone-sent.json") {
        let _ = std::fs::write(file, serde_json::to_string(&list).unwrap_or_default());
    }
    *SENT.lock_or_recover() = Some(list);
    alerts_changed();
}

/// Pone `path` primero sin repetirlo y deja a lo más `max`.
fn push_recent(list: &mut Vec<PathBuf>, path: PathBuf, max: usize) {
    list.retain(|p| *p != path);
    list.insert(0, path);
    list.truncate(max);
}

fn remember_received(path: &std::path::Path) {
    let mut list = received();
    list.retain(|p| p != path);
    list.insert(0, path.to_path_buf());
    list.truncate(MAX_RECEIVED);
    if let Some(file) = data_file("phone-received.json") {
        let _ = std::fs::write(file, serde_json::to_string(&list).unwrap_or_default());
    }
    *RECEIVED.lock_or_recover() = Some(list);
    alerts_changed();
}

/// Una foto o captura que el portapapeles sabe pegar (PNG o JPEG).
pub fn is_image(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
}

/// Copia al portapapeles un archivo recibido: la imagen misma si es una foto;
/// si no, el archivo (para pegarlo en el Finder o en un chat).
pub fn copy_received(path: &std::path::Path) -> Result<(), String> {
    if is_image(path) {
        return std::fs::read(path).map_err(|e| e.to_string()).and_then(|data| paste_image(&data));
    }
    crate::clip_image::write_files(&[path.to_string_lossy().into_owned()])
}

/// Lo que mandó el celular, de `phone-inbox` a Descargas/Atic, con un aviso.
/// Una foto queda además en el portapapeles, lista para pegar.
/// Una reunión (el audio y su transcripción llegan aparte, con el mismo `id`)
/// va junta a Descargas/Atic/Reuniones/<fecha> <título>.
fn receive_file(device: &str, header: FileHeader, path: PathBuf) {
    if header.kind == FileKind::Attachment {
        return ops::attachments::keep(device, &header, path);
    }
    let Some(downloads) = crate::paths::home().map(|home| home.join("Downloads").join("Atic")) else {
        return;
    };
    let (dir, notice) = match header.kind {
        FileKind::File | FileKind::Attachment => (downloads, crate::i18n::t("pill.phone.fromPhone")),
        FileKind::Meeting => (downloads.join("Reuniones").join(meeting_folder(header.meta.as_deref())), crate::i18n::t("pill.phone.meetingFromPhone")),
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
        tracing::warn!(%error, "celular: no se pudo crear la carpeta del archivo");
        return;
    }
    let name = if header.name.trim().is_empty() { "archivo".to_string() } else { safe_name(&header.name) };
    let Some(target) = unique_path(&dir.join(name)) else {
        tracing::warn!("celular: no quedó un nombre libre para lo que mandó");
        return;
    };
    // `rename` no cruza volúmenes: si falla, copiar y borrar.
    let moved = std::fs::rename(&path, &target).or_else(|_| std::fs::copy(&path, &target).and_then(|_| std::fs::remove_file(&path)));
    if let Err(error) = moved {
        tracing::warn!(%error, "celular: no se pudo guardar lo que mandó");
        let _ = std::fs::remove_file(&target);
        return;
    }
    if header.kind == FileKind::File {
        mark_downloaded(&target);
        remember_received(&target);
        crate::events::emit("phone.file_received", serde_json::json!({ "device": device, "path": target.display().to_string() }));
    }
    let shown = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Una reunión entra también a Reuniones, donde se transcribe y resume.
    if header.kind == FileKind::Meeting {
        match crate::meetings::import_phone_meeting(header.meta.as_deref(), &dir, &target) {
            Ok(Some(title)) => {
                #[cfg(any(windows, target_os = "macos"))]
                crate::platform::tray_icon::notify(crate::i18n::t("pill.phone.meetingFromPhone"), &crate::i18n::tf("pill.phone.meetingImported", &[("title", &title)]), false, None);
                let _ = title;
                return;
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "celular: no se pudo importar la reunión"),
        }
        // La otra mitad (la transcripción) llega sin aviso propio.
        if !crate::meetings::is_audio_name(&target) {
            return;
        }
    }
    // Con varias fotos a la vez, la última es la que queda para pegar.
    let copied = header.kind == FileKind::File
        && is_image(&target)
        && copy_received(&target).inspect_err(|error| tracing::warn!(%error, "celular: no se pudo copiar la foto")).is_ok();
    let key = if copied { "pill.phone.copiedAndSaved" } else { "pill.phone.savedIn" };
    #[cfg(any(windows, target_os = "macos"))]
    crate::platform::tray_icon::notify(notice, &crate::i18n::tf(key, &[("shown", &shown), ("dir", &dir.display())]), false, None);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (notice, shown, key);
}

/// La carpeta de una reunión del celular: «2026-10-23 Reunión con Ana», con la
/// fecha de `startedAt` (epoch en ms) y el título de su JSON.
fn meeting_folder(meta: Option<&str>) -> String {
    let meta: serde_json::Value = meta.and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
    let title = meta.get("title").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()).unwrap_or("Reunión");
    let date = meta
        .get("startedAt")
        .and_then(|t| t.as_i64())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|at| at.with_timezone(&chrono::Local).format("%Y-%m-%d %H.%M").to_string());
    safe_name(&match date {
        Some(date) => format!("{date} {title}"),
        None => title.to_string(),
    })
}

/// Sin barras ni caracteres que Windows no acepta en un nombre (ni los
/// invisibles que lo hacen leer distinto, ni CON, NUL…: lo de `atic_sync`).
fn safe_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if matches!(c, '/' | '\\') { '-' } else { c }).collect();
    atic_sync::proto::safe_file_name(&clean)
}

/// Lo que llega del celular viene de afuera: Windows (SmartScreen) y macOS
/// (Gatekeeper) avisan antes de abrirlo, como con lo que baja el navegador.
fn mark_downloaded(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let mut zone = path.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        let _ = std::fs::write(zone, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine"])
            .arg(format!("0081;{:x};Atic;", chrono::Utc::now().timestamp()))
            .arg(path)
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = path;
}

/// `foto.jpg` → `foto (2).jpg` si ya existe: no pisa nada. Lo deja creado
/// vacío, para que otro archivo que llega a la vez no tome el mismo nombre.
fn unique_path(path: &std::path::Path) -> Option<PathBuf> {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("archivo");
    let ext = path.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    let parent = path.parent().unwrap_or(std::path::Path::new("."));
    std::iter::once(path.to_path_buf())
        .chain((2..10_000).map(|n| parent.join(format!("{stem} ({n}){ext}"))))
        .find(|p| std::fs::OpenOptions::new().write(true).create_new(true).open(p).is_ok())
}

/// Lo que suena en el celular, como una fuente más de `media`.
fn show_phone_media(device_id: String, media: Option<MediaState>, art: Option<Vec<u8>>) {
    let Some(player) = MEDIA.get() else {
        return;
    };
    let track = media.filter(|m| !m.title.trim().is_empty()).map(|m| crate::media::Track {
        id: crate::media::PHONE_SOURCE.to_string(),
        title: m.title,
        artist: m.artist,
        source: crate::i18n::t("settings.nav.phone").to_string(),
        playing: m.playing,
        art: art.as_deref().and_then(crate::media::mini_art),
        ..Default::default()
    });
    *PHONE_MEDIA_DEVICE.lock_or_recover() = track.as_ref().map(|_| device_id);
    player.set_phone(track);
}

/// Pausa, siguiente o anterior en el celular que suena.
pub fn media_control(control: Control) {
    let command = match control {
        Control::Toggle => PcCommand::MediaToggle,
        Control::Next => PcCommand::MediaNext,
        Control::Previous => PcCommand::MediaPrev,
        _ => return,
    };
    let Some(device) = PHONE_MEDIA_DEVICE.lock_or_recover().clone() else {
        return;
    };
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.phone_media_command(&device, command);
    }
}

/// Entrada hacia el celular que comparte pantalla.
pub fn phone_input(device: &str, event: atic_sync::InputEvent) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|r| r.desktop.phone_input(device, event))
}

/// El puntero del PC sobre el cuadro que ese celular mira (0..1; fuera del cuadro,
/// `visible: false`), para que lo dibuje encima del video. Solo sale a quien
/// anunció [`feature::SCREEN_CURSOR`] y a ~60 Hz como mucho (lo frena `atic-sync`).
pub fn phone_cursor(device: &str, x: f32, y: f32, visible: bool) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|r| r.desktop.send_cursor(device, x, y, visible))
}

pub fn phone_screen_control(device: &str) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|r| r.desktop.phone_screen_control(device))
}

/// El celular sabe que se le puede pedir el control (aunque todavía no lo haya permitido).
pub fn can_request_control(device: &str) -> bool {
    RUNNING
        .lock_or_recover()
        .as_ref()
        .is_some_and(|r| r.desktop.phone_features(device).iter().any(|f| f == feature::CONTROL_REQUEST))
}

/// Le pide al celular que deje controlarlo: allá aparece un cuadro para permitirlo.
pub fn request_control(device: &str) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|r| r.desktop.request_control(device))
}

/// Todos los celulares conectados ahora (ids, siempre en el mismo orden).
/// Sin leer el disco: alcanza con el canal abierto.
pub fn connected_ids() -> Vec<String> {
    let guard = RUNNING.lock_or_recover();
    let Some(running) = guard.as_ref() else {
        return Vec::new();
    };
    let mut ids: Vec<String> = running.connected.iter().cloned().collect();
    ids.sort();
    ids
}

/// Lo que anunció ese celular al conectarse ([`feature`]); vacío si no está
/// conectado o el canal no está abierto.
pub fn phone_features(device: &str) -> Vec<String> {
    RUNNING.lock_or_recover().as_ref().map_or_else(Vec::new, |running| running.desktop.phone_features(device))
}

/// Hace sonar el celular para encontrarlo; `false` para que se calle.
pub fn ring_phone(device: &str, on: bool) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.ring_phone(device, on))
}

/// Los celulares conectados que saben hacer `f`, siempre en el mismo orden.
/// Sin leer el disco: se llama al dibujar.
fn connected_with(f: &str) -> Vec<String> {
    let guard = RUNNING.lock_or_recover();
    let Some(running) = guard.as_ref() else {
        return Vec::new();
    };
    let mut ids: Vec<String> =
        running.connected.iter().filter(|id| running.desktop.phone_features(id).iter().any(|x| x == f)).cloned().collect();
    ids.sort();
    ids
}

/// Pide una foto al celular conectado (a uno, si hay varios): abre su
/// cámara y la foto llega al portapapeles. `false` si no hay a quién.
pub fn take_photo() -> bool {
    connected_with(feature::PHOTO).first().is_some_and(|device| ask_photo(device))
}

/// Pide una foto a un celular en particular: abre su cámara y la foto llega al
/// portapapeles. `false` si no está conectado, no anunció [`feature::PHOTO`]
/// o no salió el pedido — sin caer en otro celular en silencio.
pub fn take_photo_from(device: &str) -> bool {
    connected_with(feature::PHOTO).iter().any(|id| id.as_str() == device) && ask_photo(device)
}

/// El pedido de foto en sí, a un equipo ya revisado: lo manda y anota cuándo
/// se le pidió, para pegar solo esa foto aunque el portapapeles compartido
/// esté apagado.
fn ask_photo(device: &str) -> bool {
    let asked = RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.take_photo(device));
    if asked {
        PHOTO_ASKED.lock_or_recover().insert(device.to_string(), Instant::now());
    }
    asked
}

/// A qué celular se le pidió una foto y cuándo: solo esa se pega (aunque el
/// portapapeles compartido esté apagado).
static PHOTO_ASKED: std::sync::LazyLock<Mutex<HashMap<String, Instant>>> = std::sync::LazyLock::new(Default::default);
/// Lo que se espera la foto pedida (abrir la cámara, encuadrar, sacarla).
const PHOTO_WAIT: Duration = Duration::from_secs(10 * 60);

/// Si se le pidió una foto a ese celular hace poco; la pregunta la gasta.
fn photo_was_asked(device: &str) -> bool {
    let mut asked = PHOTO_ASKED.lock_or_recover();
    asked.retain(|_, at| at.elapsed() < PHOTO_WAIT);
    asked.remove(device).is_some()
}

/// Si hay un celular conectado que sabe abrir enlaces.
pub fn can_open_links() -> bool {
    !connected_with(feature::LINKS).is_empty()
}

/// Abre el enlace en el navegador del celular conectado (en uno, si hay
/// varios). `false` si no salió.
pub fn open_on_phone(url: &str) -> bool {
    connected_with(feature::LINKS).first().is_some_and(|device| open_url_on(device, url))
}

/// Abre el enlace en el navegador de un celular en particular. `false` si no
/// está conectado, no anunció [`feature::LINKS`], la URL no es web o no
/// salió — sin caer en otro celular en silencio.
pub fn open_on_phone_for(device: &str, url: &str) -> bool {
    if !connected_with(feature::LINKS).iter().any(|id| id.as_str() == device) {
        return false;
    }
    // Pendiente hasta que el celular cuente qué pasó (`PhoneRequest::UrlResult`).
    note_link_result(device, url, None);
    open_url_on(device, url)
}

/// Lo que se sabe de los enlaces mandados a cada celular: `None` mientras el celular no
/// cuente qué pasó (pregunta antes de abrir, o quedó en una notificación), `Some(abierto)`
/// después. Se olvidan a las 24 h.
static LINK_RESULTS: LazyLock<Mutex<HashMap<(String, String), (Option<bool>, Instant)>>> = LazyLock::new(Default::default);
const LINK_RESULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn note_link_result(device: &str, url: &str, opened: Option<bool>) {
    let mut results = LINK_RESULTS.lock_or_recover();
    results.retain(|_, (_, at)| at.elapsed() < LINK_RESULT_TTL);
    results.insert((device.to_string(), url.trim().to_string()), (opened, Instant::now()));
}

/// Qué pasó con `url` en `device` (o en el último celular al que se mandó, sin `device`):
/// `None` si no se le mandó (o pasó más de un día), `Some((equipo, None))` si sigue
/// pendiente, `Some((equipo, Some(abierto)))` si el celular ya contó.
pub fn link_result(device: Option<&str>, url: &str) -> Option<(String, Option<bool>)> {
    let results = LINK_RESULTS.lock_or_recover();
    results
        .iter()
        .filter(|((d, u), (_, at))| u == url.trim() && device.map_or(true, |wanted| wanted == d) && at.elapsed() < LINK_RESULT_TTL)
        .max_by_key(|(_, (_, at))| *at)
        .map(|((d, _), (opened, _))| (d.clone(), *opened))
}

/// El envío del enlace en sí, a un equipo ya revisado.
fn open_url_on(device: &str, url: &str) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.open_url(device, url.trim().to_string()))
}

fn run_command(command: PcCommand) {
    let control = match command {
        PcCommand::MediaToggle => Some(Control::Toggle),
        PcCommand::MediaNext => Some(Control::Next),
        PcCommand::MediaPrev => Some(Control::Previous),
        PcCommand::StopRecording => None,
        // Desde acá, solo con `feature::CONTROL`.
        PcCommand::VolumeUp => return crate::platform::control::run(crate::platform::control::Action::VolumeUp),
        PcCommand::VolumeDown => return crate::platform::control::run(crate::platform::control::Action::VolumeDown),
        PcCommand::Mute => return crate::platform::control::run(crate::platform::control::Action::Mute),
        PcCommand::LockScreen => return crate::platform::control::run(crate::platform::control::Action::LockScreen),
        PcCommand::SlideNext => return crate::platform::control::run(crate::platform::control::Action::SlideNext),
        PcCommand::SlidePrev => return crate::platform::control::run(crate::platform::control::Action::SlidePrev),
        // Con `feature::REMOTE`.
        PcCommand::Sleep => return crate::platform::control::run(crate::platform::control::Action::Sleep),
    };
    match control {
        Some(control) => {
            if let Some(media) = MEDIA.get() {
                media.control(control);
            }
        }
        None => {
            if RECORDING.lock_or_recover().is_some() {
                if let Some(tx) = COMMANDS.get() {
                    let _ = tx.send(Command::StopRecording);
                }
            }
        }
    }
}

fn merge_from_phone(device_id: &str, items: Vec<ClipItem>, deleted: Vec<String>) {
    remember_deleted(&deleted);
    crate::clipboard_owner::with_history(|history, dir| history.delete_ids(dir, &deleted));
    let tombstones = load_tombstones();
    let mut need = Vec::new();
    let mut stale = Vec::new();
    for item in items {
        if tombstones.contains_key(&item.id) {
            stale.push(item.id);
            continue;
        }
        // El mismo texto puede estar acá con otro id (el celular lo mandó y la pill lo
        // guardó con el suyo): se busca también por el texto.
        let fingerprint = (item.kind == ClipKind::Text && !item.text.trim().is_empty())
            .then(|| atic_clipboard::fingerprint_text(item.text.trim()));
        let local = crate::clipboard_owner::with_history(|history, _| {
            history.find(&item.id, fingerprint.as_deref()).map(|i| (i.id, i.pinned))
        });
        let Some(local) = local else { continue };
        if let Some((id, pinned)) = local {
            // Fijar y desfijar también viajan: el celular trae cómo quedó cada ítem.
            let changed = pinned != item.pinned
                && crate::clipboard_owner::with_history(|history, dir| history.set_pinned(dir, &id, item.pinned)) == Some(true);
            if changed {
                PC_DIRTY.store(true, Ordering::Relaxed);
            }
            continue;
        }
        let created_at = item.copied_at_ms.max(0) as u64;
        match item.kind {
            ClipKind::Text => {
                crate::clipboard_owner::with_history(|history, dir| {
                    history.import_text(dir, &item.id, &item.text, created_at, item.pinned)
                });
            }
            ClipKind::Image => {
                PENDING_IMPORTS
                    .lock_or_recover()
                    .get_or_insert_with(HashMap::new)
                    .insert(item.id.clone(), (created_at, item.pinned));
                need.push(item.id);
            }
        }
    }
    if let Some(desktop) = RUNNING.lock_or_recover().as_ref().map(|r| r.desktop.clone()) {
        desktop.request_clip_images(device_id, need);
        desktop.clips_deleted(stale);
    }
    PC_DIRTY.store(true, Ordering::Relaxed);
}

fn load_tombstones() -> HashMap<String, i64> {
    data_file("phone-deleted.json")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn remember_deleted(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let mut all = load_tombstones();
    let now = chrono::Utc::now().timestamp_millis();
    let horizon = now - TOMBSTONE_DAYS * 24 * 3600 * 1000;
    all.retain(|_, at| *at >= horizon);
    for id in ids {
        all.insert(id.clone(), now);
    }
    if let (Some(path), Ok(json)) = (data_file("phone-deleted.json"), serde_json::to_string(&all)) {
        let _ = atic_core::write_atomic_str(&path, &json);
    }
}

/// El historial para el celular; vacío si el portapapeles compartido está
/// apagado. Las imágenes van en miniatura.
fn clip_history() -> Vec<ClipItem> {
    if !CLIPBOARD_ON.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let items = crate::clipboard_owner::with_history(|history, _| history.recent(atic_sync::MAX_HISTORY_ITEMS))
        .unwrap_or_default();
    items
        .into_iter()
        .filter_map(|i| {
            let base = |kind, text: String, thumb, width, height| ClipItem {
                id: i.id.clone(),
                text,
                source_name: String::new(),
                copied_at_ms: i.created_at_ms as i64,
                pinned: i.pinned,
                kind,
                thumb,
                width,
                height,
            };
            match i.kind {
                atic_clipboard::ClipboardKind::Image => {
                    let (thumb, width, height) = thumbnail(&i.id, i.image_path.as_deref()?)?;
                    Some(base(ClipKind::Image, String::new(), Some(thumb), width, height))
                }
                atic_clipboard::ClipboardKind::Text => Some(base(ClipKind::Text, i.text.clone()?, None, 0, 0)),
            }
        })
        .collect()
}

fn thumbnail(id: &str, path: &str) -> Option<(Vec<u8>, u32, u32)> {
    if let Some(hit) = THUMBS.lock_or_recover().get_or_insert_with(HashMap::new).get(id) {
        return hit.clone();
    }
    let made = (|| {
        let img = image::open(path).ok()?;
        let (width, height) = (img.width(), img.height());
        let small = img.thumbnail(THUMB_PX, THUMB_PX).to_rgb8();
        let mut out = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 70).encode_image(&small).ok()?;
        Some((out.into_inner(), width, height))
    })();
    THUMBS.lock_or_recover().get_or_insert_with(HashMap::new).insert(id.to_string(), made.clone());
    made
}

/// La imagen entera: el PNG tal cual si es liviano; si no, reducida en JPEG.
fn full_image(id: &str) -> Option<(String, Vec<u8>)> {
    let path = crate::clipboard_owner::with_history(|history, _| {
        history.find(id, None).and_then(|i| i.image_path)
    })??;
    let bytes = std::fs::read(&path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    if bytes.len() <= atic_sync::MAX_IMAGE_BYTES && img.width().max(img.height()) <= FULL_MAX_PX {
        return Some(("image/png".into(), bytes));
    }
    let resized = img.thumbnail(FULL_MAX_PX, FULL_MAX_PX).to_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88).encode_image(&resized).ok()?;
    Some(("image/jpeg".into(), out.into_inner()))
}

/// Una imagen del celular al portapapeles del PC; el historial la recoge solo.
fn paste_image(data: &[u8]) -> Result<(), String> {
    let rgba = image::load_from_memory(data).map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    atic_clipboard::set_system_image(w, h, rgba.into_raw())
}

/// Lo que suena en el PC y si la pill está grabando.
fn pc_state() -> PcState {
    let media = MEDIA.get().and_then(|media| media.pc_track()).filter(|t| !t.title.trim().is_empty()).map(|t| MediaState {
        title: t.title,
        artist: t.artist,
        app: crate::media::source_name(&t.source),
        playing: t.playing,
        can_toggle: true,
        can_next: true,
        can_prev: true,
    });
    let recording = RECORDING.lock_or_recover().map(|started_at_ms| RecordingState { started_at_ms });
    PcState { media, recording }
}

/// Lo que muestra el notch de Agentes, para el celular: las sesiones en curso
/// y los permisos que esperan. Lo llama el notch en cada barrido.
/// Conversaciones quietas de Atic Code que también van al celular («Recientes»).
/// Con 30 caben las abiertas de una sesión larga; cada tarjeta ocupa unos cientos de
/// bytes (más un plan que espera), lejos del tope de un mensaje del protocolo (8 MiB).
const MAX_RECENT: usize = 30;

/// La actividad de una línea del notch («Editando main.rs») para el celular: el tipo por
/// su verbo y el detalle sin él, porque el celular antepone el verbo en su idioma. Lo que
/// no empieza con un verbo conocido va entero como herramienta, como antes.
fn activity_of(line: &str) -> AgentActivity {
    use crate::i18n::t;
    let line = line.trim();
    let bare = |key: &'static str| t(key).trim_end_matches('…');
    let only = |kind| AgentActivity { kind, detail: None };
    if line.trim_end_matches('…') == bare("pill.activity.thinking") {
        return only(ActivityKind::Thinking);
    }
    if line.trim_end_matches('…') == bare("pill.activity.writing") {
        return only(ActivityKind::Writing);
    }
    let verbs = [
        ("pill.agentsList.verb.editing", ActivityKind::Editing),
        ("pill.agentsList.verb.reading", ActivityKind::Reading),
        ("pill.agentsList.verb.searching", ActivityKind::Searching),
        ("pill.agentsList.verb.running", ActivityKind::Running),
        ("pill.agentsList.verb.delegating", ActivityKind::Delegating),
        ("pill.agentsList.verb.using", ActivityKind::Tool),
    ];
    for (key, kind) in verbs {
        let Some(rest) = line.strip_prefix(t(key)) else {
            continue;
        };
        // «Editando main.rs» o «Editando…», no «Editandola».
        if rest.is_empty() || rest.starts_with([' ', '…']) {
            let detail = rest.trim().trim_end_matches('…').trim();
            return AgentActivity { kind, detail: (!detail.is_empty()).then(|| detail.to_string()) };
        }
    }
    AgentActivity { kind: ActivityKind::Tool, detail: Some(line.to_string()).filter(|d| !d.is_empty()) }
}

/// Lo que ve el celular: las sesiones en curso o recién terminadas, las que
/// esperan un permiso y las demás conversaciones abiertas en Atic Code
/// (`links`), con su título y si quedó algo sin leer.
pub fn set_agents(sessions: &[crate::agents::Session], waiting: &[crate::agent_prompts::Waiting], links: &[crate::code::link::ChatLink]) {
    let mut cards: Vec<AgentCard> = sessions
        .iter()
        .map(|session| {
            let agent = &crate::agents::AGENTS[session.agent];
            let link = crate::code::link::link_for(links, &session.id);
            AgentCard {
                id: session.id.clone(),
                backend_id: agent.cli.to_string(),
                backend_name: agent.name.to_string(),
                project: crate::agents::folder_name(&session.cwd),
                status: match session.status {
                    // Esperar a sus subagentes o a algo en segundo plano todavía es trabajar.
                    crate::agents::Status::Working | crate::agents::Status::Waiting => AgentStatus::Working,
                    crate::agents::Status::Ready => AgentStatus::Ready,
                },
                activity: session.activity.as_deref().map(activity_of),
                preview: session.preview.clone(),
                permission: link.and_then(|l| l.permission.as_ref()).map(permission_ask),
                title: link.map(|l| l.title.clone()).filter(|t| !t.trim().is_empty()),
                unread: link.is_some_and(|l| l.unread),
                model: link.and_then(|l| l.model.clone()),
                updated_ms: Some(session.updated * 1000),
                chat: link.is_some(),
                subagent: link.is_some_and(|l| l.subagent),
                parent: link.and_then(|l| l.parent.clone()),
                role: link.and_then(|l| l.role.clone()),
                permission_mode: link.and_then(|l| l.mode.clone()),
                effort: link.and_then(|l| l.effort.clone()),
                chat_key: link.map(|l| l.key.clone()),
                project_id: link.and_then(|l| l.workspace).map(|w| w.to_string()),
            }
        })
        .collect();
    // Las conversaciones sin actividad reciente: una tarjeta por conversación
    // (una de un agente ACP trae dos sesiones).
    let mut keys: HashSet<&str> = links.iter().filter(|l| cards.iter().any(|c| c.id == l.session)).map(|l| l.key.as_str()).collect();
    for link in links {
        if cards.len() >= sessions.len() + MAX_RECENT || !keys.insert(link.key.as_str()) {
            continue;
        }
        let cli = link.acp.as_deref().unwrap_or("claude");
        let name = crate::agents::AGENTS.iter().find(|a| a.cli == cli).map_or(cli, |a| a.name);
        cards.push(AgentCard {
            id: link.session.clone(),
            backend_id: cli.to_string(),
            backend_name: name.to_string(),
            project: crate::agents::folder_name(&link.cwd.to_string_lossy()),
            status: if link.busy || link.waiting.is_some() { AgentStatus::Working } else if link.unread { AgentStatus::Ready } else { AgentStatus::Idle },
            // La de un agente ACP sale de su conversación: no hay registro que leer.
            activity: link.activity.as_deref().filter(|_| link.busy).map(activity_of),
            preview: None,
            permission: link.permission.as_ref().map(permission_ask),
            title: Some(link.title.clone()).filter(|t| !t.trim().is_empty()),
            unread: link.unread,
            model: link.model.clone(),
            updated_ms: None,
            chat: true,
            subagent: link.subagent,
            parent: link.parent.clone(),
            role: link.role.clone(),
            permission_mode: link.mode.clone(),
            effort: link.effort.clone(),
            chat_key: Some(link.key.clone()),
            project_id: link.workspace.map(|w| w.to_string()),
        });
    }
    // Lo que espera respuesta en una conversación: el agente está esperando al usuario.
    for card in cards.iter_mut().filter(|card| card.permission.is_some()) {
        card.status = AgentStatus::Waiting;
    }
    for ask in waiting {
        let permission = PermissionAsk {
            id: ask.id.clone(),
            title: ask.tool.clone(),
            detail: Some(ask.detail.clone()).filter(|detail| !detail.is_empty()),
            can_allow_always: false,
            questions: Vec::new(),
        };
        match cards.iter_mut().find(|card| card.id == ask.session) {
            Some(card) => {
                card.status = AgentStatus::Waiting;
                card.permission = Some(permission);
            }
            None => {
                let agent = crate::agents::AGENTS.iter().find(|agent| agent.cli == ask.agent);
                cards.push(AgentCard {
                    id: ask.session.clone(),
                    backend_id: ask.agent.to_string(),
                    backend_name: agent.map_or(ask.agent, |agent| agent.name).to_string(),
                    project: String::new(),
                    status: AgentStatus::Waiting,
                    activity: None,
                    preview: None,
                    permission: Some(permission),
                    title: None,
                    unread: false,
                    model: None,
                    updated_ms: None,
                    chat: false,
                    subagent: false,
                    parent: None,
                    role: None,
                    permission_mode: None,
                    effort: None,
                    chat_key: None,
                    project_id: None,
                });
            }
        }
    }
    // Dónde trabaja cada uno (para sus cambios y archivos) y quién terminó un turno.
    let mut dirs: HashMap<String, PathBuf> = HashMap::new();
    for session in sessions.iter().filter(|s| !s.cwd.trim().is_empty()) {
        dirs.insert(session.id.clone(), PathBuf::from(&session.cwd));
    }
    for link in links {
        dirs.entry(link.session.clone()).or_insert_with(|| link.cwd.clone());
    }
    let ended = turn_changes(&mut TURNS.lock_or_recover(), &cards, std::time::SystemTime::now());
    for (agent_id, since) in ended {
        if let Some(root) = dirs.get(&agent_id).cloned() {
            artifacts_after_turn(agent_id, root, since);
        }
    }
    *AGENT_DIRS.lock_or_recover() = dirs;
    // Los comandos de Claude vienen en una sola conversación (son los mismos en todas).
    let claude = links.iter().find(|l| l.acp.is_none() && !l.commands.is_empty()).map(|l| &l.commands);
    *SESSION_COMMANDS.lock_or_recover() = links
        .iter()
        .filter_map(|l| {
            let commands = if l.acp.is_none() { claude? } else { &l.commands };
            (!commands.is_empty()).then(|| (l.session.clone(), commands.clone()))
        })
        .collect();
    *AGENTS.lock_or_recover() = Some(cards);
    // Las marcas de Atic Code: si cambiaron, se avisa (`sessions.marks`).
    ops::marks_tick();
}

/// Una solicitud de una conversación de Atic Code como la contesta el celular.
fn permission_ask(ask: &crate::code::link::PhoneAsk) -> PermissionAsk {
    PermissionAsk { id: ask.id.clone(), title: ask.tool.clone(), detail: ask.detail.clone(), can_allow_always: ask.can_always, questions: ask.questions.clone() }
}

/// Si `permission_id` es lo que espera la conversación de Atic Code de esa tarjeta (y no
/// una consola, que contesta `agent_prompts`).
fn chat_asks(agent_id: &str, permission_id: &str) -> bool {
    AGENTS
        .lock_or_recover()
        .as_ref()
        .is_some_and(|cards| cards.iter().any(|card| card.id == agent_id && card.chat && card.permission.as_ref().is_some_and(|p| p.id == permission_id)))
}

/// La tarjeta de esa sesión es una conversación abierta en Atic Code.
fn is_chat(agent_id: &str) -> bool {
    AGENTS.lock_or_recover().as_ref().is_some_and(|cards| cards.iter().any(|card| card.id == agent_id && card.chat))
}

/// Si esa tarjeta es la de un subagente delegado.
fn is_subagent(agent_id: &str) -> bool {
    AGENTS.lock_or_recover().as_ref().is_some_and(|cards| cards.iter().any(|card| card.id == agent_id && card.subagent))
}

async fn publish_loop(desktop: Arc<Desktop>) {
    let mut last_pc = Instant::now() - PC_REFRESH;
    let mut last_state: Option<PcState> = None;
    let mut last_agents: Option<Vec<AgentCard>> = None;
    loop {
        tokio::time::sleep(TICK).await;
        let agents = AGENTS.lock_or_recover().clone().unwrap_or_default();
        if last_agents.as_ref() != Some(&agents) {
            desktop.publish(agents.clone());
            last_agents = Some(agents);
        }
        if PC_DIRTY.swap(false, Ordering::Relaxed) || last_pc.elapsed() >= PC_REFRESH {
            last_pc = Instant::now();
            let state = pc_state();
            if last_state.as_ref() != Some(&state) {
                desktop.publish_pc(state.clone());
                last_state = Some(state);
            }
            let history = tokio::task::spawn_blocking(clip_history).await.unwrap_or_default();
            desktop.publish_clip_history(history);
        }
    }
}

fn load_or_create_key() -> Result<[u8; 32], String> {
    if let Some(key) = dev_key::load() {
        return Ok(key);
    }
    if let Some(hex) = atic_core::secrets::get_phone_sync_key().map_err(|e| e.to_string())? {
        if let Some(key) = decode_hex(&hex) {
            dev_key::save(&hex);
            return Ok(key);
        }
    }
    let key = atic_sync::generate_secret_key();
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    atic_core::secrets::set_phone_sync_key(&hex).map_err(|e| e.to_string())?;
    dev_key::save(&hex);
    Ok(key)
}

/// Solo en debug: una copia de la clave del celular en un archivo que solo
/// lee el usuario (`phone-key.dev`). Cada compilación tiene otro hash y el
/// llavero de macOS la trata como una app nueva (sin Team ID, la partición es
/// el `cdhash`): sin esto, pedía permiso en cada build y la pill no se
/// conectaba hasta contestarle. En release la clave vive solo en el llavero.
mod dev_key {
    #[cfg(debug_assertions)]
    fn path() -> Option<std::path::PathBuf> {
        super::data_file("phone-key.dev")
    }

    #[cfg(debug_assertions)]
    pub fn load() -> Option<[u8; 32]> {
        let hex = std::fs::read_to_string(path()?).ok()?;
        super::decode_hex(hex.trim())
    }

    #[cfg(debug_assertions)]
    pub fn save(hex: &str) {
        let Some(path) = path() else {
            return;
        };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options.open(&path).and_then(|mut file| std::io::Write::write_all(&mut file, hex.as_bytes()));
        if let Err(err) = written {
            tracing::warn!("celular: no se pudo guardar la clave de debug: {err}");
        }
    }

    #[cfg(not(debug_assertions))]
    pub fn load() -> Option<[u8; 32]> {
        None
    }

    #[cfg(not(debug_assertions))]
    pub fn save(_: &str) {}
}

fn decode_hex(hex: &str) -> Option<[u8; 32]> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| hex.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()))
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

/// Cómo aparece este PC en el celular.
fn desktop_name() -> String {
    computer_name().map(|n| format!("Atic en {n}")).unwrap_or_else(|| "Atic".into())
}

/// El nombre del equipo: `COMPUTERNAME` en Windows; en macOS, el de Compartir,
/// que es el que el usuario reconoce.
pub(crate) fn computer_name() -> Option<String> {
    if let Some(name) = std::env::var("COMPUTERNAME").ok().filter(|n| !n.trim().is_empty()) {
        return Some(name);
    }
    #[cfg(target_os = "macos")]
    {
        // Directo al sistema y no con `scutil`: si otro hilo lanzaba un proceso justo al mismo
        // tiempo, ese heredaba la salida y la espera no terminaba nunca («Encendiendo…»).
        use core_foundation::base::TCFType;
        use core_foundation::string::{CFString, CFStringRef};
        #[link(name = "SystemConfiguration", kind = "framework")]
        extern "C" {
            fn SCDynamicStoreCopyComputerName(store: *const std::ffi::c_void, encoding: *mut u32) -> CFStringRef;
        }
        // SAFETY: sin sesión propia ni codificación pedida; lo que devuelve es nuestro (Copy).
        let name = unsafe {
            let name = SCDynamicStoreCopyComputerName(std::ptr::null(), std::ptr::null_mut());
            (!name.is_null()).then(|| CFString::wrap_under_create_rule(name).to_string())
        };
        if let Some(name) = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) {
            return Some(name);
        }
    }
    None
}

/// El QR del ticket, como imagen lista para GPUI (gris: BGRA y RGBA coinciden).
pub fn qr_image(ticket: &str) -> Option<Arc<gpui::RenderImage>> {
    // En una pantalla no hace falta mucha corrección de errores: con la L el
    // ticket cabe en menos módulos y cada punto sale más grande (con la M de
    // antes se veía fino y costaba escanearlo).
    let code = qrcode::QrCode::with_error_correction_level(ticket.as_bytes(), qrcode::EcLevel::L).ok()?;
    // Sin el margen blanco: lo pone quien lo muestra (un fondo blanco con
    // relleno), así el QR usa todo su cuadro. Módulos de 8 px exactos para
    // que al achicarlo no se emborronen.
    let gray = code.render::<image::Luma<u8>>().quiet_zone(false).module_dimensions(8, 8).build();
    let rgba = image::DynamicImage::ImageLuma8(gray).to_rgba8();
    Some(Arc::new(gpui::RenderImage::new([image::Frame::new(rgba)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_actividad_va_con_su_tipo_y_sin_repetir_el_verbo() {
        let of = |line: &str| {
            let activity = activity_of(line);
            (activity.kind, activity.detail)
        };
        assert_eq!(of("Editando main.rs"), (ActivityKind::Editing, Some("main.rs".to_string())));
        assert_eq!(of("Ejecutando cargo test"), (ActivityKind::Running, Some("cargo test".to_string())));
        assert_eq!(of("Leyendo…"), (ActivityKind::Reading, None));
        assert_eq!(of("Buscando fn main"), (ActivityKind::Searching, Some("fn main".to_string())));
        assert_eq!(of("Delegando revisar"), (ActivityKind::Delegating, Some("revisar".to_string())));
        assert_eq!(of("Usando atic_list_agents"), (ActivityKind::Tool, Some("atic_list_agents".to_string())));
        assert_eq!(of(crate::i18n::t("pill.activity.thinking")), (ActivityKind::Thinking, None));
        assert_eq!(of(crate::i18n::t("pill.activity.writing")), (ActivityKind::Writing, None));
        // Lo que no empieza con un verbo va entero, como antes.
        assert_eq!(of("Esperando a 2 subagentes"), (ActivityKind::Tool, Some("Esperando a 2 subagentes".to_string())));
        assert_eq!(of("Editandola"), (ActivityKind::Tool, Some("Editandola".to_string())));
    }

    #[test]
    fn el_envio_vale_si_llego_a_algun_celular() {
        assert_eq!(send_outcome(vec![Err("sin respuesta".into()), Ok(())]), Ok(()));
        assert_eq!(send_outcome(vec![Err("uno".into()), Err("dos".into())]), Err("uno".to_string()));
    }

    #[test]
    fn el_icono_de_una_app_solo_se_guarda_con_un_paquete_valido() {
        let path = app_icon_path("com.whatsapp").expect("paquete válido");
        assert!(path.ends_with("phone-apps/com.whatsapp.png"));
        for bad in ["", "..", "../x", "a/b", "a\\b", ".oculto"] {
            assert!(app_icon_path(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn buscar_por_nombre_da_la_ruta_desde_la_carpeta() {
        let root = std::env::temp_dir().join(format!("atic-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["apps/atic/src/code", "apps/atic/src/media", ".github/workflows", ".git", "ignorado"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["apps/atic/src/code/mod.rs", "apps/atic/src/media/mod.rs", ".github/workflows/release.yml", ".git/mod.rs", "ignorado/mod.rs"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "ignorado/\n").unwrap();
        let mut found: Vec<String> = find_in_tree(&root, "mod.rs").into_iter().map(|f| f.rel_path).collect();
        found.sort();
        // Sin `.git` ni lo ignorado.
        assert_eq!(found, ["apps/atic/src/code/mod.rs", "apps/atic/src/media/mod.rs"]);
        // Las carpetas con punto sí (`release.yml` vive en `.github/workflows`).
        assert_eq!(find_in_tree(&root, "release.yml").into_iter().map(|f| f.rel_path).collect::<Vec<_>>(), [".github/workflows/release.yml"]);
        // Un nombre con carpeta o que sube no se busca.
        assert!(find_in_tree(&root, "../mod.rs").is_empty());
        assert!(find_in_tree(&root, "..").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn una_lista_cortada_lo_dice_en_la_ultima_entrada() {
        let entry = |i: usize| ChangedFile { rel_path: format!("src/{i}"), status: String::new(), added: 0, removed: 0, size: 1, mime: "text/plain".into(), binary: false, ignored: false, blocked: false };
        let max = atic_sync::MAX_CHANGED_FILES;
        let mut files: Vec<ChangedFile> = (0..max + 10).map(entry).collect();
        say_cut(&mut files, "src/", false);
        assert_eq!(files.len(), max);
        let last = files.last().unwrap();
        assert!(last.blocked && last.rel_path.starts_with("src/…") && last.rel_path.contains("11"), "{}", last.rel_path);
        let mut few = vec![entry(0)];
        say_cut(&mut few, "", false);
        assert_eq!(few.len(), 1);
        say_cut(&mut few, "", true);
        assert_eq!(few.len(), 2);
    }

    #[test]
    fn la_clave_va_y_vuelve_en_hex() {
        let key = atic_sync::generate_secret_key();
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(decode_hex(&hex), Some(key));
        assert_eq!(decode_hex("zz"), None);
    }

    #[test]
    fn el_mismo_celular_reinstalado_reemplaza_al_de_antes() {
        let device = |id: &str, install: Option<&str>| Device {
            id: id.into(),
            name: "S24".into(),
            paired_at: 0,
            install: install.map(Into::into),
            alias: None,
            phone: None,
        };
        let mut devices = Devices::default();
        devices.devices = vec![device("play-viejo", Some("play")), device("dev", Some("dev")), device("sin-instalacion", None)];
        devices.devices[0].alias = Some("Mi S24".into());
        // La app de Play reinstalada: otra clave, la misma instalación.
        let replaced = add_paired(&mut devices, "play-nuevo".into(), "S24".into(), Some("play".into()), 1);
        assert_eq!(replaced, vec!["play-viejo".to_string()]);
        let ids: Vec<&str> = devices.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["dev", "sin-instalacion", "play-nuevo"]);
        // Se queda con el nombre que le habías puesto.
        assert_eq!(devices.devices[2].shown_name(), "Mi S24");
        // Sin instalación (una app vieja) no reemplaza a nadie más que a sí mismo.
        let replaced = add_paired(&mut devices, "otro".into(), "S24".into(), None, 2);
        assert!(replaced.is_empty());
        assert_eq!(devices.devices.len(), 4);
    }

    #[test]
    fn dos_apps_del_mismo_celular_cuentan_como_uno() {
        let device = |id: &str, name: &str, paired_at: i64| Device {
            id: id.into(),
            name: name.into(),
            paired_at,
            install: Some(id.into()),
            alias: None,
            phone: None,
        };
        let ips = |list: &[&str]| list.iter().map(|ip| ip.parse().unwrap()).collect::<Vec<IpAddr>>();
        let mut devices = vec![device("play", "S24", 1), device("dev", "S24", 2), device("otro", "S24", 3), device("tablet", "Tab", 4)];
        // Por un relé todavía no se sabe nada.
        assert!(!learn_same_phone(&mut devices, |_| Vec::new()));
        // Las dos apps llegan de la misma dirección; el otro S24, de la suya. La tablet
        // comparte dirección pero no nombre (está detrás de otro router).
        let place = |id: &str| match id {
            "otro" => ips(&["192.168.1.9"]),
            "dev" => ips(&["2800:300::7", "192.168.1.5"]),
            _ => ips(&["192.168.1.5"]),
        };
        assert!(learn_same_phone(&mut devices, place));
        assert!(!learn_same_phone(&mut devices, place), "ya estaba aprendido");
        assert_eq!(devices.iter().map(|d| d.phone.as_deref()).collect::<Vec<_>>(), [Some("play"), Some("play"), None, None]);
        // Se usa la que ofrece más; si la otra es la única conectada, esa.
        assert_eq!(repeated(&devices, |id| (false, if id == "dev" { 30 } else { 20 })), ["play"]);
        assert_eq!(repeated(&devices, |id| (false, if id == "play" { 20 } else { 0 })), ["dev"]);
        // La que está dando la cámara no se esconde. Y empatadas, la vinculada al final.
        assert_eq!(repeated(&devices, |id| (id == "play", 20)), ["dev"]);
        assert_eq!(repeated(&devices, |_| (false, 20)), ["play"]);
        // Si volviera a la red la reinstalada, sigue siendo del mismo celular.
        let mut saved = Devices { devices, ..Devices::default() };
        add_paired(&mut saved, "play-nuevo".into(), "S24".into(), Some("play".into()), 9);
        assert_eq!(saved.devices.last().unwrap().phone.as_deref(), Some("play"));
        // Conectadas desde lugares distintos no eran el mismo.
        let apart = |id: &str| match id {
            "dev" => ips(&["192.168.1.5"]),
            "otro" => ips(&["192.168.1.9"]),
            _ => ips(&["192.168.1.6"]),
        };
        assert!(learn_same_phone(&mut saved.devices, apart));
        assert!(repeated(&saved.devices, |_| (false, 20)).is_empty());
    }

    #[test]
    fn el_pc_anuncia_que_puede_pedir_el_control() {
        // Sin anunciarlo, el pedido no sale aunque el celular lo entienda.
        assert!(enabled_features(&Devices::default()).iter().any(|f| f == feature::CONTROL_REQUEST));
    }

    #[test]
    fn las_acciones_del_celular_van_prendidas_y_sin_el_dominio_phone() {
        // Prendida por defecto (D3), y se apaga con su interruptor.
        assert!(Devices::default().actions);
        assert!(enabled_features(&Devices::default()).iter().any(|f| f == feature::ACTIONS));
        assert!(!enabled_features(&Devices { actions: false, ..Devices::default() }).iter().any(|f| f == feature::ACTIONS));
        let old: Devices = serde_json::from_str(r#"{"devices":[]}"#).unwrap();
        assert!(old.actions);
        let saved_off: Devices = serde_json::from_str(r#"{"devices":[],"actions":false}"#).unwrap();
        assert!(!saved_off.actions);
        assert!(!salvage_devices(r#"{"devices":[],"actions":false}"#).actions);
        // Dañado, no se prende solo: solo si estaba prendido a la vista.
        assert!(salvage_devices(r#"{"devices":[],"actions":true}"#).actions);
        assert!(!salvage_devices(r#"{"devices":[]}"#).actions);
        assert!(!salvage_devices("no es json").actions);

        // El catálogo para el celular omite `phone.*`, pero conserva prefijos parecidos.
        let catalog = serde_json::json!({
            "actions": [
                { "id": "phone.ring", "title": "Sonar", "description": "d", "risk": "send_out", "available": true, "reason": null, "input": { "type": "object" } },
                { "id": "tasks.add", "title": "Agregar tarea", "description": "Crea", "risk": "act", "available": true, "reason": null, "input": { "type": "object", "required": ["text"] } },
                { "id": "phone_extra.foo", "title": "Otra", "description": "", "risk": "read", "available": false, "reason": "no" }
            ]
        });
        let list = phone_actions_from(&catalog);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "tasks.add");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&list[0].input).unwrap(), serde_json::json!({ "type": "object", "required": ["text"] }));
        assert_eq!(list[1].id, "phone_extra.foo");
        assert!(!list[1].available);
        assert_eq!(list[1].reason.as_deref(), Some("no"));

        assert_eq!(parse_action_input("").unwrap(), serde_json::json!({}));
        assert_eq!(parse_action_input("null").unwrap(), serde_json::json!({}));
        assert_eq!(parse_action_input(r#"{"a":1}"#).unwrap(), serde_json::json!({ "a": 1 }));
        assert!(parse_action_input("[1]").is_err());
        assert!(parse_action_input("{bad").is_err());
        assert_eq!(action_result_payload(serde_json::json!({ "id": "tasks.add", "ok": true, "result": { "id": 7 } })), r#"{"id":7}"#);
    }

    #[test]
    fn los_archivos_por_ruta_van_con_los_archivos_y_los_comandos_siempre() {
        let has = |devices: &Devices, f: &str| enabled_features(devices).iter().any(|x| x == f);
        // Bajar por ruta es tan sensible como bajar archivos de proyecto: mismo interruptor.
        assert!(!has(&Devices { files: false, ..Devices::default() }, feature::CHAT_FILES));
        assert!(has(&Devices { files: true, ..Devices::default() }, feature::CHAT_FILES));
        assert!(has(&Devices { files: true, ..Devices::default() }, feature::PROJECT_FILES));
        // La lista de comandos solo lee skills y nombres: sin interruptor.
        assert!(has(&Devices { files: false, ..Devices::default() }, feature::COMMANDS));
    }

    #[test]
    fn los_comandos_de_cada_sesion_salen_de_su_conversacion() {
        use crate::code::link::ChatLink;
        let pair = |name: &str| (name.to_string(), String::new());
        let link = |session: &str, acp: Option<&str>, commands: Vec<(String, String)>| ChatLink {
            session: session.into(),
            key: session.into(),
            in_view: false,
            title: String::new(),
            cwd: PathBuf::from("/repos/atic"),
            unread: false,
            busy: false,
            waiting: None,
            model: None,
            acp: acp.map(str::to_string),
            subagent: false,
            parent: None,
            role: None,
            mode: None,
            effort: None,
            workspace: None,
            permission: None,
            activity: None,
            commands,
        };
        // Los de Claude vienen en una sola conversación y valen para todas; los de un agente ACP, solo para él.
        let links = [link("claude-1", None, vec![pair("compact"), pair("review")]), link("claude-2", None, vec![]), link("acp-1", Some("opencode"), vec![pair("init")]), link("acp-2", Some("agy"), vec![])];
        set_agents(&[], &[], &links);
        assert_eq!(session_commands("claude-1"), vec![pair("compact"), pair("review")]);
        assert_eq!(session_commands("claude-2"), vec![pair("compact"), pair("review")]);
        assert_eq!(session_commands("acp-1"), vec![pair("init")]);
        assert!(session_commands("acp-2").is_empty());
        assert!(session_commands("desconocida").is_empty());
        // Al cerrarse las conversaciones no queda nada.
        set_agents(&[], &[], &[]);
        assert!(session_commands("claude-1").is_empty());
    }

    #[test]
    fn la_camara_y_el_microfono_van_apagados_de_fabrica() {
        let off = enabled_features(&Devices::default());
        assert!(!off.iter().any(|f| f == feature::CAMERA));
        assert!(!off.iter().any(|f| f == feature::MIC));
        let cam = enabled_features(&Devices { camera: true, ..Devices::default() });
        assert!(cam.iter().any(|f| f == feature::CAMERA) && !cam.iter().any(|f| f == feature::MIC));
        let mic = enabled_features(&Devices { mic: true, ..Devices::default() });
        assert!(mic.iter().any(|f| f == feature::MIC) && !mic.iter().any(|f| f == feature::CAMERA));
        // Un phone.json de antes (sin las claves) se lee apagado.
        let old: Devices = serde_json::from_str(r#"{"devices":[]}"#).unwrap();
        assert!(!old.camera && !old.mic);
    }

    #[test]
    fn la_espera_de_la_camara_termina_al_empezar_o_al_negarse() {
        use atic_sync::CameraStatus;
        assert!(!wait_finished(CameraStatus::Starting));
        assert!(wait_finished(CameraStatus::Live));
        assert!(wait_finished(CameraStatus::Denied));
        assert!(wait_finished(CameraStatus::Stopped));
        let at = Instant::now();
        assert!(!wait_expired(at, at));
        assert!(!wait_expired(at, at + Duration::from_secs(29)));
        assert!(wait_expired(at, at + Duration::from_secs(30)));
        assert!(wait_expired(at, at + Duration::from_secs(90)));
    }

    #[test]
    fn lo_enviado_queda_primero_y_sin_repetir() {
        let mut list = vec![PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c")];
        push_recent(&mut list, PathBuf::from("c"), 3);
        assert_eq!(list, [PathBuf::from("c"), PathBuf::from("a"), PathBuf::from("b")]);
        push_recent(&mut list, PathBuf::from("d"), 3);
        assert_eq!(list, [PathBuf::from("d"), PathBuf::from("c"), PathBuf::from("a")]);
    }

    #[test]
    fn el_qr_se_arma() {
        assert!(qr_image("ticket-de-prueba").is_some());
    }

    #[test]
    fn la_reunion_del_celular_va_a_su_carpeta() {
        // 2026-10-23 14:05 UTC; la hora sale en la zona del PC, la fecha y el título siempre.
        let meta = r#"{"id":"m1","title":"Reunión con Ana","startedAt":1792764300000,"durationSecs":60}"#;
        let folder = meeting_folder(Some(meta));
        assert!(folder.starts_with("2026-10-2"), "{folder}");
        assert!(folder.ends_with(" Reunión con Ana"), "{folder}");
        // Sin JSON o sin título: «Reunión».
        assert_eq!(meeting_folder(None), "Reunión");
        assert_eq!(meeting_folder(Some(r#"{"title":"  "}"#)), "Reunión");
    }

    #[test]
    fn los_nombres_del_celular_no_traen_carpetas() {
        assert_eq!(safe_name("../../etc/passwd"), "-..-etc-passwd");
        assert_eq!(safe_name("acta: final?.pdf"), "acta final.pdf");
        assert_eq!(safe_name("   "), "archivo");
        assert_eq!(safe_name("foto\u{202E}gpj.exe"), "fotogpj.exe");
        assert_eq!(safe_name("CON.txt"), "_CON.txt");
    }

    #[test]
    fn el_celular_ve_las_conversaciones_con_titulo_y_las_quietas_en_recientes() {
        use crate::code::link::ChatLink;
        let link = |session: &str, key: &str, unread: bool| ChatLink {
            session: session.into(),
            key: key.into(),
            in_view: false,
            title: format!("Chat {key}"),
            cwd: PathBuf::from("/repos/atic"),
            unread,
            busy: false,
            waiting: None,
            model: Some("opus".into()),
            acp: None,
            subagent: false,
            parent: None,
            role: None,
            mode: Some("plan".into()),
            effort: None,
            workspace: Some(4),
            permission: None,
            activity: None,
            commands: Vec::new(),
        };
        let session = crate::agents::Session {
            id: "s1".into(),
            agent: 0,
            cwd: "/repos/atic".into(),
            status: crate::agents::Status::Ready,
            preview: Some("Listo".into()),
            activity: None,
            updated: 1_700_000_000,
            role: None,
        };
        // c3 es de un agente ACP: dos sesiones, una tarjeta.
        // c2 es un subagente que delegó c1: el celular lo sabe y no le deja escribir.
        // c2 además espera que le aprueben el plan.
        let plan = crate::code::link::PhoneAsk { id: "req-9".into(), tool: "ExitPlanMode".into(), detail: Some("El plan".into()), can_always: true, questions: Vec::new() };
        let child = ChatLink { subagent: true, parent: Some("s1".into()), role: Some("review".into()), permission: Some(plan), ..link("s2", "c2", false) };
        let links = [link("s1", "c1", true), child, link("s3", "c3", false), link("t3", "c3", false)];
        set_agents(&[session], &[], &links);
        let cards = AGENTS.lock_or_recover().clone().unwrap();
        assert_eq!(cards.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["s1", "s2", "s3"]);
        assert_eq!((cards[0].title.as_deref(), cards[0].unread, cards[0].updated_ms), (Some("Chat c1"), true, Some(1_700_000_000_000)));
        // Quieta, pero espera que le aprueben el plan.
        assert_eq!((cards[1].status, cards[1].project.as_str()), (AgentStatus::Waiting, "atic"));
        assert!(cards.iter().all(|c| c.chat));
        assert_eq!((cards[1].subagent, cards[1].parent.as_deref(), cards[1].role.as_deref()), (true, Some("s1"), Some("review")));
        assert!(!cards[0].subagent && cards[0].parent.is_none());
        assert!(is_subagent("s2") && !is_subagent("s1"));
        // El celular sabe el modo, la clave del chat y su proyecto.
        assert_eq!((cards[0].permission_mode.as_deref(), cards[0].chat_key.as_deref(), cards[0].project_id.as_deref()), (Some("plan"), Some("c1"), Some("4")));
        assert_eq!(AGENT_DIRS.lock_or_recover().get("s1"), Some(&PathBuf::from("/repos/atic")));
        // El plan del subagente se contesta en su conversación, no en una consola.
        let permission = cards[1].permission.as_ref().unwrap();
        assert_eq!((permission.id.as_str(), permission.title.as_str(), permission.detail.as_deref(), permission.can_allow_always), ("req-9", "ExitPlanMode", Some("El plan"), true));
        assert!(cards[0].permission.is_none());
        assert!(chat_asks("s2", "req-9"));
        assert!(!chat_asks("s2", "otra") && !chat_asks("s1", "req-9"));
    }

    #[test]
    fn dirigir_viaja_como_una_marca_entre_las_imagenes() {
        let mut ids = vec!["clip-1".to_string(), STEER_MARK.to_string()];
        assert!(take_steer(&mut ids));
        assert_eq!(ids, vec!["clip-1".to_string()]);
        assert!(!take_steer(&mut ids));
        let devices = Devices { prompt: true, ..Devices::default() };
        assert!(enabled_features(&devices).iter().any(|f| f == STEER));
        assert!(!enabled_features(&Devices::default()).iter().any(|f| f == STEER));
    }

    #[test]
    fn un_turno_se_mide_desde_que_empieza_a_trabajar_hasta_que_para() {
        let card = |id: &str, status| AgentCard {
            id: id.into(),
            backend_id: "claude".into(),
            backend_name: "Claude".into(),
            project: String::new(),
            status,
            activity: None,
            preview: None,
            permission: None,
            title: None,
            unread: false,
            model: None,
            updated_ms: None,
            chat: true,
            subagent: false,
            parent: None,
            role: None,
            permission_mode: None,
            effort: None,
            chat_key: None,
            project_id: None,
        };
        let mut turns = HashMap::new();
        let t0 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        // Ya quieto al verlo por primera vez: no hubo turno que terminara.
        assert!(turn_changes(&mut turns, &[card("a", AgentStatus::Ready)], t0).is_empty());
        assert!(turn_changes(&mut turns, &[card("a", AgentStatus::Working)], t0).is_empty());
        // Sigue trabajando: el inicio no se mueve.
        assert!(turn_changes(&mut turns, &[card("a", AgentStatus::Working)], t0 + Duration::from_secs(60)).is_empty());
        // Esperando un permiso todavía no terminó... pero tampoco trabaja: cuenta como fin.
        let ended = turn_changes(&mut turns, &[card("a", AgentStatus::Ready)], t0 + Duration::from_secs(90));
        assert_eq!(ended, vec![("a".to_string(), t0 - TURN_SLACK)]);
        assert!(turns.is_empty());
        // Uno que desaparece trabajando se olvida sin avisar nada.
        turn_changes(&mut turns, &[card("b", AgentStatus::Working)], t0);
        assert!(turn_changes(&mut turns, &[], t0).is_empty() && turns.is_empty());
    }

    #[test]
    fn lo_que_llega_no_pisa_nada() {
        let dir = std::env::temp_dir().join(format!("atic-phone-inbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Cada nombre queda tomado al elegirlo: dos que llegan a la vez no chocan.
        let first = dir.join("foto.jpg");
        assert_eq!(unique_path(&first), Some(first.clone()));
        assert_eq!(unique_path(&first), Some(dir.join("foto (2).jpg")));
        let bare = dir.join("notas");
        std::fs::write(&bare, b"x").unwrap();
        assert_eq!(unique_path(&bare), Some(dir.join("notas (2)")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn said(kind: atic_sync::EntryKind, text: &str) -> atic_sync::AgentEntry {
        atic_sync::AgentEntry { kind, text: text.into(), images: Vec::new(), tool: None }
    }

    fn tool(id: &str, status: atic_sync::ToolStatus, detail: &str) -> atic_sync::AgentEntry {
        let call = atic_sync::ToolCall {
            id: id.into(),
            verb: "Bash".into(),
            target: "ls".into(),
            status,
            detail: Some(detail.into()),
            diff: None,
            truncated: false,
        };
        atic_sync::AgentEntry { kind: atic_sync::EntryKind::Tool, text: "Ejecutando ls".into(), images: Vec::new(), tool: Some(call) }
    }

    fn chat(start: usize, entries: Vec<(usize, atic_sync::AgentEntry)>) -> crate::agents::ChatEntries {
        crate::agents::ChatEntries { start, entries: entries.into_iter().map(|(at, entry)| ((at, 0), entry)).collect(), ..Default::default() }
    }

    #[test]
    fn a_un_celular_sin_parches_tampoco_le_llega_la_salida_de_un_archivo_con_claves() {
        use atic_sync::ToolStatus;
        let mut secrets = HashSet::new();
        let mut first = vec![tool("t1", ToolStatus::Running, crate::agents::hidden()), tool("t2", ToolStatus::Running, "ls")];
        drop_secret_outputs(&mut first, &mut secrets);
        // El resultado llega en una lectura posterior.
        let mut next = vec![tool("t1", ToolStatus::Done, "TOKEN=abc"), tool("t2", ToolStatus::Done, "a.rs")];
        drop_secret_outputs(&mut next, &mut secrets);
        assert_eq!(next[0].tool.as_ref().unwrap().detail, None);
        assert_eq!(next[1].tool.as_ref().unwrap().detail.as_deref(), Some("a.rs"));
    }

    #[test]
    fn al_celular_va_solo_lo_nuevo_de_la_conversacion() {
        use atic_sync::{EntryKind, ToolStatus};
        let prompt = said(EntryKind::User, "Revisa los tests");
        let first = chat(0, vec![(0, prompt.clone()), (1, tool("t1", ToolStatus::Running, "ls"))]);
        // La primera vez, todo.
        let (entries, reset) = chat_update(None, &first).unwrap();
        assert!(reset && entries.len() == 2);
        assert_eq!(chat_update(Some(&first), &first), None);
        // Terminó la herramienta y llegó texto: el resultado completa la entrada y lo nuevo va al final.
        let next = chat(0, vec![(0, prompt.clone()), (1, tool("t1", ToolStatus::Done, "a.rs")), (2, said(EntryKind::Assistant, "Hay"))]);
        let (entries, reset) = chat_update(Some(&first), &next).unwrap();
        assert!(!reset);
        assert_eq!(entries.len(), 2);
        let done = entries[0].tool.as_ref().unwrap();
        assert_eq!((entries[0].text.as_str(), done.id.as_str(), done.verb.as_str(), done.status), ("", "t1", "", ToolStatus::Done));
        assert_eq!(done.detail.as_deref(), Some("a.rs"));
        assert_eq!(entries[1].text, "Hay");
        // El texto que sigue llegando no se puede completar: va todo de nuevo.
        let more = chat(0, vec![(0, prompt.clone()), (1, tool("t1", ToolStatus::Done, "a.rs")), (2, said(EntryKind::Assistant, "Hay dos"))]);
        let (entries, reset) = chat_update(Some(&next), &more).unwrap();
        assert!(reset && entries.len() == 3);
        // Las últimas se corren (el pedido queda fijo): solo lo nuevo.
        let slid = chat(2, vec![(0, prompt.clone()), (2, said(EntryKind::Assistant, "Hay dos")), (3, said(EntryKind::Assistant, "Listo"))]);
        let (entries, reset) = chat_update(Some(&more), &slid).unwrap();
        assert!(!reset);
        assert_eq!(entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), vec!["Listo"]);
        // Un Rewind borra lo último: todo de nuevo.
        let rewound = chat(0, vec![(0, prompt)]);
        let (entries, reset) = chat_update(Some(&more), &rewound).unwrap();
        assert!(reset && entries.len() == 1);
    }
}
