//! El lado celular de `atic-sync`, para Kotlin.
//!
//! Un celular puede tener varios PCs: cada evento dice de cuál viene
//! (`desktop_id`, la clave pública del PC) y lo que va a uno en particular lo
//! lleva como primer argumento.
//!
//! [`AticPhone`] tiene su propio runtime de tokio: Kotlin llama métodos
//! comunes (no suspend) y recibe todo por [`PhoneListener`], desde un hilo del
//! runtime. Quien implementa el listener pasa los datos a su hilo principal.

use std::sync::{Arc, Mutex, MutexGuard};

use atic_sync::{
    peer::{check_buzz, check_text, BuzzStep, PairedPeer, PeerEvent, Peers},
    phone::{LinkStatus, PairedDesktop, Phone, PhoneConfig, PhoneEvent, Target},
    ActionInfo, SlashCommand, ChatPatch, EntryKey, KeyedEntry, AgentAction, AgentCard, AgentEntry, CallAction, CallState, ChangedFile, Choice, ClipItem, CursorLeft, Decision, FileHeader, FileKind, FileMatch, InputEvent, MediaState,
    PcCommand, PcState, PhoneNotice, ProjectInfo, PromptImage,
};
use tokio::sync::mpsc::unbounded_channel;

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum SyncError {
    #[error("{0}")]
    Failed(String),
}

impl From<anyhow::Error> for SyncError {
    fn from(e: anyhow::Error) -> Self {
        SyncError::Failed(format!("{e:#}"))
    }
}

impl From<std::io::Error> for SyncError {
    fn from(e: std::io::Error) -> Self {
        SyncError::Failed(e.to_string())
    }
}

/// Toma el lock aunque un pánico anterior lo haya envenenado, como el
/// `lock_or_recover` de `atic-sync` (que es privado de ese crate): lo que guarda
/// sirve igual, y con `unwrap` cada llamada de Kotlin que lo toque tumbaría la app.
fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum LinkState {
    Connecting,
    /// El ticket era bueno; falta que alguien acepte en el PC.
    AwaitingApproval,
    /// `features`: lo que sabe hacer ese PC (`files`, `notices`…). Un PC viejo, ninguna.
    Connected { desktop_name: String, features: Vec<String> },
    /// Se reintenta solo, salvo después de [`PhoneListener::on_rejected`].
    Offline { reason: String },
}

/// El bitrate con que parte el codificador de la app (`ScreenShareService.BITRATE`):
/// la conexión lo baja si la red no da y no pide más que esto.
const SCREEN_BITRATE: u32 = 4_000_000;

/// Lo que pide el PC mientras el celular le manda la pantalla.
#[uniffi::export(with_foreign)]
pub trait VideoListener: Send + Sync {
    /// Mandar un keyframe ya (`MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME`).
    fn on_request_keyframe(&self);
    /// Bitrate nuevo (`MediaCodec.PARAMETER_KEY_VIDEO_BITRATE`).
    fn on_set_bitrate(&self, bps: u32);
    /// Terminó: el PC paró, rechazó o se cortó. `reason` si fue un error o un rechazo.
    fn on_stop(&self, reason: Option<String>);
}

/// Lo que pide el PC mientras el celular le manda la cámara.
#[uniffi::export(with_foreign)]
pub trait CameraListener: Send + Sync {
    /// Mandar un keyframe ya (`MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME`).
    fn on_request_keyframe(&self);
    /// Bitrate nuevo (`MediaCodec.PARAMETER_KEY_VIDEO_BITRATE`).
    fn on_set_bitrate(&self, bps: u32);
    /// Pasar al lente frontal (`true`) o al trasero.
    fn on_set_lens(&self, front: bool);
    /// Prender (`true`) o apagar la linterna.
    fn on_set_torch(&self, on: bool);
    /// Zoom pedido (1.0 = sin zoom): recortarlo al rango de la cámara y contarlo
    /// de vuelta con `send_camera_state`.
    fn on_set_zoom(&self, ratio: f32);
    /// Alto en píxeles y cuadros por segundo pedidos: elegir la resolución
    /// ofrecida más parecida y contarla de vuelta con `send_camera_state`.
    fn on_set_size(&self, height: u32, fps: u32);
    /// Terminó: el PC paró, rechazó o se cortó. `reason` si fue un error o un rechazo.
    fn on_stop(&self, reason: Option<String>);
}

/// Lo que pide el PC mientras el celular le manda el audio del micrófono.
#[uniffi::export(with_foreign)]
pub trait AudioListener: Send + Sync {
    /// Parar de mandar audio y cerrar (el PC apagó la opción o cerró).
    fn on_stop(&self);
    /// Silenciar (`true`) o reactivar el micrófono.
    fn on_mute(&self, on: bool);
}

/// Una de las pantallas del PC.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ScreenMonitor {
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// La pantalla del PC que mira el celular.
#[uniffi::export(with_foreign)]
pub trait ScreenWatcher: Send + Sync {
    /// El PC aceptó: sus pantallas y el `index` de la que comparte. Vacías si el PC no
    /// dice cuáles tiene (versión vieja): no hay nada que elegir.
    fn on_monitors(&self, monitors: Vec<ScreenMonitor>, current: u32);
    /// Un cuadro, en orden: `flags` bit0 keyframe, bit1 config (SPS/PPS), bit2 formato (los
    /// datos son el JSON `{width,height,rotation}`); los demás, H.264 Annex-B para MediaCodec.
    fn on_frame(&self, flags: u8, pts_us: u64, data: Vec<u8>);
    /// Terminó: el PC dejó de compartir, rechazó o se cortó. `reason` si fue un error.
    fn on_stop(&self, reason: Option<String>);
}

/// La pantalla de un PC que se está mirando. Soltarla la detiene.
#[derive(uniffi::Object)]
pub struct AticScreenView {
    view: atic_sync::video::ScreenView,
}

#[uniffi::export]
impl AticScreenView {
    /// Pedir un keyframe (después de un hueco o al volver a la vista).
    pub fn request_keyframe(&self) {
        self.view.request_keyframe();
    }

    pub fn set_bitrate(&self, bps: u32) {
        self.view.set_bitrate(bps);
    }

    /// Pasar a ver otra pantalla del PC (`ScreenMonitor::index`): llega un formato nuevo.
    pub fn set_monitor(&self, index: u32) {
        self.view.set_monitor(index);
    }

    pub fn is_closed(&self) -> bool {
        self.view.is_closed()
    }
}

/// Una pantalla que se está mandando al PC. Soltarla la detiene.
#[derive(uniffi::Object)]
pub struct AticVideo {
    sender: atic_sync::video::VideoSender,
}

