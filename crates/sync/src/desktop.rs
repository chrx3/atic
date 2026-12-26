//! El lado del escritorio: escucha, acepta solo equipos pareados y publica.

use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use iroh::{
    endpoint::{presets, Connection, RecvStream, SendStream},
    Endpoint, EndpointId, SecretKey, TransportAddr,
};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    task::JoinHandle,
};
use tracing::debug;

use crate::{
    lock::MutexExt,
    proto::{
        feature, read_frame_max, write_frame, ActionInfo, AgentCard, CallAction, CallState, ChangedFile, Choice, ClipItem, Decision, FileHeader,
        FileKind, FileMatch, InputEvent, PcCommand, PcState, PhoneNotice, ProjectInfo, ToDesktop, ToPhone, ALPN, MAX_ACTIONS, MAX_ACTION_ID,
        MAX_ACTION_INPUT_BYTES, MAX_ACTION_REQ_ID, MAX_ACTION_RESULT_BYTES, MAX_CHANGED_FILES, MAX_CLIP_BYTES, MAX_GREETING, MAX_PROJECTS,
        MAX_PROJECT_SESSIONS,
    },
    ticket::{new_token, PairingTicket},
};

/// Cuánto vale un ticket de pareo desde que se muestra el QR.
const PAIRING_TTL: Duration = Duration::from_secs(5 * 60);
/// Un equipo que abre la conexión y no saluda no ocupa una tarea para siempre.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Cuánto espera un celular con ticket válido a que alguien acepte en el PC.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// Código QUIC al cerrar la conexión de un equipo revocado.
const CLOSE_REVOKED: u32 = 1;
/// Conexiones a la vez. El PC se anuncia en la LAN por mDNS: cualquiera de la
/// red puede abrir conexiones, y cada una ocupa una tarea hasta que saluda.
const MAX_CONNECTIONS: usize = 32;
/// Tope de una línea de [`Desktop::agent_output`] y del lote entero: un pegado
/// enorme en la consola no puede pasar el tope del mensaje y cortar la sesión.
const MAX_OUTPUT_LINE: usize = 8 * 1024;
const MAX_OUTPUT_BYTES: usize = 1 << 20;
/// El puntero aparte ([`ToPhone::Cursor`]) llega a ~60 Hz como mucho: lo que cae
/// dentro de este plazo del anterior para el mismo celular se descarta.
const CURSOR_MIN_INTERVAL: Duration = Duration::from_millis(12);
/// Mensajes que esperan salir hacia un celular. Llegar acá es que no lee hace
/// rato: se le corta la sesión en vez de ir botando mensajes.
const OUTBOX: usize = 4096;
/// Cuánto se recuerda lo ofrecido a un celular que se desconectó: al volver puede
/// pedir de nuevo (y seguir) una bajada cortada sin recargar la lista.
const OFFERED_TTL: Duration = Duration::from_secs(30 * 60);

pub struct DesktopConfig {
    pub secret_key: [u8; 32],
    /// Cómo se presenta en el celular ("PC de Carlos").
    pub name: String,
    /// Ids de los celulares ya pareados (lo que devolvió [`DesktopEvent::Paired`]).
    pub trusted: Vec<String>,
    /// Funciones prendidas desde el primer saludo (ver [`Desktop::enable`]):
    /// si se prenden después de abrir el canal, un celular que entra justo
    /// entremedio no las ve hasta reconectar.
    pub features: Vec<String>,
    /// Carpeta de los archivos que mande el celular.
    pub inbox: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DesktopEvent {
    /// Un equipo trajo un ticket válido. No entra hasta que alguien lo acepte
    /// con [`Desktop::approve_pairing`]: quien saque una foto al QR no se cuela.
    /// `install_id`: la instalación de la app ([`ToDesktop::Pair`]); con él quien hospeda
    /// sabe si es un celular que ya tenía (reinstalado) y lo reemplaza.
    PairRequested { device_id: String, device_name: String, install_id: Option<String> },
    /// Un equipo quedó pareado. Quien hospeda guarda `device_id`.
    Paired { device_id: String, device_name: String, install_id: Option<String> },
    /// `features`: lo que sabe hacer ese celular (ver [`feature`]).
    Connected { device_id: String, device_name: String, features: Vec<String>, install_id: Option<String> },
    Disconnected { device_id: String },
    /// Respuesta a un permiso. Quien hospeda la aplica y publica la foto nueva.
    Decide {
        device_id: String,
        agent_id: String,
        permission_id: String,
        decision: Decision,
    },
    /// Respuestas a una pregunta del agente (ver [`ToDesktop::Answer`]).
    Answer {
        device_id: String,
        agent_id: String,
        permission_id: String,
        answers: Vec<String>,
    },
    /// Texto que el usuario mandó desde el celular.
    Clip { device_id: String, item: ClipItem },
    /// Medios o grabación. Quien hospeda lo ejecuta y publica el estado nuevo.
    Command { device_id: String, command: PcCommand },
    /// El celular quiere la imagen entera de un ítem del historial. Quien
    /// hospeda contesta con [`Desktop::send_image`].
    FetchImage { device_id: String, id: String },
    /// Una imagen que mandó el celular para el portapapeles del PC.
    Image { device_id: String, mime: String, data: Vec<u8> },
    /// El historial del celular al conectarse: sumar lo que falte, borrar lo borrado.
    ClipSync { device_id: String, items: Vec<ClipItem>, deleted: Vec<String> },
    /// Una imagen del historial del celular, para sumarla al del PC.
    ClipImage { device_id: String, id: String, mime: String, data: Vec<u8> },
    /// El usuario borró ítems en el celular.
    ClipDelete { device_id: String, ids: Vec<String> },
    /// Lo que suena en el celular. `media` en `None`: nada.
    PhoneMedia {
        device_id: String,
        media: Option<crate::proto::MediaState>,
        art: Option<Vec<u8>>,
    },
    /// Lo que pide o cuenta el celular con las funciones que este PC prendió con
    /// [`Desktop::enable`]. Sin prender ninguna, no llega nada de esto.
    Phone { device_id: String, request: PhoneRequest },
    /// Cámara y micrófono del celular ([`ToDesktop::CameraState`]): en qué van,
    /// qué ofrecen y cómo están de zoom, linterna y silencio. Solo llega con
    /// [`feature::CAMERA`] o [`feature::MIC`] prendida y con el mensaje válido.
    CameraState { device_id: String, state: crate::proto::CameraStateInfo },
    /// Tamaño en píxeles de la pantalla del celular tal como está girada ahora
    /// ([`ToDesktop::PhoneDisplay`]), para ubicar su cursor. Solo llega con
    /// [`feature::CURSOR_IN`] en los dos lados y el tamaño dentro de rango.
    PhoneDisplay { device_id: String, width: u32, height: u32 },
    /// El cursor de este PC dejó el celular y por qué
    /// ([`ToDesktop::CursorLeft`]): el usuario tocó el celular, se bloqueó, se
    /// apagó la opción… El cursor ya no está adentro en ese celular.
    CursorLeft { device_id: String, reason: crate::CursorLeft },
}

/// Lo nuevo que manda el celular, cada cosa detrás de su [`feature`].
#[derive(Debug, Clone, PartialEq)]
pub enum PhoneRequest {
    /// Una notificación nueva o actualizada ([`feature::NOTICES`]).
    Notice(PhoneNotice),
    NoticeRemoved { key: String },
    /// La llamada en curso; `None`: terminó ([`feature::CALLS`]).
    Call(Option<CallState>),
    /// Texto para un agente ([`feature::PROMPT`]). Las imágenes y los
    /// `clip_ids` (imágenes del historial de este PC) solo llegan con
    /// [`feature::AGENTS`] y ya revisadas ([`crate::prompt_images_ok`]).
    Prompt { agent_id: String, text: String, images: Vec<crate::PromptImage>, clip_ids: Vec<String> },
    /// Aceptar, abrir o detener un agente ([`feature::AGENTS`]; detener pide
    /// además [`feature::PROMPT`]).
    AgentAction { agent_id: String, action: crate::AgentAction },
    /// Mirar en vivo un agente; `None`: dejar de mirar ([`feature::WATCH`]). Quien
    /// hospeda contesta con [`Desktop::agent_output`].
    Watch { agent_id: Option<String> },
    /// Un archivo que ya quedó en la carpeta de entrada ([`feature::FILES`]).
    File { header: FileHeader, path: PathBuf },
    /// El puntero o el teclado de este PC ([`feature::REMOTE`]).
    Input(InputEvent),
    /// Abrir un enlace en el navegador del PC; ya viene revisado con
    /// [`crate::is_web_url`] ([`feature::LINKS`]).
    OpenUrl { url: String },
    /// La foto que se pidió con [`Desktop::take_photo`] ([`feature::PHOTO`]).
    Photo { mime: String, data: Vec<u8> },
    /// El celular pide prender estas funciones (solo [`feature::requestable`],
    /// sin repetir). Quien hospeda pregunta y contesta con
    /// [`Desktop::answer_access`] ([`feature::ACCESS`]).
    Access { features: Vec<String> },
    /// Los proyectos de Atic Code; se contesta con [`Desktop::send_projects`] ([`feature::PROJECTS`]).
    ListProjects,
    /// Una conversación nueva con su primer mensaje (`project_id` de
    /// [`ProjectInfo::id`]); se contesta con [`Desktop::chat_created`]. Llega solo con
    /// [`feature::PROJECTS`] y [`feature::PROMPT`] prendidos, y las imágenes revisadas.
    NewChat {
        req_id: String,
        project_id: String,
        agent: Option<String>,
        model: Option<String>,
        text: String,
        images: Vec<crate::PromptImage>,
    },
    /// El modelo (vacío: el predeterminado) y el esfuerzo de una conversación
    /// ([`feature::PROJECTS`] y [`feature::PROMPT`]). Si no se puede, [`Desktop::code_error`].
    SetModel { agent_id: String, model: String, effort: Option<String> },
    /// El modo de permisos de una conversación. Quien hospeda decide si permite
    /// `bypassPermissions` ([`feature::PROJECTS`] y [`feature::PROMPT`]).
    SetMode { agent_id: String, mode: String },
    /// Lo que cambió en el proyecto de un agente; se contesta con
    /// [`Desktop::send_changes`] ([`feature::PROJECTS`]).
    ListChanges { agent_id: String },
    /// Un archivo del proyecto que el celular bajó (o intentó bajar), para avisarlo en
    /// el PC. Lo revisa y lo manda este canal solo ([`feature::PROJECT_FILES`]).
    FileFetched { agent_id: String, rel_path: String, size: u64, error: Option<String> },
    /// Qué pasó con un enlace que se mandó con [`Desktop::open_url`]: se abrió en el
    /// celular o su usuario dijo que no ([`feature::LINK_RESULT`]). No llega siempre:
    /// un celular viejo no lo manda, y uno nuevo tampoco si nadie contestó.
    UrlResult { url: String, opened: bool },
    /// El celular pide la lista de acciones del PC; se contesta con
    /// [`Desktop::send_actions`] ([`feature::ACTIONS`]).
    ListActions { req_id: String },
    /// El celular pide ejecutar una acción del PC; se contesta con
    /// [`Desktop::send_action_result`] ([`feature::ACTIONS`]).
    RunAction { req_id: String, id: String, input: String },
    /// El celular pide un archivo por su ruta en el PC, fuera del proyecto si hace falta.
    /// Quien hospeda decide si la ruta vale (la carpeta del agente o algo que el agente
    /// nombró, nada sensible) y contesta con
    /// [`Desktop::answer_fetch_path`] ([`feature::CHAT_FILES`]).
    FetchPath { agent_id: String, path: String, req_id: String },
    /// El celular pide los comandos con «/» y las skills de un agente; se contesta con
    /// [`Desktop::send_commands`] ([`feature::COMMANDS`]).
    ListCommands { agent_id: String, req_id: String },
    /// Una operación de Atic Code que este PC anunció ([`crate::op_feature`]); se contesta
    /// con [`Desktop::reply_op`]. `input` es JSON sin revisar.
    CodeOp { req_id: String, op: String, input: String },
    /// Lo anterior a `before` en la conversación que mira; se contesta con
    /// [`Desktop::send_chat_page`] ([`feature::CHAT_PATCH`]). `limit` ya viene en su tope.
    ChatHistory { agent_id: String, req_id: String, before: Option<crate::EntryKey>, limit: u32 },
}

/// Un archivo que quien hospeda aprobó para [`Desktop::answer_fetch_path`]: la ruta real
/// (ya canónica) y su tamaño.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPath {
    pub path: PathBuf,
    pub size: u64,
}

/// Lo que se le mostró a un celular del proyecto de un agente (cambios, artefactos o
/// búsqueda): solo eso puede pedir.
#[derive(Debug, Clone, Default)]
struct Offered {
    root: PathBuf,
    paths: HashSet<String>,
}

/// Revisa un [`ToDesktop::FetchFile`]: la ruta tiene que estar en lo ofrecido a ese
/// celular para ese agente y pasar [`crate::project::resolve`].
fn check_fetch(
    offered: &HashMap<(EndpointId, String), Offered>,
    device: EndpointId,
    agent_id: &str,
    rel_path: &str,
) -> std::result::Result<crate::project::Resolved, crate::project::Refusal> {
    use crate::project::Refusal;
    let parts = crate::project::clean_parts(rel_path).ok_or(Refusal::BadPath)?;
    let list = offered.get(&(device, agent_id.to_string())).ok_or(Refusal::NotOffered)?;
    if !list.paths.contains(&parts.join("/")) {
        return Err(Refusal::NotOffered);
    }
    crate::project::resolve(&list.root, rel_path)
}

/// La cola de salida de una sesión.
struct Outbox {
    tx: mpsc::Sender<ToPhone>,
    conn: Connection,
}

impl Outbox {
    /// Nunca se descarta en silencio: una respuesta perdida dejaba a la operación
    /// esperando para siempre. Con la cola llena se corta la sesión y el celular,
    /// al volver, lo pide todo de nuevo.
    fn queue(&self, msg: ToPhone) -> bool {
        match self.tx.try_send(msg) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(equipo = %self.conn.remote_id(), "el celular no recibe lo que se le manda; se corta la sesión");
                self.conn.close(0u32.into(), b"backlog");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }
}