#[uniffi::export]
impl AticVideo {
    /// Un buffer de MediaCodec: `flags` bit0 keyframe, bit1 config (csd), bit2 formato
    /// (los datos son el JSON `{width,height,rotation}`); `pts_us` desde el inicio. `false`
    /// si se descartó (va atrasado: esperar el keyframe que se pidió) o terminó.
    pub fn send(&self, flags: u8, pts_us: u64, data: Vec<u8>) -> bool {
        self.sender.send(flags, pts_us, data)
    }

    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// El audio del micrófono que se está mandando al PC. Soltarlo lo corta.
#[derive(uniffi::Object)]
pub struct AticAudio {
    sender: atic_sync::audio::AudioSender,
}

#[uniffi::export]
impl AticAudio {
    /// Un paquete Opus (20 ms a 48 kHz mono). `pts_us` usa el mismo reloj
    /// monotónico que los cuadros de la cámara, para sincronizarlos. `false` si
    /// pasa el tope o terminó. Si va atrasado, descarta el más viejo: nunca acumula.
    pub fn send(&self, pts_us: u64, data: Vec<u8>) -> bool {
        self.sender.send(pts_us, data)
    }

    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// Lo de Atic Code que llega de un PC: proyectos, chats nuevos, cambios y archivos
/// del proyecto ([`PhoneListener::on_code`]). Solo con un PC que anuncia `projects`
/// (y `project_files` para bajar archivos y los artefactos).
#[derive(Debug, Clone, uniffi::Enum)]
pub enum CodeEvent {
    /// Respuesta a `list_projects`: los proyectos con sus conversaciones (lo más nuevo
    /// primero), los agentes con que se puede crear un chat, los modelos, esfuerzos y
    /// modos de Claude, y si se puede pedir `bypassPermissions`.
    Projects {
        projects: Vec<ProjectInfo>,
        agents: Vec<Choice>,
        models: Vec<Choice>,
        efforts: Vec<Choice>,
        modes: Vec<Choice>,
        bypass: bool,
    },
    /// Respuesta a `new_chat` (mismo `req_id`). `chat_key` es el `AgentCard.chat_key` de la
    /// tarjeta que aparece en `on_agents` cuando el agente abre su sesión.
    ChatCreated { req_id: String, ok: bool, reason: Option<String>, chat_key: Option<String> },
    /// Respuesta a `list_changes`. Solo se pueden bajar estos archivos (los que no
    /// traen `blocked` ni son borrados), los de `ArtifactReady` y los de `FileMatches`.
    Changes { agent_id: String, root_name: String, branch: Option<String>, files: Vec<ChangedFile> },
    /// Respuesta a `fetch_file` (mismo `req_id`). Con `ok`, el archivo llega después por
    /// `on_file_received` con `header.id == req_id`; antes, su avance en `FileReceiving`.
    FetchResult { req_id: String, ok: bool, reason: Option<String>, size: u64, name: String, mime: String },
    /// Un agente terminó un turno y dejó este archivo (APK, video, imagen, zip, pdf o
    /// algo en `build/outputs`): se baja con `fetch_file(desktop, agent_id, rel_path, …)`.
    ArtifactReady { agent_id: String, rel_path: String, size: u64, mime: String },
    /// Respuesta a `search_files` (mismo `req_id`): lo que calzó, lo más parecido
    /// primero. Cada `rel_path` ya quedó ofrecido y se baja con
    /// `fetch_file(desktop, agent_id, rel_path, …)`. `truncated`: hay más, pero el PC
    /// cortó por sus topes (conviene afinar la consulta).
    FileMatches { agent_id: String, req_id: String, files: Vec<FileMatch>, truncated: bool },
    /// Lo pedido sobre un agente no se pudo hacer (modo no permitido, ya no está…).
    CodeError { agent_id: Option<String>, reason: String },
    /// Avance de un archivo que llega de ese PC (cualquiera: `id` es el de su
    /// `FileHeader`, el `req_id` en uno pedido con `fetch_file`). Empieza en 0.
    FileReceiving { id: String, name: String, received: u64, total: u64 },
    /// Respuesta a `list_commands` (mismo `req_id`): los comandos con «/» y las skills del
    /// agente, sin repetidos y sin la barra inicial en `name`.
    Commands { req_id: String, commands: Vec<SlashCommand> },
    /// Respuesta a `code_op` (mismo `req_id`): `result` es JSON como texto; sin `ok`, `code`
    /// es estable y `message` está listo para mostrar.
    CodeReply { req_id: String, ok: bool, result: Option<String>, code: Option<String>, message: Option<String> },
    /// Algo de Atic Code cambió en ese PC sin pedirlo (`payload` es JSON). Un `topic` que no
    /// se conoce se ignora.
    CodePush { topic: String, payload: String },
    /// Lo que cambió en la conversación que se mira, de un PC con "chat_patch": llega en vez
    /// de `on_agent_entries`. Si `patch.rev` se salta un número, hay que volver a mirar.
    Patch { patch: ChatPatch },
    /// Respuesta a `chat_history` (mismo `req_id`), de lo más viejo a lo más nuevo. Con otro
    /// `epoch` que el de lo que se tiene, se bota.
    Page { agent_id: String, req_id: String, epoch: String, entries: Vec<KeyedEntry>, older: bool, error: Option<String> },
    /// Un archivo que venía de ese PC no terminó de llegar. Con `resumable`, pedirlo de nuevo
    /// sigue desde `received`. `canceled`: se cortó con `cancel_file`.
    FileReceiveFailed { id: String, name: String, received: u64, total: u64, resumable: bool, canceled: bool, reason: String },
}

#[uniffi::export(with_foreign)]
pub trait PhoneListener: Send + Sync {
    /// Entrada sobre la pantalla compartida.
    fn on_screen_input(&self, desktop_id: String, event: InputEvent);
    /// El cursor de ese PC entró en este celular (0..1 sobre la pantalla ya girada):
    /// dibujar el puntero y manejar el real de ahora en más.
    fn on_cursor_enter(&self, desktop_id: String, x: f32, y: f32);
    /// El cursor de ese PC salió (o la sesión se cortó estando adentro): soltar
    /// lo que esté apretado.
    fn on_cursor_leave(&self, desktop_id: String);
    /// Entrada del PC con su cursor adentro, sin compartir pantalla. Distinto de
    /// `on_screen_input` para no mezclar los dos punteros.
    fn on_cursor_input(&self, desktop_id: String, event: InputEvent);
    /// El puntero del PC sobre el cuadro que se mira (0..1), para dibujarlo encima
    /// del video. Solo llega si este celular anunció "screen_cursor".
    fn on_screen_cursor(&self, desktop_id: String, x: f32, y: f32, visible: bool);
    /// Foto completa de los agentes de ese PC.
    fn on_agents(&self, desktop_id: String, agents: Vec<AgentCard>);
    fn on_link(&self, desktop_id: String, state: LinkState);
    /// El ticket funcionó. Guardar `desktop_json` y pasarlo a
    /// [`AticPhone::connect`] en los próximos arranques.
    fn on_paired(&self, desktop_id: String, desktop_json: String, desktop_name: String);
    /// El PC no acepta a este celular; no se reintenta.
    fn on_rejected(&self, desktop_id: String, reason: String);
    /// Algo que se copió en ese PC.
    fn on_clip(&self, desktop_id: String, item: ClipItem);
    /// Lo que suena en ese PC y si está grabando.
    fn on_pc(&self, desktop_id: String, pc: PcState);
    /// Historial del portapapeles de ese PC (vacío si está apagado).
    fn on_clip_history(&self, desktop_id: String, items: Vec<ClipItem>);
    /// La imagen pedida con `fetch_image`. Sin `data`: ya no está en el PC.
    fn on_image(&self, desktop_id: String, id: String, mime: String, data: Option<Vec<u8>>);
    /// La pill de ese PC pide play/pausa, siguiente o anterior.
    fn on_media_command(&self, desktop_id: String, command: PcCommand);
    /// Ese PC quiere estas imágenes del historial del celular (`send_clip_image`).
    fn on_clip_need(&self, desktop_id: String, ids: Vec<String>);
    /// Se borraron en ese PC: borrarlas acá y pasarlo a los otros PCs.
    fn on_clip_deleted(&self, desktop_id: String, ids: Vec<String>);
    /// Contestar una notificación del celular desde el PC.
    fn on_notice_reply(&self, desktop_id: String, key: String, text: String);
    /// Descartarla desde el PC.
    fn on_notice_dismiss(&self, desktop_id: String, key: String);
    /// Contestar o colgar la llamada desde el PC.
    fn on_call_action(&self, desktop_id: String, action: CallAction);
    /// Ese PC quiere encontrar el celular: sonar fuerte; `false`, callarse.
    fn on_ring(&self, desktop_id: String, on: bool);
    /// La respuesta de ese PC a `request_access`. Si se aceptó, antes llega
    /// `on_link` conectado con las funciones nuevas.
    fn on_access_answer(&self, desktop_id: String, features: Vec<String>, granted: bool);
    /// Abrir este enlace de ese PC en el navegador (solo `http`/`https`).
    fn on_open_url(&self, desktop_id: String, url: String);
    /// Ese PC pide una foto: abrir la cámara y contestar con `send_photo`.
    /// Si se cancela, no se manda nada.
    fn on_take_photo(&self, desktop_id: String);
    /// Ese PC pide ver la pantalla del celular. Con `open` (la clave de un aviso que se le
    /// mandó), abrir además la app de ese aviso cuando el usuario acepte compartir.
    fn on_share_screen(&self, desktop_id: String, open: Option<String>);
    /// Ese PC pide la cámara y/o el micrófono. `open` en `false`: parar lo que
    /// esté sonando. Solo llega lo prendido con `set_camera_enabled`/`set_mic_enabled`;
    /// el usuario acepta en cada sesión antes de prender nada.
    fn on_share_camera(&self, desktop_id: String, open: bool, camera: bool, mic: bool);
    /// Ese PC pide controlar el celular: preguntarle al usuario si lo deja.
    fn on_control_requested(&self, desktop_id: String);
    /// Lo nuevo que escribió el agente que se mira, por partes (lo del usuario,
    /// la respuesta en Markdown, herramientas) y con imágenes; todo si `reset`.
    /// Con un PC que anuncia "agents" llega esto en vez de `on_agent_output`.
    fn on_agent_entries(&self, desktop_id: String, agent_id: String, entries: Vec<AgentEntry>, reset: bool);
    /// Lo nuevo que escribió el agente que se mira; todo si `reset`.
    fn on_agent_output(&self, desktop_id: String, agent_id: String, lines: Vec<String>, reset: bool);
    /// Un archivo del PC, ya guardado en la carpeta de entrada (`path`).
    fn on_file_received(&self, desktop_id: String, header: FileHeader, path: String);
    /// Ese PC ofrece un archivo que el celular no pidió y todavía no mandó nada de su
    /// contenido (solo un PC que anuncia "file_offer"; uno viejo lo manda entero y llega
    /// por `on_file_received`). Preguntarle al usuario con `header.name` y `header.size` y
    /// contestar con `answer_file(desktop_id, header.id, …)`. Si acepta, después llega
    /// `on_file_received` con el mismo `header.id`.
    fn on_file_offered(&self, desktop_id: String, header: FileHeader);
    /// El ofrecimiento `id` ya no espera respuesta (el PC lo retiró, se cortó o pasó el
    /// plazo): quitar la pregunta.
    fn on_file_offer_closed(&self, desktop_id: String, id: String);
    /// Avance de un archivo que se manda; `done` al terminar, `error` si falló.
    fn on_file_progress(&self, desktop_id: String, id: String, sent: u64, total: u64);
    fn on_file_done(&self, desktop_id: String, id: String, error: Option<String>);
    /// Proyectos, chats nuevos, cambios, archivos del proyecto y artefactos de ese PC.
    fn on_code(&self, desktop_id: String, event: CodeEvent);
    /// Las acciones que expone ese PC (respuesta a `list_actions`, mismo `req_id`).
    /// Solo llega con un PC que anuncia "actions".
    fn on_actions(&self, desktop_id: String, req_id: String, actions: Vec<ActionInfo>);
    /// Resultado de ejecutar una acción en ese PC (respuesta a `run_action`, mismo
    /// `req_id`). Con `ok`, `result` es JSON como texto; si no, `code` y `message`.
    fn on_action_result(&self, desktop_id: String, req_id: String, ok: bool, result: Option<String>, code: Option<String>, message: Option<String>);
}

/// Lo que llega de los otros celulares vinculados ([`AticPhone::start_peers`]).
#[uniffi::export(with_foreign)]
pub trait PeerListener: Send + Sync {
    /// Vínculo nuevo, de cualquiera de los dos lados. Guardar `peer_json` y
    /// pasarlo a `start_peers` en los próximos arranques.
    fn on_peer_paired(&self, peer_id: String, peer_json: String, name: String);
    /// `pair_peer` no resultó (código vencido, el otro no aparece…).
    fn on_peer_pair_failed(&self, reason: String);
    fn on_peer_text(&self, peer_id: String, id: String, text: String, sent_at_ms: i64);
    fn on_peer_buzz(&self, peer_id: String, id: String, steps: Vec<BuzzStep>, sent_at_ms: i64);
    /// El otro deshizo el vínculo: olvidarlo.
    fn on_peer_unpaired(&self, peer_id: String);
    /// Llegó al otro celular lo que se mandó con ese `id`.
    fn on_peer_delivered(&self, peer_id: String, id: String);
    /// No llegó (sin conexión, no aparece): queda pendiente para reintentar.
    fn on_peer_failed(&self, peer_id: String, id: String, reason: String);
}

/// El id de un celular guardado (lo que llegó en `on_peer_paired`).
#[uniffi::export]
pub fn peer_id(peer_json: String) -> Result<String, SyncError> {
    Ok(PairedPeer::from_json(&peer_json)?.id())
}

/// Si se puede mandar como enlace: `http` o `https`, sin espacios ni
/// caracteres raros (lo mismo que revisan `open_url` y el PC).
#[uniffi::export]
pub fn is_web_url(url: String) -> bool {
    atic_sync::is_web_url(&url)
}

/// La función con que un PC anuncia que sabe recibir toques reales (`InputEvent::Touch`):
/// para saber si se pueden mandar con `input`.
#[uniffi::export]
pub fn feature_touch() -> String {
    atic_sync::feature::TOUCH.to_string()
}

/// La función con que este celular anuncia que dibuja el puntero del PC por su
/// cuenta (`on_screen_cursor`): ya va en las funciones anunciadas.
#[uniffi::export]
pub fn feature_screen_cursor() -> String {
    atic_sync::feature::SCREEN_CURSOR.to_string()
}

/// La función con que este celular ofrece su cámara (solo prendida con
/// `set_camera_enabled`; un PC que no la anuncia no la puede pedir).
#[uniffi::export]
pub fn feature_camera() -> String {
    atic_sync::feature::CAMERA.to_string()
}

/// La función con que este celular ofrece su micrófono (solo prendido con
/// `set_mic_enabled`).
#[uniffi::export]
pub fn feature_mic() -> String {
    atic_sync::feature::MIC.to_string()
}

/// La función con que este celular deja entrar el cursor del PC (solo prendida
/// con `set_cursor_in_enabled`; un PC que no la anuncia no lo manda).
#[uniffi::export]
pub fn feature_cursor_in() -> String {
    atic_sync::feature::CURSOR_IN.to_string()
}

/// La función con que un PC anuncia que acepta `list_actions` y `run_action`.
#[uniffi::export]
pub fn feature_actions() -> String {
    atic_sync::feature::ACTIONS.to_string()
}

/// La función con que un PC anuncia que acepta `fetch_path` (archivos fuera del proyecto
/// que el agente nombró). Mírala en `features` antes de ofrecer «ver archivo».
#[uniffi::export]
pub fn feature_chat_files() -> String {
    atic_sync::feature::CHAT_FILES.to_string()
}

/// La función con que un PC anuncia que acepta `list_commands`. Este celular también la
/// anuncia (ya va en las funciones anunciadas).
#[uniffi::export]
pub fn feature_commands() -> String {
    atic_sync::feature::COMMANDS.to_string()
}

/// La función con que un PC anuncia que atiende la operación `op` de `code_op`: mírala en
/// `features` antes de ofrecer el botón.
#[uniffi::export]
pub fn feature_code_op(op: String) -> String {
    atic_sync::op_feature(&op)
}

/// La función con que un PC anuncia que manda la conversación por parches
/// (`CodeEvent::Patch`) y contesta `chat_history`.
#[uniffi::export]
pub fn feature_chat_patch() -> String {
    atic_sync::feature::CHAT_PATCH.to_string()
}

/// La función con que un PC anuncia que recibe adjuntos para un agente
/// (`FileKind::Attachment` en `send_file`).
#[uniffi::export]
pub fn feature_attach_files() -> String {
    atic_sync::feature::ATTACH_FILES.to_string()
}

/// La función con que un PC anuncia que un archivo que se cortó sigue desde donde iba.
#[uniffi::export]
pub fn feature_file_resume() -> String {
    atic_sync::feature::FILE_RESUME.to_string()
}

/// La función con que este celular anuncia que entiende `EntryKind::Notice` y
/// `EntryKind::Error` en `on_agent_entries` (ya va en las funciones anunciadas): sin ella el
/// PC no los manda. No confundir con "notices", las notificaciones del celular.
#[uniffi::export]
pub fn feature_entry_notices() -> String {
    atic_sync::feature::ENTRY_NOTICES.to_string()
}

/// El id de un PC guardado (lo que llegó en `on_paired`).
#[uniffi::export]
pub fn desktop_id(desktop_json: String) -> Result<String, SyncError> {
    Ok(PairedDesktop::from_json(&desktop_json)?.id())
}

/// Clave nueva para este celular. Se guarda en almacenamiento privado de la app.
#[uniffi::export]
pub fn generate_secret_key() -> Vec<u8> {
    atic_sync::generate_secret_key().to_vec()
}

#[derive(uniffi::Object)]
pub struct AticPhone {
    // El orden importa al soltar: primero los celulares y el teléfono (cierran tareas), después el runtime.
    peers: Mutex<Option<PeerSide>>,
    phone: Phone,
    listener: Arc<dyn PhoneListener>,
    runtime: tokio::runtime::Runtime,
}

#[uniffi::export]
impl AticPhone {
    #[uniffi::constructor]
    /// `inbox_dir`: dónde quedan los archivos que mandan los PCs. `install_id`: lo
    /// que identifica a esta instalación aunque se reinstale (`ANDROID_ID`): el PC
    /// reemplaza al mismo celular en vez de sumarlo otra vez.
    pub fn new(
        secret_key: Vec<u8>,
        device_name: String,
        inbox_dir: Option<String>,
        install_id: Option<String>,
        listener: Arc<dyn PhoneListener>,
    ) -> Result<Arc<Self>, SyncError> {
        let secret_key: [u8; 32] = secret_key
            .try_into()
            .map_err(|_| SyncError::Failed("la clave debe tener 32 bytes".into()))?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("atic-sync")
            .enable_all()
            .build()?;
        let phone = runtime.block_on(Phone::start(PhoneConfig { secret_key, device_name, inbox: inbox_dir.map(Into::into), install_id: install_id.filter(|id| !id.trim().is_empty()) }))?;
        Ok(Arc::new(Self { peers: Mutex::new(None), phone, listener, runtime }))
    }