/// Un texto copiado y de dónde salió, para no devolvérselo a quien lo mandó.
#[derive(Clone)]
struct Outgoing {
    item: ClipItem,
    from: Option<EndpointId>,
}

struct Shared {
    name: String,
    trusted: Mutex<HashSet<EndpointId>>,
    pairing: Mutex<Option<(String, Instant)>>,
    approvals: Mutex<HashMap<EndpointId, oneshot::Sender<bool>>>,
    live: Mutex<HashMap<EndpointId, Connection>>,
    agents: watch::Sender<Vec<AgentCard>>,
    pc: watch::Sender<PcState>,
    history: watch::Sender<Vec<ClipItem>>,
    /// La cola de cada celular conectado: por ahí va todo lo que no se puede perder
    /// ([`Shared::post`]).
    outboxes: Mutex<HashMap<EndpointId, Outbox>>,
    /// El puntero, que a 60 por segundo sí se puede botar si el celular se atrasa.
    cursor_feed: broadcast::Sender<(EndpointId, ToPhone)>,
    /// Desde cuándo está desconectado cada celular del que se guarda lo ofrecido.
    departed: Mutex<HashMap<EndpointId, Instant>>,
    clips: broadcast::Sender<Outgoing>,
    events: mpsc::UnboundedSender<DesktopEvent>,
    /// Lo que este PC prendió ([`Desktop::enable`]); se anuncia al saludar.
    features: Mutex<Vec<String>>,
    /// Dónde quedan los archivos que manda el celular.
    inbox: Mutex<Option<PathBuf>>,
    /// Lo que sabe hacer cada celular conectado.
    phone_features: Mutex<HashMap<EndpointId, Vec<String>>>,
    /// El último puntero mandado a cada celular y cuándo ([`Desktop::send_cursor`]).
    cursors: Mutex<HashMap<EndpointId, (Instant, bool)>>,
    /// Quién muestra el video de un celular ([`Desktop::on_video`]).
    video: Mutex<Option<Arc<crate::video::VideoHandler>>>,
    /// Quién comparte la pantalla del PC ([`Desktop::on_screen_request`]).
    screen: Mutex<Option<Arc<crate::video::ScreenHandler>>>,
    /// Quién muestra la cámara del celular ([`Desktop::on_camera`]).
    camera: Mutex<Option<Arc<crate::video::VideoHandler>>>,
    /// Quién recibe el audio del celular ([`Desktop::on_audio`]).
    audio: Mutex<Option<Arc<crate::audio::AudioHandler>>>,
    /// Las cámaras en curso, para cortarlas al apagar la opción o revocar.
    cameras: crate::video::CameraCutMap,
    /// Los audios en curso, por equipo: al apagar [`feature::MIC`] o revocar se
    /// cierra la conexión (y uno nuevo reemplaza al anterior).
    audios: Mutex<HashMap<EndpointId, (u64, Connection)>>,
    /// Las pantallas del PC que se están viendo, por token: al apagar
    /// [`feature::SCREEN_OUT`] o revocar se cierra la conexión.
    screens: Mutex<HashMap<u64, (EndpointId, Connection)>>,
    /// Tokens de sesión para no borrar el reemplazo al terminar uno viejo.
    tokens: AtomicU64,
    /// Los archivos de proyecto que cada celular puede pedir, por agente ([`check_fetch`]).
    offered: Mutex<HashMap<(EndpointId, String), Offered>>,
    /// Los archivos ofrecidos a un celular que esperan su respuesta ([`feature::FILE_OFFER`]).
    /// Por el id del envío, que es al azar: un celular no adivina el de otro.
    file_answers: crate::files::Answers,
    /// Tope de un archivo que manda el celular ([`Desktop::set_file_limit`]).
    file_limit: AtomicU64,
}

impl Shared {
    /// Corta las pantallas del PC en curso: las de `device`, o todas.
    fn cut_screens(&self, device: Option<EndpointId>, code: u32, reason: &[u8]) {
        let mut cuts = Vec::new();
        self.screens.lock_or_recover().retain(|_, (id, conn)| {
            let cut = device.is_none_or(|d| d == *id);
            if cut {
                cuts.push(conn.clone());
            }
            !cut
        });
        for conn in cuts {
            conn.close(code.into(), reason);
        }
    }

    /// El token vale una sola vez y solo dentro de su plazo.
    fn take_pairing(&self, token: &str) -> bool {
        let mut slot = self.pairing.lock_or_recover();
        match slot.as_ref() {
            Some((t, until)) if t == token && Instant::now() < *until => {
                *slot = None;
                true
            }
            _ => false,
        }
    }

    fn is_trusted(&self, id: &EndpointId) -> bool {
        self.trusted.lock_or_recover().contains(id)
    }

    fn emit(&self, event: DesktopEvent) {
        let _ = self.events.send(event);
    }

    /// Encola un mensaje para un celular, o para todos (`None`). `false` si no
    /// salió a ninguno.
    fn post(&self, to: Option<EndpointId>, msg: ToPhone) -> bool {
        let outboxes = self.outboxes.lock_or_recover();
        match to {
            Some(to) => outboxes.get(&to).is_some_and(|outbox| outbox.queue(msg)),
            None => outboxes.values().fold(false, |sent, outbox| outbox.queue(msg.clone()) || sent),
        }
    }

    fn enabled(&self, f: &str) -> bool {
        self.features.lock_or_recover().iter().any(|x| x == f)
    }

    /// Los dos lados tienen la función: se puede mandar.
    fn both(&self, device: &EndpointId, f: &str) -> bool {
        self.enabled(f) && self.phone_features.lock_or_recover().get(device).is_some_and(|fs| fs.iter().any(|x| x == f))
    }
}

pub struct Desktop {
    endpoint: Endpoint,
    shared: Arc<Shared>,
    accept_task: JoinHandle<()>,
}