    /// Parea con el texto del QR (`atic1:...`) y queda conectado. Devuelve el
    /// id del PC. Los otros PCs siguen conectados.
    pub fn pair(&self, ticket: String) -> Result<String, SyncError> {
        let target = Target::from_ticket(&ticket)?;
        Ok(self.start(target))
    }

    /// Se conecta a un PC ya pareado (lo que llegó en `on_paired`). Devuelve su id.
    pub fn connect(&self, desktop_json: String) -> Result<String, SyncError> {
        let desktop = PairedDesktop::from_json(&desktop_json)?;
        Ok(self.start(Target::Known(desktop)))
    }

    /// Los PCs con sesión abierta ahora.
    pub fn connected(&self) -> Vec<String> {
        self.phone.connected()
    }

    /// `false` si ese PC no está conectado: la decisión no salió.
    pub fn decide(&self, desktop_id: String, agent_id: String, permission_id: String, decision: Decision) -> bool {
        self.phone.decide(&desktop_id, agent_id, permission_id, decision)
    }

    /// Contesta una pregunta del agente: una respuesta por pregunta, en orden.
    pub fn answer(&self, desktop_id: String, agent_id: String, permission_id: String, answers: Vec<String>) -> bool {
        self.phone.answer(&desktop_id, agent_id, permission_id, answers)
    }