impl Desktop {
    pub async fn start(config: DesktopConfig) -> Result<(Self, mpsc::UnboundedReceiver<DesktopEvent>)> {
        let trusted = config
            .trusted
            .iter()
            .map(|id| id.parse::<EndpointId>().with_context(|| format!("id de equipo inválido: {id}")))
            .collect::<Result<HashSet<_>>>()?;
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(SecretKey::from_bytes(&config.secret_key))
            .alpns(vec![ALPN.to_vec(), crate::video::VIDEO_ALPN_2.to_vec(), crate::video::VIDEO_ALPN.to_vec(), crate::audio::AUDIO_ALPN.to_vec()])
            // Para la pantalla del PC en el celular; los mensajes y archivos no pierden nada.
            .transport_config(crate::video::video_transport())
            .bind()
            .await
            .map_err(|e| anyhow!("no se pudo abrir el canal: {e:#}"))?;
        crate::add_mdns(&endpoint);
        if let Some(inbox) = &config.inbox {
            crate::files::clean_partials(inbox);
        }

        let (events, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            name: config.name,
            trusted: Mutex::new(trusted),
            pairing: Mutex::new(None),
            approvals: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            agents: watch::Sender::new(Vec::new()),
            pc: watch::Sender::new(PcState::default()),
            history: watch::Sender::new(Vec::new()),
            outboxes: Mutex::new(HashMap::new()),
            cursor_feed: broadcast::Sender::new(64),
            departed: Mutex::new(HashMap::new()),
            clips: broadcast::Sender::new(16),
            events,
            features: Mutex::new(config.features),
            inbox: Mutex::new(config.inbox),
            phone_features: Mutex::new(HashMap::new()),
            cursors: Mutex::new(HashMap::new()),
            video: Mutex::new(None),
            screen: Mutex::new(None),
            camera: Mutex::new(None),
            audio: Mutex::new(None),
            cameras: Arc::new(Mutex::new(HashMap::new())),
            audios: Mutex::new(HashMap::new()),
            screens: Mutex::new(HashMap::new()),
            tokens: AtomicU64::new(1),
            offered: Mutex::new(HashMap::new()),
            file_answers: Default::default(),
            file_limit: AtomicU64::new(crate::proto::MAX_FILE_BYTES),
        });
        let accept_task = tokio::spawn(accept_loop(endpoint.clone(), shared.clone()));
        Ok((Self { endpoint, shared, accept_task }, rx))
    }

    pub fn id(&self) -> String {
        self.endpoint.id().to_string()
    }

    /// Prende funciones nuevas (ver [`feature`]): se anuncian al celular al
    /// saludar y desde ahí llegan sus [`DesktopEvent::Phone`]. `inbox` es la
    /// carpeta para los archivos que mande el celular (sin ella no se reciben).
    /// Vale para las sesiones que empiecen después.
    ///
    /// A los celulares conectados que lo entienden ([`feature::ACCESS`]) se les
    /// avisa al tiro: no hace falta reconectar para usar lo recién prendido.
    pub fn enable(&self, features: Vec<String>, inbox: Option<PathBuf>) {
        let (changed, camera_off, mic_off, screen_off) = {
            let mut current = self.shared.features.lock_or_recover();
            let was = current.clone();
            let changed = *current != features;
            *current = features.clone();
            let camera_off = was.iter().any(|f| f == feature::CAMERA) && !features.iter().any(|f| f == feature::CAMERA);
            let mic_off = was.iter().any(|f| f == feature::MIC) && !features.iter().any(|f| f == feature::MIC);
            let screen_off = was.iter().any(|f| f == feature::SCREEN_OUT) && !features.iter().any(|f| f == feature::SCREEN_OUT);
            (changed, camera_off, mic_off, screen_off)
        };
        if let Some(inbox) = &inbox {
            crate::files::clean_partials(inbox);
        }
        *self.shared.inbox.lock_or_recover() = inbox;
        // Apagar cámara, micrófono o ver este PC corta lo que venga en curso: el
        // video de cámara recibe `Stop`; el audio y la pantalla se cierran.
        if camera_off {
            let cuts: Vec<_> = self.shared.cameras.lock_or_recover().drain().map(|(_, (_, tx))| tx).collect();
            for tx in cuts.into_iter().filter_map(|tx| tx.upgrade()) {
                let _ = tx.send(crate::video::VideoControl::Stop);
            }
        }
        if mic_off {
            let cuts: Vec<_> = self.shared.audios.lock_or_recover().drain().map(|(_, (_, conn))| conn).collect();
            for conn in cuts {
                conn.close(0u32.into(), b"mic off");
            }
        }
        if screen_off {
            self.shared.cut_screens(None, 0, b"screen off");
        }
        if !changed {
            return;
        }
        let phones: Vec<EndpointId> = self
            .shared
            .phone_features
            .lock_or_recover()
            .iter()
            .filter(|(_, fs)| fs.iter().any(|f| f == feature::ACCESS))
            .map(|(id, _)| *id)
            .collect();
        for phone in phones {
            self.shared.post(Some(phone), ToPhone::Features { features: features.clone() });
        }
    }

    /// La respuesta a [`PhoneRequest::Access`]. Si se aceptó, llamar antes a
    /// [`Desktop::enable`] con lo nuevo: así el celular ya lo tiene al leerla.
    pub fn answer_access(&self, device_id: &str, features: Vec<String>, granted: bool) -> bool {
        self.send_if(device_id, feature::ACCESS, ToPhone::AccessAnswer { features, granted })
    }

    /// Lo que sabe hacer un celular conectado. Vacío si no está o es viejo.
    pub fn phone_features(&self, device_id: &str) -> Vec<String> {
        let Ok(id) = device_id.parse::<EndpointId>() else {
            return Vec::new();
        };
        self.shared.phone_features.lock_or_recover().get(&id).cloned().unwrap_or_default()
    }

    /// Las direcciones propias de un celular conectado, por las que llega directo: dos
    /// conexiones que comparten una salen del mismo aparato. Sin las IPv4 públicas, que son
    /// del router y las usa toda la casa. Vacío si va por un relé.
    pub fn phone_addrs(&self, device_id: &str) -> Vec<IpAddr> {
        let Ok(id) = device_id.parse::<EndpointId>() else {
            return Vec::new();
        };
        let Some(conn) = self.shared.live.lock_or_recover().get(&id).cloned() else {
            return Vec::new();
        };
        conn.paths()
            .iter()
            .filter_map(|path| match path.remote_addr() {
                TransportAddr::Ip(addr) => own_addr(addr.ip()),
                _ => None,
            })
            .collect()
    }

    /// Manda algo a un celular si los dos tienen la función `f`.
    fn send_if(&self, device_id: &str, f: &str, msg: ToPhone) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        self.shared.both(&to, f) && self.shared.post(Some(to), msg)
    }

    /// Si el celular permite controlar su pantalla ahora.
    pub fn phone_screen_control(&self, device_id: &str) -> bool {
        self.shared.enabled(feature::SCREEN_CONTROL) && self.phone_features(device_id).iter().any(|f| f == feature::SCREEN_CONTROL)
    }

    /// Entrada al celular; nunca se manda a pares antiguos.
    pub fn phone_input(&self, device_id: &str, event: InputEvent) -> bool {
        event.valid() && self.send_if(device_id, feature::SCREEN_CONTROL, ToPhone::Input { event })
    }

    /// El cursor de este PC cruza a la pantalla de ese celular ([`feature::CURSOR_IN`]
    /// en los dos lados), en `x`, `y` de 0 a 1 sobre la pantalla ya girada (el
    /// margen chico de redondeo se recorta). `false` si no vale la coordenada o
    /// alguno de los dos no tiene la función: un celular viejo no conoce el
    /// mensaje y cortaría la sesión al recibirlo.
    pub fn cursor_enter(&self, device_id: &str, x: f32, y: f32) -> bool {
        if !crate::proto::en_el_cuadro(x) || !crate::proto::en_el_cuadro(y) {
            return false;
        }
        let action = crate::proto::CursorAction::Enter {
            x: crate::proto::en_el_cuadro_recortado(x),
            y: crate::proto::en_el_cuadro_recortado(y),
        };
        self.send_if(device_id, feature::CURSOR_IN, ToPhone::CursorIn { action })
    }

    /// El cursor de este PC sale de la pantalla de ese celular. `false` si
    /// alguno de los dos no tiene [`feature::CURSOR_IN`].
    pub fn cursor_leave(&self, device_id: &str) -> bool {
        self.send_if(device_id, feature::CURSOR_IN, ToPhone::CursorIn { action: crate::proto::CursorAction::Leave })
    }

    /// Entrada del cursor ya cruzado en ese celular: vale con [`feature::CURSOR_IN`]
    /// en los dos lados y el evento válido, sin compartir pantalla ni pedir
    /// [`feature::SCREEN_CONTROL`].
    pub fn cursor_input(&self, device_id: &str, event: InputEvent) -> bool {
        event.valid() && self.send_if(device_id, feature::CURSOR_IN, ToPhone::Input { event })
    }

    /// El puntero del PC sobre el cuadro que ese celular mira (0..1; fuera del
    /// cuadro, `visible: false`), para que lo dibuje encima del video.
    /// `false` si ese celular no anunció [`feature::SCREEN_CURSOR`], no está
    /// conectado o el anterior salió hace menos de 12 ms (salvo que cambie
    /// `visible`). Este lado no necesita anunciar nada: quien dibuja es el celular.
    pub fn send_cursor(&self, device_id: &str, x: f32, y: f32, visible: bool) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        if !self.shared.phone_features.lock_or_recover().get(&to).is_some_and(|fs| fs.iter().any(|f| f == feature::SCREEN_CURSOR)) {
            return false;
        }
        let mut cursors = self.shared.cursors.lock_or_recover();
        if !cursor_fresh(cursors.get(&to).copied(), Instant::now(), visible) {
            return false;
        }
        if self.shared.cursor_feed.send((to, ToPhone::Cursor { x, y, visible })).is_err() {
            return false;
        }
        cursors.insert(to, (Instant::now(), visible));
        true
    }

    /// Contestar una notificación del celular.
    pub fn notice_reply(&self, device_id: &str, key: String, text: String) -> bool {
        self.send_if(device_id, feature::NOTICES, ToPhone::NoticeReply { key, text })
    }

    /// Descartar una notificación del celular.
    pub fn notice_dismiss(&self, device_id: &str, key: String) -> bool {
        self.send_if(device_id, feature::NOTICES, ToPhone::NoticeDismiss { key })
    }

    /// Contestar o colgar la llamada del celular.
    pub fn call_action(&self, device_id: &str, action: CallAction) -> bool {
        self.send_if(device_id, feature::CALLS, ToPhone::CallAction { action })
    }

    /// Hace sonar ese celular para encontrarlo; `false` para que se calle.
    pub fn ring_phone(&self, device_id: &str, on: bool) -> bool {
        self.send_if(device_id, feature::FIND, ToPhone::Ring { on })
    }

    /// Abre un enlace en el navegador de ese celular. Solo `http` y `https`
    /// ([`crate::is_web_url`]).
    pub fn open_url(&self, device_id: &str, url: String) -> bool {
        crate::is_web_url(&url) && self.send_if(device_id, feature::LINKS, ToPhone::OpenUrl { url })
    }

    /// Pide una foto con la cámara de ese celular; llega como [`PhoneRequest::Photo`].
    pub fn take_photo(&self, device_id: &str) -> bool {
        self.send_if(device_id, feature::PHOTO, ToPhone::TakePhoto)
    }

    /// Le pide al celular que comparta su pantalla ([`feature::SCREEN_REQUEST`]); con
    /// `open`, la clave de un aviso suyo, también abre la app de ese aviso. El usuario
    /// del celular tiene que aceptar: si no acepta, no pasa nada.
    pub fn request_screen(&self, device_id: &str, open: Option<String>) -> bool {
        self.send_if(device_id, feature::SCREEN_REQUEST, ToPhone::ShareScreen { open })
    }

    /// Le pide al celular su cámara y/o su micrófono ([`feature::CAMERA`] y
    /// [`feature::MIC`]). Solo sale a quien anuncia lo que se pide y si este PC
    /// tiene prendida cada función pedida. El usuario del celular acepta en cada
    /// sesión. Pedir ninguno de los dos es parar ([`Desktop::stop_camera`]).
    pub fn request_camera(&self, device_id: &str, camera: bool, mic: bool) -> bool {
        if !camera && !mic {
            return self.stop_camera(device_id);
        }
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        let phone = self
            .shared
            .phone_features
            .lock_or_recover()
            .get(&to)
            .cloned()
            .unwrap_or_default();
        let wanted = |on: bool, f: &str| !on || (self.shared.enabled(f) && phone.iter().any(|x| x == f));
        wanted(camera, feature::CAMERA)
            && wanted(mic, feature::MIC)
            && self.shared.post(Some(to), ToPhone::ShareCamera { open: true, camera, mic })
    }

    /// Le pide al celular que pare su cámara y su micrófono (`open: false`).
    /// Sale a quien anunció alguna de las dos, tenga este PC prendida la opción o no
    /// (apagar la opción igual tiene que poder cortarla).
    pub fn stop_camera(&self, device_id: &str) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        let knows = self
            .shared
            .phone_features
            .lock_or_recover()
            .get(&to)
            .is_some_and(|fs| fs.iter().any(|f| f == feature::CAMERA || f == feature::MIC));
        // Si algo está llegando, el celular conoce el mensaje aunque recién haya
        // apagado su interruptor y ya no lo anuncie.
        let live = self.shared.cameras.lock_or_recover().contains_key(device_id) || self.shared.audios.lock_or_recover().contains_key(&to);
        (knows || live) && self.shared.post(Some(to), ToPhone::ShareCamera { open: false, camera: false, mic: false })
    }

    /// Le pide al celular que deje controlarlo ([`feature::CONTROL_REQUEST`]). Decide el
    /// usuario del celular; si acepta, llega [`DesktopEvent`] con las funciones nuevas.
    pub fn request_control(&self, device_id: &str) -> bool {
        self.send_if(device_id, feature::CONTROL_REQUEST, ToPhone::RequestControl)
    }

    /// Lo que escribió el agente que ese celular mira (ver [`PhoneRequest::Watch`]).
    pub fn agent_output(&self, device_id: &str, agent_id: String, lines: Vec<String>, reset: bool) -> bool {
        self.send_if(device_id, feature::WATCH, ToPhone::AgentOutput { agent_id, lines: cap_output(lines), reset })
    }

    /// Lo que escribió el agente que ese celular mira, por partes y con
    /// imágenes. Solo a un celular con [`feature::AGENTS`]; si no, `false` y va
    /// por [`Desktop::agent_output`]. Lo que no cabe en un mensaje se corta:
    /// textos larguísimos y, de atrás hacia adelante, imágenes y partes viejas.
    pub fn agent_entries(&self, device_id: &str, agent_id: String, entries: Vec<crate::AgentEntry>, reset: bool) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        let has = self.shared.phone_features.lock_or_recover().get(&to).is_some_and(|fs| fs.iter().any(|f| f == feature::AGENTS));
        let entries = tools_for(entries, self.shared.both(&to, feature::TOOLS));
        let before = entries.len();
        let entries = notices_for(entries, self.phone_features(device_id).iter().any(|f| f == feature::ENTRY_NOTICES));
        // Si solo había avisos y el celular no los entiende, no queda nada que mandar
        // (y no es un fallo: quien mira sigue mirando).
        if entries.is_empty() && before > 0 && !reset {
            return has && self.shared.enabled(feature::WATCH);
        }
        has && self.shared.enabled(feature::WATCH)
            && self.shared.post(Some(to), ToPhone::AgentEntries { agent_id, entries: cap_entries(entries), reset })
    }

    /// Contesta [`PhoneRequest::ListProjects`]. Lo que pasa de los topes se omite.
    pub fn send_projects(
        &self,
        device_id: &str,
        mut projects: Vec<ProjectInfo>,
        agents: Vec<Choice>,
        models: Vec<Choice>,
        efforts: Vec<Choice>,
        modes: Vec<Choice>,
        bypass: bool,
    ) -> bool {
        projects.truncate(MAX_PROJECTS);
        for project in &mut projects {
            project.sessions.truncate(MAX_PROJECT_SESSIONS);
        }
        self.send_if(device_id, feature::PROJECTS, ToPhone::Projects { projects, agents, models, efforts, modes, bypass })
    }

    /// Contesta [`PhoneRequest::NewChat`]: la clave de la conversación nueva o por qué no.
    pub fn chat_created(&self, device_id: &str, req_id: String, result: std::result::Result<String, String>) -> bool {
        let msg = match result {
            Ok(key) => ToPhone::ChatCreated { req_id, ok: true, reason: None, chat_key: Some(key) },
            Err(reason) => ToPhone::ChatCreated { req_id, ok: false, reason: Some(reason), chat_key: None },
        };
        self.send_if(device_id, feature::PROJECTS, msg)
    }

    /// Avisa que lo que pidió el celular sobre un agente no se pudo hacer.
    pub fn code_error(&self, device_id: &str, agent_id: Option<String>, reason: String) -> bool {
        self.send_if(device_id, feature::PROJECTS, ToPhone::CodeError { agent_id, reason })
    }

    /// Contesta [`PhoneRequest::ListActions`] ([`feature::ACTIONS`]). Lo que pasa de
    /// [`MAX_ACTIONS`] se omite.
    pub fn send_actions(&self, device_id: &str, req_id: String, mut actions: Vec<ActionInfo>) -> bool {
        actions.truncate(MAX_ACTIONS);
        self.send_if(device_id, feature::ACTIONS, ToPhone::Actions { req_id, actions })
    }

    /// Contesta [`PhoneRequest::ListCommands`] ([`feature::COMMANDS`]): la lista sale limpia
    /// ([`crate::clean_commands`]), sin repetidos y hasta [`crate::MAX_COMMANDS`].
    pub fn send_commands(&self, device_id: &str, req_id: String, commands: Vec<crate::SlashCommand>) -> bool {
        self.send_if(device_id, feature::COMMANDS, ToPhone::Commands { req_id, commands: crate::clean_commands(commands) })
    }

    /// Contesta [`PhoneRequest::CodeOp`]: el JSON del resultado, o el código y el mensaje de
    /// por qué no. Uno que pasa [`crate::MAX_CODE_RESULT`] sale como `too_large`.
    pub fn reply_op(&self, device_id: &str, req_id: String, result: std::result::Result<String, (String, String)>) -> bool {
        let msg = match result {
            Ok(body) if body.len() > crate::MAX_CODE_RESULT => ToPhone::CodeReply {
                req_id,
                ok: false,
                result: None,
                code: Some("too_large".into()),
                message: Some("La respuesta es demasiado grande para el celular.".into()),
            },
            Ok(body) => ToPhone::CodeReply { req_id, ok: true, result: Some(body), code: None, message: None },
            Err((code, message)) => ToPhone::CodeReply { req_id, ok: false, result: None, code: Some(code), message: Some(message) },
        };
        self.send_if(device_id, feature::CODE_OPS, msg)
    }

    /// Avisa a todos los celulares que entienden [`feature::CODE_OPS`] que algo cambió en
    /// Atic Code. Devuelve a cuántos salió.
    pub fn push_code(&self, topic: &str, payload: &str) -> usize {
        if payload.len() > crate::MAX_CODE_RESULT {
            return 0;
        }
        let phones: Vec<String> = self.shared.live.lock_or_recover().keys().map(|id| id.to_string()).collect();
        phones
            .iter()
            .filter(|id| self.send_if(id, feature::CODE_OPS, ToPhone::CodePush { topic: topic.to_string(), payload: payload.to_string() }))
            .count()
    }

    /// Como [`Desktop::push_code`], pero solo a ese celular (la pantalla de su terminal).
    /// `false` si no salió.
    pub fn push_code_to(&self, device_id: &str, topic: &str, payload: &str) -> bool {
        payload.len() <= crate::MAX_CODE_RESULT
            && self.send_if(device_id, feature::CODE_OPS, ToPhone::CodePush { topic: topic.to_string(), payload: payload.to_string() })
    }

    /// Lo que cambió en la conversación que mira ese celular ([`feature::CHAT_PATCH`]).
    /// `false` si no lo entiende (va por [`Desktop::agent_entries`]) o si, ya recortado,
    /// no cabe en un mensaje: quien hospeda lo parte en varios (`rev` seguidos).
    pub fn send_chat_patch(&self, device_id: &str, patch: crate::ChatPatch) -> bool {
        fit_patch(patch).is_some_and(|patch| self.send_if(device_id, feature::CHAT_PATCH, ToPhone::ChatPatch { patch }))
    }

    /// Contesta [`PhoneRequest::ChatHistory`]: `entries` de lo más viejo a lo más nuevo. Si
    /// no caben todas, se van las más viejas y queda `older`.
    pub fn send_chat_page(&self, device_id: &str, agent_id: String, req_id: String, epoch: String, page: std::result::Result<(Vec<crate::KeyedEntry>, bool), String>) -> bool {
        let (entries, older, error) = match page {
            Ok((entries, older)) => {
                let total = entries.len();
                let kept = cap_keyed(entries);
                let cut = kept.len() < total;
                (kept, older || cut, None)
            }
            Err(error) => (Vec::new(), false, Some(error)),
        };
        self.send_if(device_id, feature::CHAT_PATCH, ToPhone::ChatPage { agent_id, req_id, epoch, entries, older, error })
    }

    /// Contesta [`PhoneRequest::FetchPath`] ([`feature::CHAT_FILES`]). `found` es el archivo que
    /// quien hospeda ya revisó (alcance, bloqueados) o por qué no. Con un
    /// archivo, sale [`ToPhone::FetchResult`] y después el contenido por su corriente con
    /// `req_id` de id, y al terminar avisa [`PhoneRequest::FileFetched`] (con `path` como
    /// `rel_path`). Hay que llamarla dentro del runtime de tokio de este [`Desktop`].
    pub fn answer_fetch_path(&self, device_id: &str, agent_id: String, req_id: String, path: String, found: std::result::Result<FetchedPath, String>) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        if !self.shared.enabled(feature::CHAT_FILES) {
            return false;
        }
        let file = match found {
            Ok(file) if self.shared.both(&to, feature::FILES) => file,
            Ok(_) => return self.send_fetch_failure(to, req_id, "El celular no recibe archivos."),
            Err(reason) => return self.send_fetch_failure(to, req_id, &reason),
        };
        let Some(conn) = self.shared.live.lock_or_recover().get(&to).cloned() else {
            return false;
        };
        let name = file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mime = crate::project::mime_for(&name).to_string();
        let result = ToPhone::FetchResult { req_id: req_id.clone(), ok: true, reason: None, size: file.size, name: name.clone(), mime: mime.clone() };
        if !self.shared.post(Some(to), result) {
            return false;
        }
        let events = self.shared.events.clone();
        let answers = self.shared.both(&to, feature::FILE_OFFER).then(|| self.shared.file_answers.clone());
        let resume = self.shared.both(&to, feature::FILE_RESUME);
        tokio::spawn(async move {
            let meta = serde_json::json!({ "agentId": agent_id, "path": path }).to_string();
            let header = FileHeader { id: req_id, name, mime, size: file.size, kind: FileKind::File, meta: Some(meta), offer: false, key: None };
            let sent = send_to_phone(&conn, header, &file.path, answers, resume).await;
            let error = sent.err().map(|e| format!("{e:#}"));
            let request = PhoneRequest::FileFetched { agent_id, rel_path: path, size: file.size, error };
            let _ = events.send(DesktopEvent::Phone { device_id: to.to_string(), request });
        });
        true
    }

    fn send_fetch_failure(&self, to: EndpointId, req_id: String, reason: &str) -> bool {
        let msg = ToPhone::FetchResult { req_id, ok: false, reason: Some(reason.to_string()), size: 0, name: String::new(), mime: String::new() };
        self.shared.post(Some(to), msg)
    }

    /// Contesta [`PhoneRequest::RunAction`] ([`feature::ACTIONS`]). Si el resultado
    /// supera [`MAX_ACTION_RESULT_BYTES`], avisa `too_large` en vez de cortar la sesión.
    pub fn send_action_result(
        &self,
        device_id: &str,
        req_id: String,
        ok: bool,
        result: Option<String>,
        code: Option<String>,
        message: Option<String>,
    ) -> bool {
        let msg = match (ok, result) {
            (true, Some(r)) if r.len() > MAX_ACTION_RESULT_BYTES => ToPhone::ActionResult {
                req_id,
                ok: false,
                result: None,
                code: Some("too_large".to_string()),
                message: Some("El resultado es demasiado grande para mandarlo al celular.".to_string()),
            },
            (ok, result) => ToPhone::ActionResult { req_id, ok, result, code, message },
        };
        self.send_if(device_id, feature::ACTIONS, msg)
    }

    /// Contesta [`PhoneRequest::ListChanges`]. `root` es la carpeta del proyecto del
    /// agente: desde ahora ese celular puede pedir esos archivos (salvo los bloqueados
    /// y los borrados) con [`ToDesktop::FetchFile`], y nada más de ese agente. Lo que
    /// después traiga una búsqueda ([`ToDesktop::SearchFiles`]) se suma a lo ofrecido.
    pub fn send_changes(&self, device_id: &str, agent_id: String, root: &Path, branch: Option<String>, mut files: Vec<ChangedFile>) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        files.truncate(MAX_CHANGED_FILES);
        for file in &mut files {
            file.blocked |= crate::project::is_blocked(&file.rel_path);
        }
        let paths = files
            .iter()
            .filter(|f| !f.blocked && f.status != "D")
            .filter_map(|f| crate::project::clean_parts(&f.rel_path).map(|p| p.join("/")))
            .collect();
        self.shared.offered.lock_or_recover().insert((to, agent_id.clone()), Offered { root: root.to_path_buf(), paths });
        let root_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.send_if(device_id, feature::PROJECTS, ToPhone::Changes { agent_id, root_name, branch, files })
    }

    /// Avisa a los celulares que bajan archivos de proyecto ([`feature::PROJECT_FILES`])
    /// que un turno dejó un artefacto, y se lo deja pedir. Devuelve a cuántos salió.
    pub fn artifact_ready(&self, agent_id: &str, root: &Path, rel_path: &str, size: u64) -> usize {
        let Some(parts) = crate::project::clean_parts(rel_path) else {
            return 0;
        };
        if crate::project::is_blocked(rel_path) || !self.shared.enabled(feature::PROJECT_FILES) {
            return 0;
        }
        let rel = parts.join("/");
        let phones: Vec<EndpointId> = self
            .shared
            .phone_features
            .lock_or_recover()
            .iter()
            .filter(|(_, fs)| fs.iter().any(|f| f == feature::PROJECT_FILES))
            .map(|(id, _)| *id)
            .collect();
        let mut sent = 0;
        for phone in phones {
            {
                let mut offered = self.shared.offered.lock_or_recover();
                let list = offered.entry((phone, agent_id.to_string())).or_default();
                if list.root != root {
                    *list = Offered { root: root.to_path_buf(), paths: HashSet::new() };
                }
                list.paths.insert(rel.clone());
            }
            let msg = ToPhone::ArtifactReady { agent_id: agent_id.to_string(), rel_path: rel.clone(), size, mime: crate::project::mime_for(&rel).to_string() };
            if self.shared.post(Some(phone), msg) {
                sent += 1;
            }
        }
        sent
    }

    /// Manda un archivo al celular por su propia corriente. Termina cuando el
    /// celular lo tiene entero.
    ///
    /// Con [`feature::FILE_OFFER`] en los dos lados, primero se ofrece: el celular
    /// decide con el nombre y el tamaño (su usuario, si no lo había pedido) y recién
    /// entonces viaja el contenido. Si no lo acepta, pesa demasiado o nadie contesta,
    /// el error lleva un [`crate::files::SendRefused`]
    /// (`error.downcast_ref::<SendRefused>()`) y no se mandó nada.
    pub async fn send_file(&self, device_id: &str, path: &Path, mime: String, kind: FileKind, meta: Option<String>) -> Result<()> {
        let to: EndpointId = device_id.parse().context("id de equipo inválido")?;
        if !self.shared.both(&to, feature::FILES) {
            bail!("el celular no recibe archivos");
        }
        let conn = self.shared.live.lock_or_recover().get(&to).cloned().context("el celular no está conectado")?;
        let size = tokio::fs::metadata(path).await?.len();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let header = FileHeader { id: new_token(), name, mime, size, kind, meta, offer: false, key: None };
        let answers = self.shared.both(&to, feature::FILE_OFFER).then(|| self.shared.file_answers.clone());
        send_to_phone(&conn, header, path, answers, self.shared.both(&to, feature::FILE_RESUME)).await
    }

    /// Tope de un archivo que manda el celular, en bytes (nunca más que
    /// [`crate::MAX_FILE_BYTES`]). Se revisa con el encabezado, antes de escribir nada.
    pub fn set_file_limit(&self, bytes: u64) {
        self.shared.file_limit.store(bytes.min(crate::proto::MAX_FILE_BYTES), Ordering::Relaxed);
    }

    /// Abre una ventana de pareo nueva (la anterior deja de valer) y devuelve
    /// el texto del QR. Espera unos segundos a tener relay para que el ticket
    /// sirva también fuera de la LAN.
    pub async fn pairing_ticket(&self) -> String {
        let _ = tokio::time::timeout(Duration::from_secs(5), self.endpoint.online()).await;
        let token = new_token();
        *self.shared.pairing.lock_or_recover() = Some((token.clone(), Instant::now() + PAIRING_TTL));
        PairingTicket {
            addr: self.endpoint.addr(),
            token,
            desktop_name: self.shared.name.clone(),
        }
        .encode()
    }

    /// Cierra la ventana de pareo sin esperar a que venza.
    pub fn cancel_pairing(&self) {
        *self.shared.pairing.lock_or_recover() = None;
    }

    /// Quién muestra el video que manda un celular ([`crate::video`]): recibe cada
    /// pedido y decide. Sin quién, se rechaza.
    pub fn on_video(&self, handler: impl Fn(crate::video::VideoLink) -> std::result::Result<(), String> + Send + Sync + 'static) {
        *self.shared.video.lock_or_recover() = Some(Arc::new(handler));
    }

    /// Quién muestra la cámara de un celular ([`crate::video::VideoLink`] con
    /// `hello.source == Camera`): recibe cada pedido y decide. Distinto de
    /// [`Desktop::on_video`] (la pantalla) y exige [`feature::CAMERA`] prendida.
    /// Sin quién, se rechaza.
    pub fn on_camera(&self, handler: impl Fn(crate::video::VideoLink) -> std::result::Result<(), String> + Send + Sync + 'static) {
        *self.shared.camera.lock_or_recover() = Some(Arc::new(handler));
    }

    /// Quién recibe el audio del micrófono de un celular ([`crate::audio`]): recibe
    /// cada pedido y decide. Exige [`feature::MIC`] prendida y equipo de confianza.
    /// Un audio por equipo: uno nuevo reemplaza al anterior. Sin quién, se rechaza.
    pub fn on_audio(&self, handler: impl Fn(crate::audio::AudioLink) -> std::result::Result<(), String> + Send + Sync + 'static) {
        *self.shared.audio.lock_or_recover() = Some(Arc::new(handler));
    }

    /// Quién comparte la pantalla del PC con un celular que la pide ([`crate::video`]):
    /// recibe cada pedido y entrega los cuadros. Sin quién, se rechaza.
    pub fn on_screen_request(
        &self,
        handler: impl Fn(crate::video::ScreenRequest) -> std::result::Result<crate::video::ScreenSource, String> + Send + Sync + 'static,
    ) {
        *self.shared.screen.lock_or_recover() = Some(Arc::new(handler));
    }

    /// Acepta o rechaza un [`DesktopEvent::PairRequested`]. `false` si ese
    /// pedido ya no existe (venció o el celular se fue).
    pub fn approve_pairing(&self, device_id: &str, accept: bool) -> bool {
        let Ok(id) = device_id.parse::<EndpointId>() else {
            return false;
        };
        match self.shared.approvals.lock_or_recover().remove(&id) {
            Some(tx) => tx.send(accept).is_ok(),
            None => false,
        }
    }

    /// Foto completa de los agentes. Les llega a todos los celulares conectados.
    pub fn publish(&self, agents: Vec<AgentCard>) {
        self.shared.agents.send_replace(agents);
    }

    /// Medios y grabación. Solo sale si cambió.
    pub fn publish_pc(&self, pc: PcState) {
        self.shared.pc.send_if_modified(|current| {
            if *current == pc {
                return false;
            }
            *current = pc;
            true
        });
    }

    /// Contesta un [`DesktopEvent::FetchImage`]. `data` en `None`: ya no existe.
    pub fn send_image(&self, device_id: &str, id: String, mime: String, data: Option<Vec<u8>>) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        let data = data.filter(|d| d.len() <= crate::proto::MAX_IMAGE_BYTES);
        self.shared.post(Some(to), ToPhone::Image { id, mime, data })
    }

    /// Pide a un celular las imágenes de su historial que el PC no tiene.
    pub fn request_clip_images(&self, device_id: &str, ids: Vec<String>) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        !ids.is_empty() && self.shared.post(Some(to), ToPhone::ClipNeed { ids })
    }

    /// Avisa a todos los celulares conectados que se borraron ítems en el PC.
    pub fn clips_deleted(&self, ids: Vec<String>) -> bool {
        !ids.is_empty() && self.shared.post(None, ToPhone::ClipDeleted { ids })
    }

    /// Controla la música de un celular (play/pausa, siguiente, anterior).
    pub fn phone_media_command(&self, device_id: &str, command: PcCommand) -> bool {
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        self.shared.post(Some(to), ToPhone::MediaCommand { command })
    }

    /// El historial del portapapeles para el celular. Solo sale si cambió.
    /// Lo que pasa del tope se omite (no se manda cortado).
    pub fn publish_clip_history(&self, items: Vec<ClipItem>) {
        use crate::proto::ClipKind;
        let items: Vec<ClipItem> = items
            .into_iter()
            .filter(|i| match i.kind {
                ClipKind::Text => !i.text.is_empty() && i.text.len() <= crate::proto::MAX_HISTORY_ITEM_BYTES,
                ClipKind::Image => i.thumb.as_ref().is_some_and(|t| t.len() <= crate::proto::MAX_THUMB_BYTES),
            })
            .take(crate::proto::MAX_HISTORY_ITEMS)
            .collect();
        self.shared.history.send_if_modified(|current| {
            if *current == items {
                return false;
            }
            *current = items;
            true
        });
    }

    /// Manda un texto copiado en el PC a los celulares conectados. `false` si
    /// es demasiado largo o no hay nadie conectado.
    pub fn send_clip(&self, text: String, copied_at_ms: i64) -> bool {
        if text.is_empty() || text.len() > MAX_CLIP_BYTES {
            return false;
        }
        let item = ClipItem {
            id: new_token(),
            text,
            source_name: self.shared.name.clone(),
            copied_at_ms,
            pinned: false,
            kind: Default::default(),
            thumb: None,
            width: 0,
            height: 0,
        };
        self.shared.clips.send(Outgoing { item, from: None }).is_ok()
    }

    /// Manda un texto copiado en el PC a un celular en particular, para que
    /// quede en su portapapeles. Es el mismo mensaje que [`Desktop::send_clip`]
    /// pero dirigido a un solo equipo (por su cola), sin función
    /// que lo frene: un celular viejo lo entiende igual. `false` si el texto
    /// es vacío o demasiado largo, el id no vale o el mensaje no salió.
    pub fn send_clip_to(&self, device_id: &str, text: String, copied_at_ms: i64) -> bool {
        if text.is_empty() || text.len() > MAX_CLIP_BYTES {
            return false;
        }
        let Ok(to) = device_id.parse::<EndpointId>() else {
            return false;
        };
        let item = ClipItem {
            id: new_token(),
            text,
            source_name: self.shared.name.clone(),
            copied_at_ms,
            pinned: false,
            kind: Default::default(),
            thumb: None,
            width: 0,
            height: 0,
        };
        self.shared.post(Some(to), ToPhone::Clip { item })
    }

    /// Deja de aceptar a un equipo y corta su conexión si está abierta.
    pub fn revoke(&self, device_id: &str) -> Result<()> {
        let id: EndpointId = device_id.parse().context("id de equipo inválido")?;
        self.shared.trusted.lock_or_recover().remove(&id);
        let live = self.shared.live.lock_or_recover().remove(&id);
        self.shared.phone_features.lock_or_recover().remove(&id);
        self.shared.cursors.lock_or_recover().remove(&id);
        self.shared.outboxes.lock_or_recover().remove(&id);
        self.shared.departed.lock_or_recover().remove(&id);
        self.shared.offered.lock_or_recover().retain(|(d, _), _| *d != id);
        // Revocar corta también la cámara y el audio en curso de ese equipo.
        let camera = self.shared.cameras.lock_or_recover().remove(&device_id.to_string());
        if let Some(tx) = camera.and_then(|(_, tx)| tx.upgrade()) {
            let _ = tx.send(crate::video::VideoControl::Stop);
        }
        // Y la pantalla de este PC, que va por su propia conexión.
        self.shared.cut_screens(Some(id), CLOSE_REVOKED, b"revoked");
        if let Some((_, conn)) = self.shared.audios.lock_or_recover().remove(&id) {
            conn.close(CLOSE_REVOKED.into(), b"revoked");
        }
        if let Some(conn) = live {
            conn.close(CLOSE_REVOKED.into(), b"revoked");
            // La sesión ya no es la vigente y no lo avisaría: quien hospeda
            // lo seguiría viendo conectado (y mirando su agente en vivo).
            self.shared.emit(DesktopEvent::Disconnected { device_id: device_id.to_string() });
        }
        Ok(())
    }

    pub async fn shutdown(self) {
        self.close().await;
    }

    /// Corta todo avisando: el celular ve «el PC cerró la conexión» al
    /// instante, en vez de esperar a que la conexión venza sola.
    pub async fn close(&self) {
        self.accept_task.abort();
        self.endpoint.close().await;
    }
}