    /// Ítems del historial del celular y lo borrado, para que ese PC sume.
    pub fn sync_clips(&self, desktop_id: String, items: Vec<ClipItem>, deleted: Vec<String>) -> bool {
        self.phone.sync_clips(&desktop_id, items, deleted)
    }

    pub fn send_clip_image(&self, desktop_id: String, id: String, mime: String, data: Vec<u8>) -> bool {
        self.phone.send_clip_image(&desktop_id, id, mime, data)
    }

    /// Borrados a todos los PCs conectados.
    pub fn delete_clips(&self, ids: Vec<String>) -> bool {
        self.phone.delete_clips(ids)
    }

    /// Borrados a un PC (los que trajo otro).
    pub fn delete_clips_on(&self, desktop_id: String, ids: Vec<String>) -> bool {
        self.phone.delete_clips_on(&desktop_id, ids)
    }

    /// Lo que suena en el celular, para la pill de los PCs. `None`: nada.
    pub fn publish_media(&self, media: Option<MediaState>, art: Option<Vec<u8>>) -> bool {
        self.phone.publish_media(media, art)
    }

    /// Pide a ese PC la imagen entera de un ítem de su historial.
    pub fn fetch_image(&self, desktop_id: String, id: String) -> bool {
        self.phone.fetch_image(&desktop_id, id)
    }

    /// Manda una imagen (PNG o JPEG) al portapapeles de los PCs conectados.
    pub fn send_image(&self, mime: String, data: Vec<u8>) -> bool {
        self.phone.send_image(mime, data)
    }

    /// Abre un enlace en el navegador de ese PC. `false` si no sabe (PC viejo)
    /// o no es `http`/`https`.
    pub fn open_url(&self, desktop_id: String, url: String) -> bool {
        self.phone.open_url(&desktop_id, url)
    }

    /// Pide a ese PC prender funciones apagadas ("prompt", "control", "remote").
    /// En el PC aparece la pregunta; contesta con `on_access_answer`. `false`
    /// si ese PC no sabe recibir el pedido (no anuncia "access").
    pub fn request_access(&self, desktop_id: String, features: Vec<String>) -> bool {
        self.phone.request_access(&desktop_id, features)
    }

    /// La foto que pidió ese PC (`on_take_photo`), en JPEG o PNG de hasta 5 MB.
    pub fn send_photo(&self, desktop_id: String, mime: String, data: Vec<u8>) -> bool {
        self.phone.send_photo(&desktop_id, mime, data)
    }

    /// Medios o detener la grabación de ese PC. `false` si no está conectado.
    pub fn command(&self, desktop_id: String, command: PcCommand) -> bool {
        self.phone.command(&desktop_id, command)
    }

    /// Habilita el control de la pantalla del celular para todos los PCs.
    pub fn set_screen_control(&self, enabled: bool) {
        self.phone.set_screen_control(enabled);
    }

    /// Habilita el control solo para ese PC (el que recibe la pantalla): a los demás se
    /// les anuncia apagado y lo que manden se descarta. `None`: para ninguno.
    pub fn set_screen_control_for(&self, desktop_id: Option<String>) {
        self.phone.set_screen_control_for(desktop_id.as_deref());
    }

    /// Ofrecer la cámara a los PCs que la piden. Apagada por defecto: no se anuncia
    /// y ningún pedido llega. Se reanuncia en vivo a los PCs conectados.
    pub fn set_camera_enabled(&self, enabled: bool) {
        self.phone.set_camera_enabled(enabled);
    }

    /// Ofrecer el micrófono a los PCs que lo piden. Apagado por defecto, como la cámara.
    pub fn set_mic_enabled(&self, enabled: bool) {
        self.phone.set_mic_enabled(enabled);
    }

    /// Dejar entrar el cursor del PC a la pantalla de este celular, sin compartirla.
    /// Apagado por defecto: no se anuncia y ningún cursor entra. Se reanuncia en
    /// vivo. Apagarla con un cursor adentro lo saca (`on_cursor_leave` acá y
    /// `CursorLeft::Denied` en el PC).
    pub fn set_cursor_in_enabled(&self, enabled: bool) {
        self.phone.set_cursor_in_enabled(enabled);
    }

    /// Tamaño en píxeles de la pantalla tal como está girada ahora, para que el
    /// PC sepa dónde cruza su cursor. Va a los PCs que anuncian "cursor_in" y
    /// queda recordado para el próximo que conecte. `false` si no vale el tamaño
    /// (fuera de 64..=16384).
    pub fn send_display(&self, width: u32, height: u32) -> bool {
        self.phone.send_display(width, height)
    }

    /// Avisarle a ese PC que su cursor salió de este celular (`reason`: el usuario
    /// tocó el celular, se bloqueó, no hay permiso…). Si era el que estaba
    /// adentro, también llega `on_cursor_leave`. `false` si la opción está
    /// apagada o ese PC no anunció "cursor_in".
    pub fn cursor_left(&self, desktop_id: String, reason: CursorLeft) -> bool {
        self.phone.cursor_left(&desktop_id, reason)
    }

    /// Cómo van la cámara y el micrófono, para ese PC: estado, lentes, linterna,
    /// zoom, resoluciones y silencio. `false` si ese PC no anunció "camera" ni
    /// "mic" (un PC viejo no conoce el mensaje) o el estado no vale.
    pub fn send_camera_state(&self, desktop_id: String, state: atic_sync::CameraStateInfo) -> bool {
        self.phone.send_camera_state(&desktop_id, state)
    }

    /// La respuesta a `on_file_offered`: aceptar el archivo (empieza a llegar) o no (no
    /// llega nada y el PC se entera). `false` si ese ofrecimiento ya no espera respuesta.
    pub fn answer_file(&self, desktop_id: String, id: String, accept: bool) -> bool {
        self.phone.answer_file(&desktop_id, &id, accept)
    }

    /// Le cuenta a ese PC qué pasó con el enlace de `on_open_url`: se abrió o el usuario
    /// dijo que no. `false` si ese PC no lo sabe recibir (no anuncia "link_result").
    pub fn url_result(&self, desktop_id: String, url: String, opened: bool) -> bool {
        self.phone.url_result(&desktop_id, url, opened)
    }

    /// El puntero o el teclado de ese PC.
    pub fn input(&self, desktop_id: String, event: InputEvent) -> bool {
        self.phone.input(&desktop_id, event)
    }

    /// Manda texto al portapapeles de los PCs conectados. `false` si no hay
    /// ninguno o es demasiado largo.
    pub fn send_clip(&self, text: String, copied_at_ms: i64) -> bool {
        self.phone.send_clip(text, copied_at_ms)
    }

    /// Llamarlo cuando Android avisa un cambio de red (`NetworkCallback`): iroh
    /// busca caminos nuevos y los PCs desconectados reintentan ya.
    pub fn network_changed(&self) {
        let _guard = self.runtime.enter();
        self.phone.network_change();
    }

    /// Lo que sabe hacer ese PC ahora (vacío sin conexión).
    pub fn features(&self, desktop_id: String) -> Vec<String> {
        self.phone.features(&desktop_id)
    }

    /// Una notificación del celular, a los PCs que las muestran. A cuántos salió.
    pub fn publish_notice(&self, notice: PhoneNotice) -> u32 {
        self.phone.publish_notice(notice) as u32
    }

    pub fn notice_removed(&self, key: String) -> u32 {
        self.phone.notice_removed(key) as u32
    }

    /// La llamada en curso (`None`: terminó), a los PCs que las muestran.
    pub fn publish_call(&self, call: Option<CallState>) -> u32 {
        self.phone.publish_call(call) as u32
    }

    /// Le escribe a un agente de ese PC.
    pub fn prompt(&self, desktop_id: String, agent_id: String, text: String) -> bool {
        self.phone.prompt(&desktop_id, agent_id, text)
    }

    /// Un mensaje con imágenes: del celular (`images`, hasta 4 y 5 MB en total;
    /// JPEG, PNG, WebP o GIF) o del historial del portapapeles de ese PC
    /// (`clip_ids`). Sin texto vale si lleva alguna. `false` si ese PC no las
    /// recibe (no anuncia "agents") o no caben.
    pub fn prompt_with(&self, desktop_id: String, agent_id: String, text: String, images: Vec<PromptImage>, clip_ids: Vec<String>) -> bool {
        self.phone.prompt_with(&desktop_id, agent_id, text, images, clip_ids)
    }

    /// Aceptar (queda revisado), abrir en el PC o detener un agente. `false` si
    /// ese PC no lo sabe (no anuncia "agents"; detener pide además "prompt").
    pub fn agent_action(&self, desktop_id: String, agent_id: String, action: AgentAction) -> bool {
        self.phone.agent_action(&desktop_id, agent_id, action)
    }

    /// Mirar en vivo un agente de ese PC; `None` para dejar de mirar.
    pub fn watch(&self, desktop_id: String, agent_id: Option<String>) -> bool {
        self.phone.watch(&desktop_id, agent_id)
    }

    /// Manda un archivo a ese PC. Devuelve el id del envío (el avance llega por
    /// `on_file_progress` y `on_file_done`), o `None` si ese PC no recibe archivos.
    pub fn send_file(
        &self,
        desktop_id: String,
        path: String,
        name: String,
        mime: String,
        kind: FileKind,
        meta: Option<String>,
    ) -> Option<String> {
        let _guard = self.runtime.enter();
        self.phone.send_file(&desktop_id, std::path::Path::new(&path), name, mime, kind, meta)
    }

    /// Pide a ese PC sus proyectos de Atic Code; llega `on_code` con `CodeEvent::Projects`.
    /// `false` si ese PC no lo sabe (no anuncia "projects").
    pub fn list_projects(&self, desktop_id: String) -> bool {
        self.phone.list_projects(&desktop_id)
    }

    /// Un chat nuevo en un proyecto (`project_id` de `ProjectInfo.id`) con su primer
    /// mensaje (texto o imágenes: sin mensaje no hay chat). `agent`: `"claude"` (o `null`)
    /// u otro de `CodeEvent::Projects.agents`; `model`: un id de `models` (`null`: el
    /// predeterminado del proyecto). Vuelve `CodeEvent::ChatCreated` con `req_id`.
    /// `false` si ese PC no lo permite (pide "projects" y "prompt").
    pub fn new_chat(
        &self,
        desktop_id: String,
        req_id: String,
        project_id: String,
        agent: Option<String>,
        model: Option<String>,
        text: String,
        images: Vec<PromptImage>,
    ) -> bool {
        self.phone.new_chat(&desktop_id, req_id, project_id, agent, model, text, images)
    }