/// `handler`, anotando antes la conexión para poder cortarla. Se vuelve a mirar el permiso
/// ya anotada: si lo quitaron entre medio, o la corta quien lo quitó o se rechaza aquí.
fn cuttable_screen(shared: Arc<Shared>, conn: Connection, token: u64, handler: Arc<crate::video::ScreenHandler>) -> Arc<crate::video::ScreenHandler> {
    let device = conn.remote_id();
    Arc::new(move |request| {
        shared.screens.lock_or_recover().insert(token, (device, conn.clone()));
        if !shared.is_trusted(&device) || !shared.enabled(feature::SCREEN_OUT) {
            return Err("Compartir la pantalla del PC está apagado en Ajustes de Atic.".into());
        }
        handler(request)
    })
}

async fn accept_loop(endpoint: Endpoint, shared: Arc<Shared>) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            debug!("demasiadas conexiones; se rechaza una");
            incoming.refuse();
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let conn = match incoming.accept() {
                Ok(accepting) => match accepting.await {
                    Ok(conn) => conn,
                    Err(e) => return debug!("conexión fallida: {e:#}"),
                },
                Err(e) => return debug!("conexión rechazada: {e:#}"),
            };
            let device = conn.remote_id();
            let allowed = |f: &str, off: &str| {
                if !shared.is_trusted(&device) {
                    Err("Este celular no está pareado.".to_string())
                } else if !shared.enabled(f) {
                    Err(off.to_string())
                } else {
                    Ok(())
                }
            };
            let not_ready = || "Atic no está listo para el video ahora.".to_string();
            // El audio va por su propia conexión (`atic/audio/1`), de confianza y
            // con `mic` prendido. Un audio por equipo: el nuevo reemplaza al anterior.
            if crate::audio::is_audio_alpn(conn.alpn()) {
                let token = shared.tokens.fetch_add(1, Ordering::Relaxed);
                {
                    let mut audios = shared.audios.lock_or_recover();
                    if let Some((_, old)) = audios.insert(device, (token, conn.clone())) {
                        old.close(0u32.into(), b"replaced");
                    }
                }
                let handler = shared.audio.lock_or_recover().clone();
                let decided = allowed(feature::MIC, "El micrófono del celular está apagado en Ajustes de Atic.")
                    .and_then(|()| handler.ok_or_else(not_ready));
                if let Err(e) = crate::audio::serve_audio(conn, decided).await {
                    debug!("audio de {device} terminó: {e:#}");
                }
                let mut audios = shared.audios.lock_or_recover();
                if audios.get(&device).is_some_and(|(t, _)| *t == token) {
                    audios.remove(&device);
                }
                return;
            }
            // El video va por su propia conexión (`atic/video/1` o `/2`).
            if crate::video::is_video_alpn(conn.alpn()) {
                let show = shared.video.lock_or_recover().clone();
                let share = shared.screen.lock_or_recover().clone();
                let camera = shared.camera.lock_or_recover().clone();
                // El celular que dibuja el puntero aparte lo quiere fuera de los cuadros.
                let token = shared.tokens.fetch_add(1, Ordering::Relaxed);
                let watched = (shared.clone(), conn.clone());
                let draw_cursor = !shared.phone_features.lock_or_recover().get(&device).is_some_and(|fs| fs.iter().any(|f| f == feature::SCREEN_CURSOR));
                let video = crate::video::DesktopVideo {
                    show: allowed(feature::SCREEN, "La pantalla del celular está apagada en Ajustes de Atic.").and_then(|()| show.ok_or_else(not_ready)),
                    camera: allowed(feature::CAMERA, "La cámara del celular está apagada en Ajustes de Atic.")
                        .and_then(|()| camera.ok_or_else(not_ready)),
                    camera_cut: shared.cameras.clone(),
                    camera_on: {
                        let shared = shared.clone();
                        Arc::new(move || shared.is_trusted(&device) && shared.enabled(feature::CAMERA))
                    },
                    camera_token: shared.tokens.fetch_add(1, Ordering::Relaxed),
                    share: allowed(feature::SCREEN_OUT, "Compartir la pantalla del PC está apagado en Ajustes de Atic.")
                        .and_then(|()| share.ok_or_else(not_ready))
                        .map(move |handler| cuttable_screen(watched.0, watched.1, token, handler)),
                    draw_cursor,
                };
                if let Err(e) = crate::video::serve_desktop(conn, video).await {
                    debug!("video de {device} terminó: {e:#}");
                }
                shared.screens.lock_or_recover().remove(&token);
                return;
            }
            if let Err(e) = serve(conn, shared.clone()).await {
                debug!("sesión con {device} terminó: {e:#}");
            }
        });
    }
}