    /// El modelo (`""`: el predeterminado) y, si no es `null`, el esfuerzo de una
    /// conversación. Se ve en `AgentCard.model`/`effort`; si no se puede, `CodeError`.
    pub fn set_model(&self, desktop_id: String, agent_id: String, model: String, effort: Option<String>) -> bool {
        self.phone.set_model(&desktop_id, agent_id, model, effort)
    }

    /// El modo de permisos (`"default"`, `"acceptEdits"`, `"plan"`, `"bypassPermissions"`;
    /// en un agente ACP, uno de sus modos). Se ve en `AgentCard.permission_mode`; si no se
    /// puede (`bypassPermissions` sin permiso en el PC), `CodeError`.
    pub fn set_mode(&self, desktop_id: String, agent_id: String, mode: String) -> bool {
        self.phone.set_mode(&desktop_id, agent_id, mode)
    }

    /// Lo que cambió en el proyecto de un agente; llega `CodeEvent::Changes`.
    pub fn list_changes(&self, desktop_id: String, agent_id: String) -> bool {
        self.phone.list_changes(&desktop_id, agent_id)
    }

    /// Baja un archivo por su ruta en el PC, también fuera del proyecto: la de una imagen o
    /// un archivo que el agente nombró en la conversación (absoluta, `~/…` o relativa a su
    /// carpeta). Vuelve `CodeEvent::FetchResult` (mismo `req_id`) y, si el PC lo permite,
    /// el archivo por `on_file_received` con `header.id == req_id`. El PC solo entrega lo que
    /// está en la carpeta del agente o que el agente le mandó nombrado en la conversación, nunca
    /// archivos sensibles, con tope de 20 MB una imagen y 4 MB lo demás. `false` si ese PC no
    /// anuncia "chat_files" (ver `feature_chat_files`) o "files", o falta la carpeta de entrada.
    pub fn fetch_path(&self, desktop_id: String, agent_id: String, path: String, req_id: String) -> bool {
        self.phone.fetch_path(&desktop_id, agent_id, path, req_id)
    }

    /// Pide los comandos con «/» y las skills de un agente; llega `CodeEvent::Commands` con el
    /// mismo `req_id`. `false` si ese PC no anuncia "commands" (ver `feature_commands`).
    pub fn list_commands(&self, desktop_id: String, agent_id: String, req_id: String) -> bool {
        self.phone.list_commands(&desktop_id, agent_id, req_id)
    }

    /// Pide una operación de Atic Code; llega `CodeEvent::CodeReply` con el mismo `req_id`.
    /// `input` es un objeto JSON como texto (hasta 1 MB). `false` si ese PC no la anuncia
    /// (ver `feature_code_op`) o algo está fuera de tope.
    pub fn code_op(&self, desktop_id: String, req_id: String, op: String, input: String) -> bool {
        self.phone.code_op(&desktop_id, req_id, op, input)
    }

    /// Pide lo anterior a `before` en la conversación que se mira (`null`: lo último); llega
    /// `CodeEvent::Page` con el mismo `req_id`. `limit` 0: el tope (200). `false` si ese PC no
    /// anuncia "chat_patch".
    pub fn chat_history(&self, desktop_id: String, agent_id: String, req_id: String, before: Option<EntryKey>, limit: u32) -> bool {
        self.phone.chat_history(&desktop_id, agent_id, req_id, before, limit)
    }

    /// Corta un archivo que va o viene de ese PC (`id`: el de `send_file`, o el `req_id` con que
    /// se pidió). Lo ya bajado se guarda y sigue al pedirlo de nuevo. `false` si no hay ninguno.
    pub fn cancel_file(&self, desktop_id: String, id: String) -> bool {
        self.phone.cancel_file(&desktop_id, &id)
    }

    /// Baja un archivo del proyecto de un agente (una ruta de la última `Changes`, de un
    /// `ArtifactReady` o de un `FileMatches`). Vuelve `CodeEvent::FetchResult` y, si se pudo, el archivo por
    /// `on_file_received` con `header.id == req_id`. `false` si ese PC no lo permite
    /// (pide "project_files" y "files") o falta la carpeta de entrada.
    pub fn fetch_file(&self, desktop_id: String, agent_id: String, rel_path: String, req_id: String) -> bool {
        self.phone.fetch_file(&desktop_id, agent_id, rel_path, req_id)
    }

    /// Busca archivos por nombre en el proyecto de un agente; llega `on_code` con
    /// `CodeEvent::FileMatches`. La consulta trae palabras separadas por espacio (todas
    /// tienen que estar en la ruta) y un token con `.` o `*.` filtra por extensión exacta
    /// (`.apk`). `false` si ese PC no lo sabe (no anuncia "project_search").
    pub fn search_files(&self, desktop_id: String, agent_id: String, query: String, req_id: String) -> bool {
        self.phone.search_files(&desktop_id, agent_id, query, req_id)
    }

    /// Pide a ese PC la lista de sus acciones; llega `on_actions` con el mismo `req_id`.
    /// `false` si ese PC no anuncia "actions" (o el `req_id` no vale).
    pub fn list_actions(&self, desktop_id: String, req_id: String) -> bool {
        self.phone.list_actions(&desktop_id, req_id)
    }

    /// Ejecuta una acción en ese PC; llega `on_action_result` con el mismo `req_id`.
    /// `input` es un objeto JSON como texto (`""` o `"{}"` si no lleva parámetros).
    /// `false` si ese PC no anuncia "actions" o algún campo está fuera de tope.
    pub fn run_action(&self, desktop_id: String, req_id: String, id: String, input: String) -> bool {
        self.phone.run_action(&desktop_id, req_id, id, input)
    }

    /// Empieza a mandar la pantalla a ese PC (lo que entrega MediaCodec en H.264, por
    /// [`AticVideo::send`]). `None` si ese PC no está conectado o no muestra video. Lo
    /// que pide el PC y el final llegan a `listener`. Para parar, soltar el `AticVideo`.
    pub fn start_screen(&self, desktop_id: String, width: u32, height: u32, rotation: u32, listener: Arc<dyn VideoListener>) -> Option<Arc<AticVideo>> {
        use atic_sync::video::{VideoControl, VideoDirection, VideoHello, VideoSource};
        let _guard = self.runtime.enter();
        let hello = VideoHello { source: VideoSource::Screen, direction: VideoDirection::Send, codec: "h264".into(), width, height, rotation, monitor: None };
        let control = listener.clone();
        let sender = self.phone.start_video(
            &desktop_id,
            hello,
            SCREEN_BITRATE,
            move |c| match c {
                VideoControl::RequestKeyframe => control.on_request_keyframe(),
                VideoControl::SetBitrate { bps } => control.on_set_bitrate(bps),
                VideoControl::SetMonitor { .. }
                | VideoControl::SetLens { .. }
                | VideoControl::SetTorch { .. }
                | VideoControl::SetZoom { .. }
                | VideoControl::SetSize { .. }
                | VideoControl::Stop => {}
            },
            move |reason| listener.on_stop(reason),
        )?;
        Some(Arc::new(AticVideo { sender }))
    }

    /// Empieza a mandar la cámara a ese PC (lo que entrega MediaCodec en H.264, por
    /// [`AticVideo::send`]). `None` si ese PC no está conectado o no anunció
    /// "camera" (la opción apagada en el PC). Los controles de cámara (lente,
    /// linterna, zoom, tamaño) y el final llegan a `listener`. Para parar, soltar
    /// el `AticVideo`.
    pub fn start_camera(&self, desktop_id: String, width: u32, height: u32, rotation: u32, listener: Arc<dyn CameraListener>) -> Option<Arc<AticVideo>> {
        use atic_sync::video::{VideoControl, VideoDirection, VideoHello, VideoSource};
        let _guard = self.runtime.enter();
        let hello = VideoHello { source: VideoSource::Camera, direction: VideoDirection::Send, codec: "h264".into(), width, height, rotation, monitor: None };
        let control = listener.clone();
        let sender = self.phone.start_video(
            &desktop_id,
            hello,
            SCREEN_BITRATE,
            move |c| match c {
                VideoControl::RequestKeyframe => control.on_request_keyframe(),
                VideoControl::SetBitrate { bps } => control.on_set_bitrate(bps),
                VideoControl::SetLens { front } => control.on_set_lens(front),
                VideoControl::SetTorch { on } => control.on_set_torch(on),
                VideoControl::SetZoom { ratio } => control.on_set_zoom(ratio),
                VideoControl::SetSize { height, fps } => control.on_set_size(height, fps),
                VideoControl::SetMonitor { .. } | VideoControl::Stop => {}
            },
            move |reason| listener.on_stop(reason),
        )?;
        Some(Arc::new(AticVideo { sender }))
    }

    /// Empieza a mandar el micrófono a ese PC (paquetes Opus por [`AticAudio::send`]).
    /// `None` si ese PC no está conectado o no anunció "mic". Lo que pide el PC
    /// (parar, silenciar) llega a `listener`. Para parar, soltar el `AticAudio`.
    pub fn start_audio(&self, desktop_id: String, listener: Arc<dyn AudioListener>) -> Option<Arc<AticAudio>> {
        use atic_sync::audio::AudioControl;
        let _guard = self.runtime.enter();
        let ctl = listener.clone();
        let sender = self.phone.start_audio(
            &desktop_id,
            move |c| match c {
                AudioControl::Stop => ctl.on_stop(),
                AudioControl::Mute { on } => ctl.on_mute(on),
            },
            move |_reason| listener.on_stop(),
        )?;
        Some(Arc::new(AticAudio { sender }))
    }

    /// Mira la pantalla de ese PC (`monitor`: cuál de las suyas; `None`, la principal), a
    /// `max_width` de ancho como mucho. Los cuadros y el
    /// final llegan a `listener`. `None` si ese PC no está conectado o no comparte su
    /// pantalla. Para dejar de mirar, soltar el `AticScreenView`.
    pub fn watch_screen(&self, desktop_id: String, max_width: u32, monitor: Option<u32>, listener: Arc<dyn ScreenWatcher>) -> Option<Arc<AticScreenView>> {
        let _guard = self.runtime.enter();
        let frames = listener.clone();
        let ready = listener.clone();
        let view = self.phone.watch_screen(
            &desktop_id,
            max_width,
            monitor,
            move |monitors, current| {
                let monitors = monitors.into_iter().map(|m| ScreenMonitor { index: m.index, width: m.width, height: m.height, primary: m.primary }).collect();
                ready.on_monitors(monitors, current)
            },
            move |frame| frames.on_frame(frame.flags, frame.pts_us, frame.data),
            move |reason| listener.on_stop(reason),
        )?;
        Some(Arc::new(AticScreenView { view }))
    }

    /// Empieza a hablar con otros celulares: escucha a los vinculados (`known_json`,
    /// lo guardado de `on_peer_paired`) y deja mandarles. `name`: cómo lo ven ellos.
    /// Llamarlo de nuevo reemplaza lo anterior.
    pub fn start_peers(&self, name: String, known_json: Vec<String>, listener: Arc<dyn PeerListener>) -> Result<(), SyncError> {
        let known = known_json.iter().map(|j| PairedPeer::from_json(j)).collect::<anyhow::Result<Vec<_>>>()?;
        let _guard = self.runtime.enter();
        let (tx, mut rx) = unbounded_channel();
        let peers = Arc::new(Peers::start(self.phone.endpoint(), name, known, tx));
        let events = listener.clone();
        self.runtime.spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    PeerEvent::Paired { peer } => events.on_peer_paired(peer.id(), peer.to_json(), peer.name),
                    PeerEvent::Text { peer_id, id, text, sent_at_ms } => events.on_peer_text(peer_id, id, text, sent_at_ms),
                    PeerEvent::Buzz { peer_id, id, steps, sent_at_ms } => events.on_peer_buzz(peer_id, id, steps, sent_at_ms),
                    PeerEvent::Unpaired { peer_id } => events.on_peer_unpaired(peer_id),
                }
            }
        });
        *lock_or_recover(&self.peers) = Some(PeerSide { peers, listener });
        Ok(())
    }

    /// Texto del QR para que otro celular se vincule con este (vale 5 minutos y una vez).
    /// Espera hasta 5 s a tener relay: llamarlo fuera del hilo principal.
    pub fn peer_ticket(&self) -> Result<String, SyncError> {
        let side = self.peer_side()?;
        Ok(self.runtime.block_on(side.peers.ticket()))
    }

    /// Cierra la ventana de vínculo sin esperar a que venza.
    pub fn cancel_peer_ticket(&self) {
        if let Ok(side) = self.peer_side() {
            side.peers.cancel_ticket();
        }
    }

    /// Se vincula con el código del otro (`aticp1:…`). El resultado llega por
    /// `on_peer_paired` u `on_peer_pair_failed`; `Err` solo si el texto no es un código.
    pub fn pair_peer(&self, ticket: String) -> Result<(), SyncError> {
        atic_sync::peer::PeerTicket::decode(&ticket)?;
        let side = self.peer_side()?;
        self.runtime.spawn(async move {
            if let Err(e) = side.peers.pair(&ticket).await {
                side.listener.on_peer_pair_failed(format!("{e:#}"));
            }
        });
        Ok(())
    }

    /// Manda un texto. Llega `on_peer_delivered` u `on_peer_failed` con ese `id`.
    /// `Err` si el texto no se puede mandar (vacío o muy largo).
    pub fn send_peer_text(&self, peer_id: String, id: String, text: String, sent_at_ms: i64) -> Result<(), SyncError> {
        check_text(&text)?;
        let side = self.peer_side()?;
        self.runtime.spawn(async move {
            let result = side.peers.send_text(&peer_id, id.clone(), text, sent_at_ms).await;
            side.report(peer_id, id, result);
        });
        Ok(())
    }

    /// Manda un zumbido. Llega `on_peer_delivered` u `on_peer_failed` con ese `id`.
    /// `Err` si el patrón no se puede mandar (vacío, muy largo o que no vibra).
    pub fn send_peer_buzz(&self, peer_id: String, id: String, steps: Vec<BuzzStep>, sent_at_ms: i64) -> Result<(), SyncError> {
        check_buzz(&steps)?;
        let side = self.peer_side()?;
        self.runtime.spawn(async move {
            let result = side.peers.send_buzz(&peer_id, id.clone(), steps, sent_at_ms).await;
            side.report(peer_id, id, result);
        });
        Ok(())
    }

    /// Olvida a ese celular y le avisa, si se puede, para que haga lo mismo.
    pub fn unpair_peer(&self, peer_id: String) {
        if let Ok(side) = self.peer_side() {
            self.runtime.spawn(async move { side.peers.unpair(&peer_id).await });
        }
    }

    pub fn disconnect(&self, desktop_id: String) {
        self.phone.disconnect(&desktop_id);
    }

    pub fn disconnect_all(&self) {
        self.phone.disconnect_all();
    }
}