async fn serve(conn: Connection, shared: Arc<Shared>) -> Result<()> {
    let device = conn.remote_id();
    let (mut send, mut recv) = tokio::time::timeout(HELLO_TIMEOUT, conn.accept_bi())
        .await
        .context("no saludó a tiempo")??;
    let first: ToDesktop = tokio::time::timeout(HELLO_TIMEOUT, read_frame_max(&mut recv, MAX_GREETING))
        .await
        .context("no saludó a tiempo")??
        .context("cerró sin saludar")?;

    let (device_name, phone_features, install_id) = match first {
        // Si la conexión se cortó justo después de aceptar, el celular vuelve con
        // el ticket ya gastado: ya es de confianza, así que entra como un saludo.
        ToDesktop::Pair { device_name, features, install_id, .. } if shared.is_trusted(&device) => (device_name, features, install_id),
        ToDesktop::Pair { token, device_name, features, install_id } => {
            if !shared.take_pairing(&token) {
                let reason = "El código de vinculación venció o ya se usó.";
                return reject(&conn, &mut send, reason).await;
            }
            write_frame(&mut send, &ToPhone::AwaitingApproval).await?;
            if !await_approval(&shared, device, &device_name, install_id.clone()).await {
                let reason = "El PC no aceptó la vinculación.";
                return reject(&conn, &mut send, reason).await;
            }
            shared.trusted.lock_or_recover().insert(device);
            shared.emit(DesktopEvent::Paired {
                device_id: device.to_string(),
                device_name: device_name.clone(),
                install_id: install_id.clone(),
            });
            (device_name, features, install_id)
        }
        ToDesktop::Hello { device_name, features, install_id } => {
            if !shared.is_trusted(&device) {
                let reason = "Este celular no está vinculado con el PC.";
                return reject(&conn, &mut send, reason).await;
            }
            (device_name, features, install_id)
        }
        other => bail!("primer mensaje inesperado: {other:?}"),
    };

    let features = shared.features.lock_or_recover().clone();
    write_frame(&mut send, &ToPhone::Welcome { desktop_name: shared.name.clone(), features }).await?;
    shared.phone_features.lock_or_recover().insert(device, phone_features.clone());
    forget_old_offers(&mut shared.departed.lock_or_recover(), &mut shared.offered.lock_or_recover(), Instant::now());
    shared.departed.lock_or_recover().remove(&device);
    // Una conexión nueva del mismo equipo reemplaza a la anterior.
    if let Some(old) = shared.live.lock_or_recover().insert(device, conn.clone()) {
        old.close(0u32.into(), b"replaced");
    }
    // La cola va antes de avisar: lo que quien hospeda mande apenas sabe que entró
    // ya tiene dónde esperar.
    let (queue, queued) = mpsc::channel(OUTBOX);
    shared.outboxes.lock_or_recover().insert(device, Outbox { tx: queue, conn: conn.clone() });
    shared.emit(DesktopEvent::Connected {
        device_id: device.to_string(),
        device_name,
        features: phone_features,
        install_id,
    });
    let result = session(&mut send, recv, &conn, device, queued, shared.clone()).await;
    // Los archivos a medias tienen su propio asidero a la conexión: cerrarla los
    // corta ya y sueltan su parcial para retomarlo al volver.
    conn.close(0u32.into(), b"ended");
    {
        let mut outboxes = shared.outboxes.lock_or_recover();
        if outboxes.get(&device).is_some_and(|o| o.conn.stable_id() == conn.stable_id()) {
            outboxes.remove(&device);
        }
    }
    // Si otra conexión del mismo equipo la reemplazó, el celular sigue
    // conectado: avisar que se fue lo sacaba de la lista de quien hospeda.
    let current = {
        let mut live = shared.live.lock_or_recover();
        let current = live.get(&device).is_some_and(|c| c.stable_id() == conn.stable_id());
        if current {
            live.remove(&device);
            shared.phone_features.lock_or_recover().remove(&device);
            shared.cursors.lock_or_recover().remove(&device);
            // Lo ofrecido queda un rato ([`OFFERED_TTL`]): es lo mismo que ya podía
            // ver ese equipo, y con eso sigue una bajada cortada al volver.
            shared.departed.lock_or_recover().insert(device, Instant::now());
        }
        current
    };
    if current {
        shared.emit(DesktopEvent::Disconnected { device_id: device.to_string() });
    }
    result
}

/// La dirección, si es de un solo aparato (ver [`Desktop::phone_addrs`]).
fn own_addr(ip: IpAddr) -> Option<IpAddr> {
    let ip = ip.to_canonical();
    let own = match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified(),
    };
    own.then_some(ip)
}

/// Bota lo ofrecido a los celulares que se fueron hace más de [`OFFERED_TTL`].
fn forget_old_offers(departed: &mut HashMap<EndpointId, Instant>, offered: &mut HashMap<(EndpointId, String), Offered>, now: Instant) {
    departed.retain(|device, left| {
        let recent = now.saturating_duration_since(*left) <= OFFERED_TTL;
        if !recent {
            offered.retain(|(d, _), _| d != device);
        }
        recent
    });
}

/// Manda un archivo a un celular; con `answers` (los dos lados tienen
/// [`feature::FILE_OFFER`]), ofreciéndolo primero, y con `resume`
/// ([`feature::FILE_RESUME`]), siguiendo desde donde quedó.
async fn send_to_phone(conn: &Connection, header: FileHeader, path: &Path, answers: Option<crate::files::Answers>, resume: bool) -> Result<()> {
    match answers {
        Some(answers) => crate::files::send_offered(conn, header, path, &answers, resume, crate::files::Cancel::never(), |_, _| {}).await,
        None => crate::files::send(conn, header, path, |_, _| {}).await,
    }
}

/// Lo que se decide de un archivo del celular antes de leer su contenido.
struct Incoming {
    conn: Connection,
    /// Los dos lados tienen [`feature::FILE_OFFER`].
    offers: bool,
    /// Y además [`feature::FILE_RESUME`].
    resume: bool,
    /// Tope de un archivo, en bytes.
    limit: u64,
}

/// Recibe un archivo del celular en `dir`. Uno ofrecido ([`FileHeader::offer`]) se
/// contesta con `answer` antes de leer su contenido: se acepta salvo que pase el tope
/// o no quepa en el disco. Preguntarle a quien está en el PC queda para quien hospeda;
/// acá se decide solo por el tamaño.
async fn receive_from_phone(mut stream: RecvStream, dir: &Path, how: Incoming, answer: impl Fn(ToPhone)) -> Result<(FileHeader, PathBuf)> {
    let header = crate::files::read_header(&mut stream).await?;
    let offered = header.offer && how.offers;
    let resume = offered && how.resume;
    if offered && (header.id.is_empty() || header.id.len() > MAX_FILE_ID) {
        crate::files::refuse(&mut stream, false);
        bail!("archivo ofrecido con un id fuera de tope");
    }
    let answer = |accept: bool, too_large: bool, offset: u64| {
        if offered {
            answer(ToPhone::FileAnswer { id: header.id.clone(), accept, too_large, offset });
        }
    };
    if let Err(e) = tokio::fs::create_dir_all(dir).await {
        answer(false, false, 0);
        crate::files::refuse(&mut stream, false);
        return Err(e.into());
    }
    crate::files::clean_partials(dir);
    if header.size > how.limit || !crate::files::fits(dir, &header, resume) {
        answer(false, true, 0);
        crate::files::refuse(&mut stream, true);
        bail!("el archivo no cabe");
    }
    let conn = how.conn;
    let partial = crate::files::Partial::open(dir, &header, resume, move || conn.close_reason().is_some()).await;
    answer(true, false, partial.offset);
    let path = crate::files::receive_body(stream, &header, dir, partial, crate::files::Cancel::never(), |_, _| {})
        .await
        .map_err(|cut| cut.error)?;
    Ok((header, path))
}

/// Tope del id de un archivo ofrecido: vuelve en la respuesta.
const MAX_FILE_ID: usize = 128;

/// Si un puntero nuevo puede salir: el anterior para ese celular trae cuándo
/// salió y si era visible. Menos de [`CURSOR_MIN_INTERVAL`] después se descarta,
/// salvo un cambio de `visible`, que sale al tiro.
fn cursor_fresh(last: Option<(Instant, bool)>, now: Instant, visible: bool) -> bool {
    match last {
        None => true,
        Some((at, was_visible)) => visible != was_visible || now.duration_since(at) >= CURSOR_MIN_INTERVAL,
    }
}

/// Recorta la salida de un agente para que quepa en un mensaje: cada línea a
/// [`MAX_OUTPUT_LINE`] y, si el lote pasa [`MAX_OUTPUT_BYTES`], quedan las últimas.
fn cap_output(lines: Vec<String>) -> Vec<String> {
    let mut lines: Vec<String> = lines
        .into_iter()
        .map(|mut l| {
            if l.len() > MAX_OUTPUT_LINE {
                let mut end = MAX_OUTPUT_LINE;
                while !l.is_char_boundary(end) {
                    end -= 1;
                }
                l.truncate(end);
                l.push('…');
            }
            l
        })
        .collect();
    let mut total = 0;
    let keep = lines.iter().rev().take_while(|l| {
        total += l.len() + 8;
        total <= MAX_OUTPUT_BYTES
    }).count();
    lines.drain(..lines.len() - keep);
    lines
}

/// Lo que entra en un [`ToPhone::AgentEntries`]: cada texto hasta
/// `MAX_ENTRY_TEXT`; de las más nuevas a las viejas, hasta `MAX_OUTPUT_BYTES` de
/// texto e imágenes hasta `MAX_ENTRY_IMAGES` (base64 incluido cabe en el frame).
fn cap_entries(entries: Vec<crate::AgentEntry>) -> Vec<crate::AgentEntry> {
    let (mut text, mut images) = (0, 0);
    let mut kept: Vec<crate::AgentEntry> = Vec::new();
    for mut entry in entries.into_iter().rev() {
        if entry.text.len() > MAX_ENTRY_TEXT {
            let mut end = MAX_ENTRY_TEXT;
            while !entry.text.is_char_boundary(end) {
                end -= 1;
            }
            entry.text.truncate(end);
            entry.text.push('…');
        }
        let tool = entry.tool.as_ref().map_or(0, |t| {
            t.verb.len() + t.target.len() + t.id.len() + t.detail.as_ref().map_or(0, String::len) + t.diff.as_ref().map_or(0, String::len) + 64
        });
        text += entry.text.len() + tool + 16;
        if text > MAX_OUTPUT_BYTES {
            break;
        }
        entry.images.retain(|image| {
            images += image.data.len();
            images <= MAX_ENTRY_IMAGES
        });
        kept.push(entry);
    }
    kept.reverse();
    kept
}

/// Las herramientas con detalle, a su tope, a un celular que las entiende; a uno
/// viejo, sin ellas y sin las entradas que solo traen un resultado.
/// Los avisos y errores del agente ([`crate::EntryKind::Notice`], [`crate::EntryKind::Error`])
/// solo a un celular que los entiende ([`feature::ENTRY_NOTICES`]): uno viejo no conoce
/// el tipo, falla al leer la entrada y corta la sesión.
fn notices_for(entries: Vec<crate::AgentEntry>, notices: bool) -> Vec<crate::AgentEntry> {
    if notices {
        return entries;
    }
    entries.into_iter().filter(|e| !matches!(e.kind, crate::EntryKind::Notice | crate::EntryKind::Error)).collect()
}

fn tools_for(entries: Vec<crate::AgentEntry>, tools: bool) -> Vec<crate::AgentEntry> {
    entries
        .into_iter()
        .filter(|e| tools || e.tool.is_none() || !e.text.is_empty())
        .map(|mut e| {
            match (&mut e.tool, tools) {
                (Some(tool), true) => tool.cap(),
                (_, false) => e.tool = None,
                _ => {}
            }
            e
        })
        .collect()
}

/// Las partes con clave que caben en un mensaje: si no caben todas quedan las últimas,
/// y siempre al menos una (una página vacía con `older` se pediría sin fin). Lo que no
/// entra se pide por páginas, así que no se le quitan imágenes a las que sí van.
fn cap_keyed(entries: Vec<crate::KeyedEntry>) -> Vec<crate::KeyedEntry> {
    let (mut json, mut images) = (0, 0);
    let mut kept: Vec<crate::KeyedEntry> = Vec::new();
    for mut keyed in entries.into_iter().rev() {
        let text = &mut keyed.entry.text;
        if text.len() > MAX_KEYED_TEXT {
            let mut end = MAX_KEYED_TEXT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push('…');
        }
        if let Some(tool) = &mut keyed.entry.tool {
            tool.cap();
        }
        // Se mide ya en JSON: un texto lleno de caracteres de control pesa seis veces
        // más al mandarlo, y un mensaje pasado de tope corta la sesión.
        let pictures = std::mem::take(&mut keyed.entry.images);
        let size = serde_json::to_vec(&keyed).map_or(0, |json| json.len());
        keyed.entry.images = pictures;
        let weight: usize = keyed.entry.images.iter().map(|i| i.data.len()).sum();
        if !kept.is_empty() && (json + size > MAX_KEYED_JSON || images + weight > MAX_ENTRY_IMAGES) {
            break;
        }
        // Una sola con más imágenes que las que caben: van las que quepan.
        keyed.entry.images.retain(|image| {
            let fits = images + image.data.len() <= MAX_ENTRY_IMAGES;
            if fits {
                images += image.data.len();
            }
            fits
        });
        json += size;
        kept.push(keyed);
    }
    kept.reverse();
    kept
}

/// Un parche dentro de los topes de un mensaje. Con `reset`, lo más viejo que no cabe se
/// quita y queda `older` (se pide por páginas); sin él, `None` si no cabe entero: perder una
/// parte en silencio dejaría la conversación con un hueco.
fn fit_patch(mut patch: crate::ChatPatch) -> Option<crate::ChatPatch> {
    let total = patch.entries.len();
    patch.entries = cap_keyed(patch.entries);
    if patch.entries.len() < total {
        if !patch.reset {
            return None;
        }
        patch.older = true;
    }
    // Con lo que crece, lo borrado y la cola, el mensaje entero tiene que caber.
    let size = serde_json::to_vec(&patch).map_or(usize::MAX, |json| json.len());
    (size <= MAX_PATCH_JSON).then_some(patch)
}

/// Tope del texto de una parte con clave. Más alto que en [`cap_entries`]: lo que se corta
/// sigue creciendo por trozos y quedaría con un hueco al medio.
const MAX_KEYED_TEXT: usize = 256 * 1024;
/// Lo que pesan juntas, ya en JSON y sin las imágenes, las partes de un mensaje.
const MAX_KEYED_JSON: usize = MAX_OUTPUT_BYTES;
/// Tope de un parche entero en JSON: queda holgura bajo el tope de un mensaje (8 MB).
const MAX_PATCH_JSON: usize = 15 << 19;

const MAX_ENTRY_TEXT: usize = 32 * 1024;
const MAX_ENTRY_IMAGES: usize = 4 << 20;

/// Pide la aprobación de quien hospeda y espera la respuesta (o el plazo).
async fn await_approval(shared: &Shared, device: EndpointId, device_name: &str, install_id: Option<String>) -> bool {
    let (tx, rx) = oneshot::channel();
    shared.approvals.lock_or_recover().insert(device, tx);
    shared.emit(DesktopEvent::PairRequested {
        device_id: device.to_string(),
        device_name: device_name.to_string(),
        install_id,
    });
    let accepted = matches!(tokio::time::timeout(APPROVAL_TIMEOUT, rx).await, Ok(Ok(true)));
    shared.approvals.lock_or_recover().remove(&device);
    accepted
}

/// Avisa el motivo y espera a que el otro lado cierre: si la conexión se
/// suelta enseguida, QUIC la corta antes de entregar el mensaje y el celular
/// lo vería como un corte de red (y reintentaría).
async fn reject(conn: &Connection, send: &mut SendStream, reason: &str) -> Result<()> {
    // Sin esto no hay cómo saber después por qué un celular dejó de conectarse.
    tracing::warn!(equipo = %conn.remote_id(), "celular rechazado: {reason}");
    write_frame(send, &ToPhone::Rejected { reason: reason.to_string() }).await?;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
    Ok(())
}