/// Los celulares, después de `start_peers`.
#[derive(Clone)]
struct PeerSide {
    peers: Arc<Peers>,
    listener: Arc<dyn PeerListener>,
}

impl PeerSide {
    fn report(&self, peer_id: String, id: String, result: anyhow::Result<()>) {
        match result {
            Ok(()) => self.listener.on_peer_delivered(peer_id, id),
            Err(e) => self.listener.on_peer_failed(peer_id, id, format!("{e:#}")),
        }
    }
}

impl AticPhone {
    fn peer_side(&self) -> Result<PeerSide, SyncError> {
        lock_or_recover(&self.peers).clone().ok_or_else(|| SyncError::Failed("falta start_peers".into()))
    }

    fn start(&self, target: Target) -> String {
        let _guard = self.runtime.enter();
        let (tx, mut rx) = unbounded_channel();
        let id = self.phone.connect(target, tx);
        let listener = self.listener.clone();
        let desktop = id.clone();
        self.runtime.spawn(async move {
            while let Some(event) = rx.recv().await {
                let d = desktop.clone();
                match event {
                    PhoneEvent::Agents(agents) => listener.on_agents(d, agents),
                    PhoneEvent::Status(status) => listener.on_link(
                        d,
                        match status {
                            LinkStatus::Connecting => LinkState::Connecting,
                            LinkStatus::AwaitingApproval => LinkState::AwaitingApproval,
                            LinkStatus::Connected { desktop_name, features } => {
                                LinkState::Connected { desktop_name, features }
                            }
                            LinkStatus::Offline { reason } => LinkState::Offline { reason },
                        },
                    ),
                    PhoneEvent::Paired(desktop) => listener.on_paired(d, desktop.to_json(), desktop.name),
                    PhoneEvent::Rejected(reason) => listener.on_rejected(d, reason),
                    PhoneEvent::Clip(item) => listener.on_clip(d, item),
                    PhoneEvent::Pc(pc) => listener.on_pc(d, pc),
                    PhoneEvent::ClipHistory(items) => listener.on_clip_history(d, items),
                    PhoneEvent::Image { id, mime, data } => listener.on_image(d, id, mime, data),
                    PhoneEvent::MediaCommand(command) => listener.on_media_command(d, command),
                    PhoneEvent::ClipNeed(ids) => listener.on_clip_need(d, ids),
                    PhoneEvent::ClipDeleted(ids) => listener.on_clip_deleted(d, ids),
                    PhoneEvent::NoticeReply { key, text } => listener.on_notice_reply(d, key, text),
                    PhoneEvent::NoticeDismiss { key } => listener.on_notice_dismiss(d, key),
                    PhoneEvent::CallAction(action) => listener.on_call_action(d, action),
                    PhoneEvent::Ring(on) => listener.on_ring(d, on),
                    PhoneEvent::OpenUrl(url) => listener.on_open_url(d, url),
                    PhoneEvent::TakePhoto => listener.on_take_photo(d),
                    PhoneEvent::ControlRequested => listener.on_control_requested(d),
                    PhoneEvent::ShareScreen { open } => listener.on_share_screen(d, open),
                    PhoneEvent::ShareCamera { open, camera, mic } => listener.on_share_camera(d, open, camera, mic),
                    PhoneEvent::AccessAnswer { features, granted } => listener.on_access_answer(d, features, granted),
                    PhoneEvent::ScreenInput(event) => listener.on_screen_input(d, event),
                    PhoneEvent::CursorEnter { x, y } => listener.on_cursor_enter(d, x, y),
                    PhoneEvent::CursorLeave => listener.on_cursor_leave(d),
                    PhoneEvent::CursorInput(event) => listener.on_cursor_input(d, event),
                    PhoneEvent::ScreenCursor { x, y, visible } => listener.on_screen_cursor(d, x, y, visible),
                    PhoneEvent::AgentEntries { agent_id, entries, reset } => listener.on_agent_entries(d, agent_id, entries, reset),
                    PhoneEvent::AgentOutput { agent_id, lines, reset } => {
                        listener.on_agent_output(d, agent_id, lines, reset)
                    }
                    PhoneEvent::FileReceived { header, path } => {
                        listener.on_file_received(d, header, path.to_string_lossy().into_owned())
                    }
                    PhoneEvent::FileOffered { header } => listener.on_file_offered(d, header),
                    PhoneEvent::FileOfferClosed { id } => listener.on_file_offer_closed(d, id),
                    PhoneEvent::FileProgress { id, sent, total } => listener.on_file_progress(d, id, sent, total),
                    PhoneEvent::FileSent { id } => listener.on_file_done(d, id, None),
                    PhoneEvent::FileFailed { id, reason } => listener.on_file_done(d, id, Some(reason)),
                    PhoneEvent::FileReceiving { id, name, received, total } => {
                        listener.on_code(d, CodeEvent::FileReceiving { id, name, received, total })
                    }
                    PhoneEvent::Projects { projects, agents, models, efforts, modes, bypass } => {
                        listener.on_code(d, CodeEvent::Projects { projects, agents, models, efforts, modes, bypass })
                    }
                    PhoneEvent::ChatCreated { req_id, ok, reason, chat_key } => {
                        listener.on_code(d, CodeEvent::ChatCreated { req_id, ok, reason, chat_key })
                    }
                    PhoneEvent::Changes { agent_id, root_name, branch, files } => {
                        listener.on_code(d, CodeEvent::Changes { agent_id, root_name, branch, files })
                    }
                    PhoneEvent::FetchResult { req_id, ok, reason, size, name, mime } => {
                        listener.on_code(d, CodeEvent::FetchResult { req_id, ok, reason, size, name, mime })
                    }
                    PhoneEvent::ArtifactReady { agent_id, rel_path, size, mime } => {
                        listener.on_code(d, CodeEvent::ArtifactReady { agent_id, rel_path, size, mime })
                    }
                    PhoneEvent::FileMatches { agent_id, req_id, files, truncated } => {
                        listener.on_code(d, CodeEvent::FileMatches { agent_id, req_id, files, truncated })
                    }
                    PhoneEvent::CodeError { agent_id, reason } => listener.on_code(d, CodeEvent::CodeError { agent_id, reason }),
                    PhoneEvent::Commands { req_id, commands } => listener.on_code(d, CodeEvent::Commands { req_id, commands }),
                    PhoneEvent::CodeReply { req_id, ok, result, code, message } => {
                        listener.on_code(d, CodeEvent::CodeReply { req_id, ok, result, code, message })
                    }
                    PhoneEvent::CodePush { topic, payload } => listener.on_code(d, CodeEvent::CodePush { topic, payload }),
                    PhoneEvent::ChatPatch { patch } => listener.on_code(d, CodeEvent::Patch { patch }),
                    PhoneEvent::ChatPage { agent_id, req_id, epoch, entries, older, error } => {
                        listener.on_code(d, CodeEvent::Page { agent_id, req_id, epoch, entries, older, error })
                    }
                    PhoneEvent::FileReceiveFailed { id, name, received, total, resumable, canceled, reason } => {
                        listener.on_code(d, CodeEvent::FileReceiveFailed { id, name, received, total, resumable, canceled, reason })
                    }
                    PhoneEvent::Actions { req_id, actions } => listener.on_actions(d, req_id, actions),
                    PhoneEvent::ActionResult { req_id, ok, result, code, message } => {
                        listener.on_action_result(d, req_id, ok, result, code, message)
                    }
                }
            }
        });
        id
    }
}