async fn session(
    send: &mut SendStream,
    recv: RecvStream,
    conn: &Connection,
    device: EndpointId,
    mut queued: mpsc::Receiver<ToPhone>,
    shared: Arc<Shared>,
) -> Result<()> {
    let (mut incoming, _reader) = crate::proto::spawn_reader::<_, ToDesktop>(recv);
    let mut agents = shared.agents.subscribe();
    let mut clips = shared.clips.subscribe();
    let mut pc = shared.pc.subscribe();
    let mut history = shared.history.subscribe();
    let mut cursor_feed = shared.cursor_feed.subscribe();
    // Se escribe aparte de lo que se lee: mientras sale algo grande (la respuesta de
    // una operación, una página) lo que manda el celular se sigue atendiendo.
    let writing = async {
        let first = agents.borrow_and_update().clone();
        write_frame(send, &ToPhone::Agents { agents: first }).await?;
        let first_pc = pc.borrow_and_update().clone();
        write_frame(send, &ToPhone::Pc { pc: first_pc }).await?;
        let first_history = history.borrow_and_update().clone();
        write_frame(send, &ToPhone::ClipHistory { items: first_history }).await?;
        loop {
            tokio::select! {
                changed = agents.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let snapshot = agents.borrow_and_update().clone();
                    write_frame(send, &ToPhone::Agents { agents: snapshot }).await?;
                }
                changed = pc.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let state = pc.borrow_and_update().clone();
                    write_frame(send, &ToPhone::Pc { pc: state }).await?;
                }
                changed = history.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    let items = history.borrow_and_update().clone();
                    write_frame(send, &ToPhone::ClipHistory { items }).await?;
                }
                // Si la cola se cierra (revocado o reemplazado), quien lo hizo cierra
                // además la conexión, con su motivo: aquí no hay que adelantarse.
                Some(msg) = queued.recv() => {
                    // La entrada compartida sale solo con `screen_control` en los
                    // dos lados; la del cursor cruzado, solo con `cursor_in` en
                    // los dos. Ninguna debilita a la otra.
                    let allowed = match &msg {
                        ToPhone::Input { .. } => shared.both(&device, feature::SCREEN_CONTROL) || shared.both(&device, feature::CURSOR_IN),
                        ToPhone::CursorIn { .. } => shared.both(&device, feature::CURSOR_IN),
                        _ => true,
                    };
                    if allowed {
                        write_frame(send, &msg).await?;
                    }
                }
                cursor = cursor_feed.recv() => match cursor {
                    Ok((to, msg)) if to == device => write_frame(send, &msg).await?,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
                clip = clips.recv() => match clip {
                    Ok(Outgoing { item, from }) if from != Some(device) => {
                        write_frame(send, &ToPhone::Clip { item }).await?;
                    }
                    Ok(_) => {}
                    // Si el celular se atrasó, se pierden los copiados viejos: solo importa el último.
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
            }
        }
    };
    let reading = async {
    loop {
        tokio::select! {
            // Un archivo del celular: cada uno en su tarea, para no frenar los mensajes.
            stream = conn.accept_uni() => {
                let Ok(stream) = stream else { return Ok(()) };
                let inbox = shared.inbox.lock_or_recover().clone();
                match inbox {
                    Some(dir) if shared.enabled(feature::FILES) && shared.is_trusted(&device) => {
                        let events = shared.events.clone();
                        let how = Incoming {
                            conn: conn.clone(),
                            offers: shared.both(&device, feature::FILE_OFFER),
                            resume: shared.both(&device, feature::FILE_RESUME),
                            limit: shared.file_limit.load(Ordering::Relaxed),
                        };
                        let replies = shared.clone();
                        tokio::spawn(async move {
                            let answer = |msg| {
                                replies.post(Some(device), msg);
                            };
                            match receive_from_phone(stream, &dir, how, answer).await {
                                Ok((header, path)) => {
                                    let _ = events.send(DesktopEvent::Phone {
                                        device_id: device.to_string(),
                                        request: PhoneRequest::File { header, path },
                                    });
                                }
                                Err(e) => debug!("archivo de {device} a medias: {e:#}"),
                            }
                        });
                    }
                    _ => {
                        let mut stream = stream;
                        let _ = stream.stop(0u32.into());
                    }
                }
            }
            msg = incoming.recv() => match msg.unwrap_or(Ok(None))? {
                None => return Ok(()),
                // Un equipo revocado con la sesión abierta ya no decide ni copia nada.
                Some(_) if !shared.is_trusted(&device) => {}
                Some(ToDesktop::Features { features })
                    if shared.enabled(feature::SCREEN_CONTROL) || shared.enabled(feature::CAMERA) || shared.enabled(feature::MIC) || shared.enabled(feature::CURSOR_IN) =>
                {
                    shared.phone_features.lock_or_recover().insert(device, features);
                }
                Some(ToDesktop::CameraState { state }) if shared.enabled(feature::CAMERA) || shared.enabled(feature::MIC) => {
                    if state.valid() {
                        shared.emit(DesktopEvent::CameraState { device_id: device.to_string(), state });
                    }
                }
                // El tamaño girado y el porqué de la salida del cursor: solo con
                // `cursor_in` en los dos lados y el tamaño dentro de rango.
                Some(ToDesktop::PhoneDisplay { width, height }) if shared.both(&device, feature::CURSOR_IN) => {
                    if crate::proto::display_size_ok(width, height) {
                        shared.emit(DesktopEvent::PhoneDisplay { device_id: device.to_string(), width, height });
                    }
                }
                Some(ToDesktop::CursorLeft { reason }) if shared.both(&device, feature::CURSOR_IN) => {
                    shared.emit(DesktopEvent::CursorLeft { device_id: device.to_string(), reason });
                }
                Some(ToDesktop::Decide { agent_id, permission_id, decision }) => {
                    shared.emit(DesktopEvent::Decide {
                        device_id: device.to_string(),
                        agent_id,
                        permission_id,
                        decision,
                    });
                }
                Some(ToDesktop::Answer { agent_id, permission_id, answers }) => {
                    shared.emit(DesktopEvent::Answer {
                        device_id: device.to_string(),
                        agent_id,
                        permission_id,
                        answers,
                    });
                }
                Some(ToDesktop::ClipSync { items, deleted }) => {
                    shared.emit(DesktopEvent::ClipSync { device_id: device.to_string(), items, deleted });
                }
                Some(ToDesktop::ClipImage { id, mime, data }) => {
                    if !data.is_empty() && data.len() <= crate::proto::MAX_IMAGE_BYTES {
                        shared.emit(DesktopEvent::ClipImage { device_id: device.to_string(), id, mime, data });
                    }
                }
                Some(ToDesktop::ClipDelete { ids }) => {
                    shared.emit(DesktopEvent::ClipDelete { device_id: device.to_string(), ids });
                }
                Some(ToDesktop::PhoneMedia { media, art }) => {
                    let art = art.filter(|a| a.len() <= crate::proto::MAX_THUMB_BYTES);
                    shared.emit(DesktopEvent::PhoneMedia { device_id: device.to_string(), media, art });
                }
                Some(ToDesktop::FetchImage { id }) => {
                    shared.emit(DesktopEvent::FetchImage { device_id: device.to_string(), id });
                }
                Some(ToDesktop::Image { mime, data }) => {
                    if !data.is_empty() && data.len() <= crate::proto::MAX_IMAGE_BYTES {
                        shared.emit(DesktopEvent::Image { device_id: device.to_string(), mime, data });
                    }
                }
                Some(ToDesktop::Command { command }) => {
                    if command.feature().is_none_or(|f| shared.enabled(f)) {
                        shared.emit(DesktopEvent::Command { device_id: device.to_string(), command });
                    }
                }
                Some(ToDesktop::Notice { notice }) if shared.enabled(feature::NOTICES) => {
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::Notice(notice) });
                }
                Some(ToDesktop::NoticeRemoved { key }) if shared.enabled(feature::NOTICES) => {
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::NoticeRemoved { key } });
                }
                Some(ToDesktop::Call { call }) if shared.enabled(feature::CALLS) => {
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::Call(call) });
                }
                Some(ToDesktop::Prompt { agent_id, text, mut images, mut clip_ids }) if shared.enabled(feature::PROMPT) => {
                    // Sin `agents` (o pasadas de tope) las imágenes no van: queda el texto.
                    if !shared.enabled(feature::AGENTS) || !crate::prompt_images_ok(&images) {
                        images.clear();
                    }
                    clip_ids.retain(|id| !id.is_empty() && id.len() <= 128);
                    if !shared.enabled(feature::AGENTS) || clip_ids.len() > crate::MAX_PROMPT_IMAGES {
                        clip_ids.clear();
                    }
                    if !text.trim().is_empty() || !images.is_empty() || !clip_ids.is_empty() {
                        let request = PhoneRequest::Prompt { agent_id, text, images, clip_ids };
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request });
                    }
                }
                Some(ToDesktop::AgentAction { agent_id, action }) if shared.enabled(feature::AGENTS) => {
                    if action != crate::AgentAction::Stop || shared.enabled(feature::PROMPT) {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::AgentAction { agent_id, action } });
                    }
                }
                Some(ToDesktop::Watch { agent_id }) if shared.enabled(feature::WATCH) => {
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::Watch { agent_id } });
                }
                Some(ToDesktop::Input { event }) if shared.enabled(feature::REMOTE) => {
                    // El combo pide además `key_combos` en los dos lados: un PC viejo
                    // nunca lo manda (no lo anuncia) y uno nuevo no lo oye sin él.
                    // El toque real pide lo mismo con `touch`.
                    let combos_ok = !matches!(&event, InputEvent::Combo { .. }) || shared.both(&device, feature::KEY_COMBOS);
                    let touch_ok = !matches!(&event, InputEvent::Touch { .. }) || shared.both(&device, feature::TOUCH);
                    if combos_ok && touch_ok && event.valid() {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::Input(event) });
                    }
                }
                Some(ToDesktop::OpenUrl { url }) if shared.enabled(feature::LINKS) => {
                    if crate::is_web_url(&url) {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::OpenUrl { url } });
                    }
                }
                Some(ToDesktop::RequestAccess { features }) if shared.enabled(feature::ACCESS) => {
                    let mut wanted: Vec<String> = Vec::new();
                    for f in features.into_iter().take(8) {
                        if feature::requestable(&f) && !wanted.contains(&f) {
                            wanted.push(f);
                        }
                    }
                    if !wanted.is_empty() {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::Access { features: wanted } });
                    }
                }
                Some(ToDesktop::Photo { mime, data }) if shared.enabled(feature::PHOTO) => {
                    if !data.is_empty() && data.len() <= crate::proto::MAX_IMAGE_BYTES {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::Photo { mime, data } });
                    }
                }
                Some(ToDesktop::ListProjects) if shared.enabled(feature::PROJECTS) => {
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::ListProjects });
                }
                Some(ToDesktop::NewChat { req_id, project_id, agent, model, text, mut images })
                    if shared.enabled(feature::PROJECTS) && shared.enabled(feature::PROMPT) =>
                {
                    let short = |s: &str, max: usize| !s.is_empty() && s.len() <= max;
                    if !crate::prompt_images_ok(&images) {
                        images.clear();
                    }
                    let fits = short(&req_id, 128)
                        && short(&project_id, 64)
                        && agent.as_deref().is_none_or(|a| short(a, 64))
                        && model.as_deref().is_none_or(|m| m.len() <= 200);
                    if !fits {
                        debug!("chat nuevo con datos fuera de tope de {device}");
                    } else if text.trim().is_empty() && images.is_empty() {
                        let reason = "Escribe el primer mensaje del chat.".to_string();
                        shared.post(Some(device), ToPhone::ChatCreated { req_id, ok: false, reason: Some(reason), chat_key: None });
                    } else {
                        let request = PhoneRequest::NewChat { req_id, project_id, agent, model, text, images };
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request });
                    }
                }
                Some(ToDesktop::SetModel { agent_id, model, effort })
                    if shared.enabled(feature::PROJECTS) && shared.enabled(feature::PROMPT) =>
                {
                    if model.len() <= 200 && effort.as_deref().is_none_or(|e| e.len() <= 32) {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::SetModel { agent_id, model, effort } });
                    }
                }
                Some(ToDesktop::SetMode { agent_id, mode }) if shared.enabled(feature::PROJECTS) && shared.enabled(feature::PROMPT) => {
                    if !mode.is_empty() && mode.len() <= 64 {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::SetMode { agent_id, mode } });
                    }
                }
                Some(ToDesktop::ListChanges { agent_id }) if shared.enabled(feature::PROJECTS) => {
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::ListChanges { agent_id } });
                }
                Some(ToDesktop::FetchFile { agent_id, rel_path, req_id }) if shared.enabled(feature::PROJECT_FILES) => {
                    if req_id.is_empty() || req_id.len() > 128 {
                        continue;
                    }
                    let checked = if shared.both(&device, feature::FILES) {
                        check_fetch(&shared.offered.lock_or_recover(), device, &agent_id, &rel_path).map_err(|r| r.reason().to_string())
                    } else {
                        Err("El celular no recibe archivos.".to_string())
                    };
                    match checked {
                        Err(reason) => {
                            tracing::info!(equipo = %device, %rel_path, %reason, "celular: archivo de proyecto rechazado");
                            shared.post(Some(device), ToPhone::FetchResult { req_id, ok: false, reason: Some(reason), size: 0, name: String::new(), mime: String::new() });
                        }
                        Ok(file) => {
                            let name = file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let mime = crate::project::mime_for(&name).to_string();
                            shared.post(Some(device), ToPhone::FetchResult { req_id: req_id.clone(), ok: true, reason: None, size: file.size, name: name.clone(), mime: mime.clone() });
                            let conn = conn.clone();
                            let events = shared.events.clone();
                            let answers = shared.both(&device, feature::FILE_OFFER).then(|| shared.file_answers.clone());
                            let resume = shared.both(&device, feature::FILE_RESUME);
                            tokio::spawn(async move {
                                let meta = serde_json::json!({ "agentId": agent_id, "relPath": rel_path }).to_string();
                                let header = FileHeader { id: req_id, name, mime, size: file.size, kind: FileKind::File, meta: Some(meta), offer: false, key: None };
                                let sent = send_to_phone(&conn, header, &file.path, answers, resume).await;
                                let error = sent.err().map(|e| format!("{e:#}"));
                                let request = PhoneRequest::FileFetched { agent_id, rel_path, size: file.size, error };
                                let _ = events.send(DesktopEvent::Phone { device_id: device.to_string(), request });
                            });
                        }
                    }
                }
                Some(ToDesktop::SearchFiles { agent_id, query, req_id }) if shared.enabled(feature::PROJECT_SEARCH) => {
                    if agent_id.is_empty() || agent_id.len() > 128 || req_id.is_empty() || req_id.len() > 128 || query.len() > 512 {
                        continue;
                    }
                    // Un celular viejo no conoce la respuesta: se le ignora el pedido en vez de cortarle la sesión.
                    if !shared.phone_features.lock_or_recover().get(&device).is_some_and(|fs| fs.iter().any(|f| f == feature::PROJECT_SEARCH)) {
                        continue;
                    }
                    // La raíz es la misma que usa `FetchFile`: la que trajo `send_changes` o un artefacto.
                    let root = shared.offered.lock_or_recover().get(&(device, agent_id.clone())).map(|o| o.root.clone());
                    let Some(root) = root else {
                        shared.post(Some(device), ToPhone::FileMatches { agent_id, req_id, files: vec![], truncated: false });
                        continue;
                    };
                    // Recorrer el disco tarda: en una tarea aparte, y la respuesta sale por el canal de siempre.
                    let pending = shared.clone();
                    tokio::spawn(async move {
                        let (hits, truncated) = tokio::task::spawn_blocking({
                            let (root, query) = (root.clone(), query.clone());
                            move || crate::project::search_files(&root, &query, crate::project::SEARCH_MAX_RESULTS)
                        })
                        .await
                        .unwrap_or_default();
                        let mut files = Vec::with_capacity(hits.len());
                        {
                            let mut offered = pending.offered.lock_or_recover();
                            let list = offered.entry((device, agent_id.clone())).or_insert_with(|| Offered { root: root.clone(), paths: HashSet::new() });
                            // Si entremedio cambió la raíz, no se mezcla con la anterior.
                            if list.root != root {
                                *list = Offered { root: root.clone(), paths: HashSet::new() };
                            }
                            for hit in &hits {
                                if crate::project::clean_parts(&hit.rel_path).is_some() {
                                    list.paths.insert(hit.rel_path.clone());
                                }
                            }
                        }
                        for hit in hits {
                            let mime = crate::project::mime_for(&hit.rel_path).to_string();
                            files.push(FileMatch { rel_path: hit.rel_path, size: hit.size, mime, modified_ms: crate::project::modified_ms(hit.modified) });
                        }
                        pending.post(Some(device), ToPhone::FileMatches { agent_id, req_id, files, truncated });
                    });
                }
                Some(ToDesktop::FileAnswer { id, accept, too_large, offset }) if shared.enabled(feature::FILE_OFFER) => {
                    shared.file_answers.deliver(&id, crate::files::FileAnswer { accept, too_large, offset });
                }
                Some(ToDesktop::UrlResult { url, opened }) if shared.enabled(feature::LINK_RESULT) => {
                    if crate::is_web_url(&url) {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::UrlResult { url, opened } });
                    }
                }
                Some(ToDesktop::FetchPath { agent_id, path, req_id }) if shared.enabled(feature::CHAT_FILES) => {
                    if req_id.is_empty() || req_id.len() > 128 || agent_id.is_empty() || agent_id.len() > 128 || path.is_empty() || path.len() > crate::MAX_FETCH_PATH {
                        continue;
                    }
                    if shared.both(&device, feature::FILES) {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::FetchPath { agent_id, path, req_id } });
                    } else {
                        let reason = "El celular no recibe archivos.".to_string();
                        shared.post(Some(device), ToPhone::FetchResult { req_id, ok: false, reason: Some(reason), size: 0, name: String::new(), mime: String::new() });
                    }
                }
                Some(ToDesktop::ListCommands { agent_id, req_id }) if shared.both(&device, feature::COMMANDS) => {
                    if !agent_id.is_empty() && agent_id.len() <= 128 && !req_id.is_empty() && req_id.len() <= 128 {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::ListCommands { agent_id, req_id } });
                    }
                }
                Some(ToDesktop::CodeOp { req_id, op, input }) if shared.both(&device, feature::CODE_OPS) => {
                    if req_id.is_empty() || req_id.len() > crate::MAX_CODE_REQ_ID {
                        continue;
                    }
                    let bad = if !crate::op_name_ok(&op) || input.len() > crate::MAX_CODE_INPUT {
                        Some(("bad_request", "El pedido del celular no se entiende."))
                    } else if !shared.enabled(&crate::op_feature(&op)) {
                        // El celular lo pidió con una lista vieja: recién se apagó aquí.
                        Some(("not_allowed", "Este PC no permite eso desde el celular."))
                    } else {
                        None
                    };
                    if let Some((code, message)) = bad {
                        shared.post(Some(device), ToPhone::CodeReply { req_id, ok: false, result: None, code: Some(code.into()), message: Some(message.into()) });
                        continue;
                    }
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::CodeOp { req_id, op, input } });
                }
                Some(ToDesktop::ChatHistory { agent_id, req_id, before, limit }) if shared.both(&device, feature::CHAT_PATCH) && shared.enabled(feature::WATCH) => {
                    if !agent_id.is_empty() && agent_id.len() <= 128 && !req_id.is_empty() && req_id.len() <= crate::MAX_CODE_REQ_ID {
                        let limit = if limit == 0 { crate::MAX_CHAT_PAGE as u32 } else { limit.min(crate::MAX_CHAT_PAGE as u32) };
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::ChatHistory { agent_id, req_id, before, limit } });
                    }
                }
                Some(ToDesktop::ListActions { req_id }) if shared.both(&device, feature::ACTIONS) => {
                    if !req_id.is_empty() && req_id.len() <= MAX_ACTION_REQ_ID {
                        shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::ListActions { req_id } });
                    }
                }
                Some(ToDesktop::RunAction { req_id, id, input }) if shared.both(&device, feature::ACTIONS) => {
                    if req_id.is_empty() || req_id.len() > MAX_ACTION_REQ_ID {
                        continue;
                    }
                    if id.is_empty() || id.len() > MAX_ACTION_ID || input.len() > MAX_ACTION_INPUT_BYTES {
                        let msg = ToPhone::ActionResult {
                            req_id,
                            ok: false,
                            result: None,
                            code: Some("bad_request".to_string()),
                            message: Some("id o entrada de la acción fuera de tope".to_string()),
                        };
                        shared.post(Some(device), msg);
                        continue;
                    }
                    shared.emit(DesktopEvent::Phone { device_id: device.to_string(), request: PhoneRequest::RunAction { req_id, id, input } });
                }
                Some(ToDesktop::Clip { item }) => {
                    if item.text.is_empty() || item.text.len() > MAX_CLIP_BYTES {
                        continue;
                    }
                    let _ = shared.clips.send(Outgoing { item: item.clone(), from: Some(device) });
                    shared.emit(DesktopEvent::Clip { device_id: device.to_string(), item });
                }
                Some(other) => debug!("mensaje fuera de lugar de {device}: {other:?}"),
            },
        }
    }
    };
    tokio::select! {
        done = writing => done,
        done = reading => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_cuentan_las_direcciones_de_un_aparato() {
        let own = |ip: &str| own_addr(ip.parse().unwrap()).map(|ip| ip.to_string());
        assert_eq!(own("192.168.1.5").as_deref(), Some("192.168.1.5"));
        assert_eq!(own("::ffff:10.0.0.7").as_deref(), Some("10.0.0.7"));
        assert_eq!(own("2800:300::7").as_deref(), Some("2800:300::7"));
        // La pública es del router: detrás puede haber varios celulares.
        assert_eq!(own("190.20.30.40"), None);
        assert_eq!(own("127.0.0.1"), None);
        assert_eq!(own("::1"), None);
    }

    #[test]
    fn la_salida_de_un_agente_cabe_en_un_mensaje() {
        let long = "á".repeat(MAX_OUTPUT_LINE);
        let out = cap_output(vec![long, "ok".into()]);
        assert!(out[0].len() <= MAX_OUTPUT_LINE + '…'.len_utf8());
        assert_eq!(out[1], "ok");
        // Un lote gigante deja las últimas líneas, que son las que se miran.
        let many: Vec<String> = (0..1000).map(|i| format!("{i:0>4}{}", "x".repeat(4000))).collect();
        let out = cap_output(many);
        assert!(out.iter().map(|l| l.len()).sum::<usize>() <= MAX_OUTPUT_BYTES);
        assert!(out.last().unwrap().starts_with("0999"));
    }

    #[test]
    fn el_puntero_se_frena_a_12_ms_salvo_si_cambia_la_visibilidad() {
        let at = Instant::now();
        let last = Some((at, true));
        // Sin anterior sale; recién salió uno igual y se descarta.
        assert!(cursor_fresh(None, at, true));
        assert!(!cursor_fresh(last, at + Duration::from_millis(5), true));
        assert!(!cursor_fresh(last, at + Duration::from_millis(11), true));
        // Un cambio de visibilidad sale al tiro, y pasado el plazo todo sale.
        assert!(cursor_fresh(last, at + Duration::from_millis(5), false));
        assert!(cursor_fresh(last, at + CURSOR_MIN_INTERVAL, true));
        assert!(cursor_fresh(last, at + Duration::from_millis(30), true));
    }

    fn scratch(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-fetch-{what}-{}", new_token()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn offer(root: &Path, device: EndpointId, paths: &[&str]) -> HashMap<(EndpointId, String), Offered> {
        let mut offered = HashMap::new();
        offered.insert((device, "a".to_string()), Offered { root: root.to_path_buf(), paths: paths.iter().map(|p| p.to_string()).collect() });
        offered
    }

    #[test]
    fn solo_se_baja_lo_ofrecido_y_dentro_del_proyecto() {
        use crate::project::Refusal;
        let root = scratch("raiz");
        let outside = scratch("afuera");
        std::fs::create_dir_all(root.join("app/build/outputs")).unwrap();
        std::fs::write(root.join("app/build/outputs/app.apk"), b"apk").unwrap();
        std::fs::write(root.join(".env"), b"CLAVE=1").unwrap();
        std::fs::write(root.join("nota.txt"), b"hola").unwrap();
        std::fs::write(outside.join("ajeno.txt"), b"ajeno").unwrap();
        std::fs::create_dir_all(root.join("carpeta")).unwrap();
        let device = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let offered = offer(&root, device, &["app/build/outputs/app.apk", ".env", "nota.txt", "borrado.txt", "carpeta", "../afuera/ajeno.txt"]);

        let ok = check_fetch(&offered, device, "a", "app/build/outputs/app.apk").unwrap();
        assert_eq!((ok.size, std::fs::read(&ok.path).unwrap()), (3, b"apk".to_vec()));
        // Con barras de Windows es la misma ruta.
        assert!(check_fetch(&offered, device, "a", r"app\build\outputs\app.apk").is_ok());
        // Traversal, absolutas, unidades y UNC: ni se miran.
        for bad in ["../afuera/ajeno.txt", "nota.txt/../../x", "/etc/passwd", r"C:\Windows\win.ini", r"\\pc\c$\x"] {
            assert_eq!(check_fetch(&offered, device, "a", bad), Err(Refusal::BadPath), "{bad}");
        }
        // La lista de bloqueo gana aunque se haya ofrecido.
        assert_eq!(check_fetch(&offered, device, "a", ".env"), Err(Refusal::Blocked));
        // Lo que ya no está, o no es un archivo.
        assert_eq!(check_fetch(&offered, device, "a", "borrado.txt"), Err(Refusal::NotFound));
        assert_eq!(check_fetch(&offered, device, "a", "carpeta"), Err(Refusal::NotFound));
        // Fuera de la lista, de otro agente o de otro celular.
        std::fs::write(root.join("otro.txt"), b"x").unwrap();
        assert_eq!(check_fetch(&offered, device, "a", "otro.txt"), Err(Refusal::NotOffered));
        assert_eq!(check_fetch(&offered, device, "b", "nota.txt"), Err(Refusal::NotOffered));
        assert_eq!(check_fetch(&offered, other, "a", "nota.txt"), Err(Refusal::NotOffered));

        // Un symlink que sale del proyecto no pasa (en Windows crearlo pide permisos: si no
        // se puede, se prueba solo lo demás).
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.join("ajeno.txt"), root.join("enlace.txt")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(outside.join("ajeno.txt"), root.join("enlace.txt")).is_ok();
        if linked {
            let offered = offer(&root, device, &["enlace.txt"]);
            assert_eq!(check_fetch(&offered, device, "a", "enlace.txt"), Err(Refusal::Outside));
        }
        #[cfg(unix)]
        let to_secret = std::os::unix::fs::symlink(root.join(".env"), root.join("inocente.txt")).is_ok();
        #[cfg(windows)]
        let to_secret = std::os::windows::fs::symlink_file(root.join(".env"), root.join("inocente.txt")).is_ok();
        if to_secret {
            let offered = offer(&root, device, &["inocente.txt"]);
            assert_eq!(check_fetch(&offered, device, "a", "inocente.txt"), Err(Refusal::Blocked));
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_un_celular_sin_avisos_no_le_llegan_avisos_ni_errores() {
        use crate::{AgentEntry, EntryKind};
        let entry = |kind, text: &str| AgentEntry { kind, text: text.into(), images: vec![], tool: None };
        let entries = vec![
            entry(EntryKind::User, "hola"),
            entry(EntryKind::Notice, "Cambiado a Opus"),
            entry(EntryKind::Error, "Sin sesión"),
            entry(EntryKind::Assistant, "listo"),
        ];
        let old = notices_for(entries.clone(), false);
        assert_eq!(old.iter().map(|e| e.kind).collect::<Vec<_>>(), vec![EntryKind::User, EntryKind::Assistant]);
        assert_eq!(notices_for(entries.clone(), true), entries);
    }

    #[test]
    fn a_un_celular_viejo_no_le_llegan_las_herramientas() {
        use crate::{AgentEntry, EntryKind, ToolCall, ToolStatus};
        let tool = |text: &str, status| AgentEntry {
            kind: EntryKind::Tool,
            text: text.into(),
            images: vec![],
            tool: Some(ToolCall { id: "t1".into(), verb: "Bash".into(), target: "ls".into(), status, detail: Some("x".repeat(20_000)), diff: None, truncated: false }),
        };
        let entries = vec![tool("Corriendo ls", ToolStatus::Running), tool("", ToolStatus::Done)];
        let old = tools_for(entries.clone(), false);
        assert_eq!(old.len(), 1);
        assert!(old[0].tool.is_none());
        let new = tools_for(entries, true);
        assert_eq!(new.len(), 2);
        assert!(new.iter().all(|e| e.tool.as_ref().is_some_and(|t| t.truncated)));
    }

    fn keyed(seq: u64, text: String, images: &[usize]) -> crate::KeyedEntry {
        let images = images.iter().map(|len| crate::EntryImage { mime: "image/jpeg".into(), data: vec![0; *len], width: 1, height: 1 }).collect();
        let entry = crate::AgentEntry { kind: crate::EntryKind::Assistant, text, images, tool: None };
        crate::KeyedEntry { key: crate::EntryKey { seq, part: 0 }, entry }
    }

    fn seqs(entries: &[crate::KeyedEntry]) -> Vec<u64> {
        entries.iter().map(|e| e.key.seq).collect()
    }

    #[test]
    fn una_pagina_deja_fuera_partes_enteras_y_nunca_queda_vacia() {
        // Imágenes que no caben juntas: la vieja queda para la página anterior, entera.
        let kept = cap_keyed(vec![keyed(1, "a".into(), &[3 << 20]), keyed(2, "b".into(), &[3 << 20]), keyed(3, "c".into(), &[])]);
        assert_eq!((seqs(&kept), kept[0].entry.images.len()), (vec![2, 3], 1));
        // Una sola con más de las que caben: van las que entran, también las chicas
        // que vienen después de una que no.
        let kept = cap_keyed(vec![keyed(1, "a".into(), &[3 << 20, 3 << 20, 10])]);
        let sizes: Vec<usize> = kept[0].entry.images.iter().map(|i| i.data.len()).collect();
        assert_eq!(sizes, [3 << 20, 10]);
        // Un texto enorme se corta más arriba que en la vista en vivo, y va igual.
        let kept = cap_keyed(vec![keyed(1, "ñ".repeat(MAX_KEYED_TEXT), &[])]);
        assert!(kept[0].entry.text.len() <= MAX_KEYED_TEXT + '…'.len_utf8() && kept[0].entry.text.len() > MAX_ENTRY_TEXT);
        assert!(cap_keyed(vec![]).is_empty());
    }

    #[test]
    fn un_parche_cabe_en_un_mensaje_tambien_con_caracteres_que_pesan_mas_en_json() {
        // Cada carácter de control pesa seis bytes en JSON.
        let control: Vec<_> = (0..60).map(|seq| keyed(seq, "\u{1}".repeat(32 * 1024), &[])).collect();
        let patch = crate::ChatPatch { agent_id: "a".into(), epoch: "e".into(), rev: 1, reset: true, entries: control, ..Default::default() };
        let fitted = fit_patch(patch.clone()).unwrap();
        assert!(fitted.older && fitted.entries.last().is_some_and(|e| e.key.seq == 59));
        assert!(serde_json::to_vec(&ToPhone::ChatPatch { patch: fitted }).unwrap().len() < 8 << 20);
        assert!(fit_patch(crate::ChatPatch { reset: false, ..patch.clone() }).is_none());
        // Lo que crece tampoco puede pasar de largo.
        let appends = vec![crate::TextAppend { key: crate::EntryKey { seq: 1, part: 0 }, text: "\u{1}".repeat(2 << 20) }];
        assert!(fit_patch(crate::ChatPatch { reset: false, entries: vec![], appends, ..patch }).is_none());
    }

    #[test]
    fn lo_ofrecido_se_olvida_pasado_el_plazo() {
        let device = SecretKey::from_bytes(&[1; 32]).public();
        let other = SecretKey::from_bytes(&[2; 32]).public();
        let now = Instant::now();
        let mut departed = HashMap::from([(device, now), (other, now + Duration::from_secs(60))]);
        let mut offered = offer(Path::new("/p"), device, &["a"]);
        offered.extend(offer(Path::new("/p"), other, &["a"]));
        forget_old_offers(&mut departed, &mut offered, now + OFFERED_TTL);
        assert_eq!((departed.len(), offered.len()), (2, 2));
        forget_old_offers(&mut departed, &mut offered, now + OFFERED_TTL + Duration::from_secs(1));
        assert!(departed.contains_key(&other) && !departed.contains_key(&device));
        assert!(offered.keys().all(|(d, _)| *d == other));
    }
}
