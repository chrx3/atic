//! Todo junto, como lo usa una app (la pill o el ejecutable de prueba): un
//! [`Service`] que siempre recibe (el mouse y el teclado de los equipos
//! vinculados pueden pasar a este) y, si se le dice, comparte el de aquí
//! con uno de ellos ([`Service::share`]). Los dos sentidos a la vez.
//!
//! Por cada equipo vinculado hay a lo más una sesión ([`Link`]): la abre
//! quien comparte, y si los dos se conectan a la vez se queda la que abrió el
//! equipo de id mayor (los dos eligen la misma y cierran la otra). Por ella
//! van el mouse y el teclado de aquí, las respuestas (devolver el cursor) y el
//! portapapeles.
//!
//! De qué lado está cada equipo ([`Placement`]) lo acuerdan los dos: va en el
//! saludo y en [`Msg::Layout`] cuando cambia, y gana el cambio más nuevo (con
//! empate, el del id mayor).
//!
//! Lo que pasa se avisa por [`Event`]s.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use iroh::endpoint::Connection;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::Notify;
use tokio::sync::watch;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use base64::{engine::general_purpose::STANDARD, Engine};

use crate::clip::{clip_record, files_preview, find_clip_seq, image_preview, paths_size, push_clip_record, text_preview, Clip, ClipContent, ClipEntry, ClipItemKind, ClipKind, ClipRecord, Copied, Noticed, MAX_RECOPIABLE_PNG};
use crate::files::{self, Purpose, XferMsg, XFER_CANCELLED, XFER_FAILED};
use crate::layout::{DeviceRect, Layout3, Rect, Side};
use crate::link::{Node, PairingState, Peer, Session, PAIR_ALPN};
use crate::proto::{MigrateMsg, CAP_MIGRATE, Access, caps, clean_name, clean_text, encode_frame, read_frame, read_msg, write_frame, Blocked, Button, ControlState, Incoming, Msg, Os, YieldReason, CAP_APPROACH, CAP_ASK, CAP_BLOCKED, CAP_CLIP2, CAP_CLIP_STREAM, CAP_HELD, CAP_LAYOUT2, CAP_LAYOUT3, CAP_PING, CAP_SCREEN, CAP_SCREEN_CONTROL, CAP_XFER2, CAP_YIELD};
use crate::source::{DragEdge, Grab, GrabExit};
use crate::sys;
use crate::target::{Target, LOCAL_USE_BUSY};

mod migrate;

/// Con qué equipo se comparte este mouse y teclado, y de qué lado de este está.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub peer: EndpointId,
    pub side: Side,
}

/// De qué lado de este equipo está otro y cuándo se eligió (`rev`,
/// milisegundos desde 1970; 0 si no se sabe, como lo guardado antes de que
/// se acordara). Se guarda como `{"side": "right", "rev": 123}`; también se
/// lee el formato de antes, solo el lado (`"right"`), con `rev` 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedPlacement")]
pub struct Placement {
    pub side: Side,
    pub rev: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedPlacement {
    Old(Side),
    New {
        side: Side,
        #[serde(default)]
        rev: u64,
    },
}

impl From<SavedPlacement> for Placement {
    fn from(saved: SavedPlacement) -> Self {
        match saved {
            SavedPlacement::Old(side) => Placement { side, rev: 0 },
            SavedPlacement::New { side, rev } => Placement { side, rev },
        }
    }
}

/// Por qué el cursor de este equipo volvió sin cruzar el borde (para el chip
/// de la app). La vuelta por el borde (el otro devuelve con
/// [`Msg::Back`](crate::proto::Msg::Back)) no lleva motivo: es el camino normal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnReason {
    /// Alguien usó el equipo controlado: devolvió el cursor al tiro.
    LocalUse,
    /// No se dejó entrar porque ese equipo se estaba usando hace un instante.
    Busy,
    /// El otro equipo no puede mover el mouse ni el teclado donde está el
    /// cursor (bloqueado por más de 2 s): volvió solo.
    Blocked,
    /// Se perdió la sesión (o el gancho) con el cursor afuera.
    ConnectionLost,
    /// Ctrl+Alt+Esc.
    Shortcut,
    /// Se sacudió el mouse.
    Shake,
    /// El botón «Volver».
    Button,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Otro equipo quiere vincularse: mostrar este código en esta pantalla.
    PairCode { name: String, code: String },
    /// Quedó vinculado (desde cualquiera de los dos lados).
    Paired { id: EndpointId, name: String },
    PairFailed { reason: String },
    Connected { id: EndpointId, name: String },
    Disconnected { id: EndpointId, name: String },
    /// De qué lado de este está `id` cambió por lo que dijo el otro (lo
    /// eligieron allá después que aquí): hay que guardarlo.
    PeerLayout { id: EndpointId, side: Side, rev: u64 },
    /// El documento de orden (`layout3`) cambió por lo que dijo otro equipo:
    /// hay que guardarlo.
    Layout3Changed { doc: Layout3 },
    /// El otro comparte su mouse y teclado con este equipo (lo dijo al
    /// conectarse), y ya se sabe de qué lado está: sirve para compartir de
    /// vuelta sin configurar nada.
    PeerShares { id: EndpointId, side: Side },
    /// El cursor (y el teclado) de este equipo pasó al otro.
    Away { id: EndpointId, name: String },
    /// Volvió a este equipo.
    Home,
    /// El cursor de este equipo volvió de `id` (o no pudo entrar, con
    /// [`ReturnReason::Busy`]) por `reason`. Llega además de [`Event::Home`]
    /// cuando la vuelta no fue por el borde.
    Returned { id: EndpointId, name: String, reason: ReturnReason },
    /// Alguien usó este equipo mientras `id` lo controlaba: el mouse de `id`
    /// se fue (la entrada física del dueño gana).
    Reclaimed { id: EndpointId, name: String },
    /// El mouse y el teclado del otro están (`on`) o dejaron de estar en este equipo.
    Controlled { id: EndpointId, name: String, on: bool },
    /// El punto exacto del cruce, justo después de `Away` (`arrival: false`, el
    /// cursor salió de este equipo) o de `Controlled` (`arrival: true`, entró):
    /// el lado de este equipo por donde cruzó y la altura (`along`, de 0 a 1).
    /// Sirve para dibujar el efecto donde pasó el cursor.
    Crossed { arrival: bool, side: Side, along: f64 },
    /// Llegó al portapapeles algo copiado en el otro equipo.
    Clipboard { id: EndpointId, name: String, image: bool },
    /// Se copió aquí algo que pasa del tope y no se manda (se avisa para que
    /// la UI lo diga).
    ClipboardTooBig { kind: ClipKind, size: usize },
    /// Empezaron a irse archivos al otro (copiados o arrastrados al borde).
    /// `xfer` es el id local de este envío en este proceso (el de
    /// [`Service::cancel_files`]); no es el `id` del `Offer` en el cable.
    FilesSending { xfer: u64, id: EndpointId, name: String, count: usize, bytes: u64, purpose: Purpose },
    /// Llegaron archivos del otro: `paths` son las raíces ya escritas aquí
    /// (en Descargas, o listas para pegar si se copiaron).
    FilesReceived { xfer: u64, id: EndpointId, name: String, paths: Vec<PathBuf>, purpose: Purpose },
    /// Terminaron de irse (con `xfer2`, recién tras el `Ack` del otro).
    FilesSent { xfer: u64, id: EndpointId, name: String, count: usize },
    /// Un envío falló. `xfer` es `None` si falló antes de tener id local
    /// (sin enlace, al listar lo que se manda…).
    FilesFailed { xfer: Option<u64>, reason: String },
    /// Lado que recibe: empezó a llegar un envío.
    FilesIncoming { xfer: u64, id: EndpointId, name: String, count: usize, bytes: u64, purpose: Purpose },
    /// Avance de un envío, a lo más 4 por segundo, en los dos lados:
    /// `have` son los bytes completos (escritos si `outgoing`, recibidos si
    /// no), `total` el tamaño del envío y `bps` los bytes por segundo
    /// promediados en los últimos ~2 s.
    FilesProgress { xfer: u64, outgoing: bool, have: u64, total: u64, bps: u64 },
    /// Se canceló un envío, aquí (`by_peer: false`, vía
    /// [`Service::cancel_files`]) o allá (`by_peer: true`).
    FilesCancelled { xfer: u64, outgoing: bool, by_peer: bool },
    /// Se cortó el enlace a medias y el envío se reintentará solo cuando
    /// vuelva el vínculo (solo `xfer2`; si no vuelve en 2 minutos, llega
    /// [`Event::FilesFailed`]).
    FilesPaused { xfer: u64, outgoing: bool },
    /// Algo que el usuario debería saber (sin permiso para escuchar el teclado, por ejemplo).
    Error(String),
    /// El sistema no deja mover el mouse ni el teclado donde está el cursor (`reason`; `None`:
    /// ya deja). `here`: en este equipo, que el otro controla; si no, en el otro, que este
    /// controla (lo avisó con [`Msg::Blocked`]).
    Blocked { id: EndpointId, name: String, reason: Option<Blocked>, here: bool },
    /// Un equipo vinculado pide ver esta pantalla: contestar con `Service::answer_screen(ask, ..)`.
    /// Sin respuesta en `SCREEN_ASK_TIMEOUT` se rechaza (y llega `ScreenAskGone`).
    ScreenAsked { ask: u64, id: EndpointId, name: String },
    /// El pedido `ask` ya no espera respuesta (venció o el otro se fue).
    ScreenAskGone { ask: u64 },
    /// `id` empezó (`on: true`) o dejó de ver esta pantalla. `ask` es el mismo del pedido.
    ScreenWatched { ask: u64, id: EndpointId, name: String, on: bool },
    /// `id` pide un permiso: controlar esta pantalla (la está mirando, o el pedido de verla
    /// viene junto; se da con [`Service::set_screen_control`]) o compartir el portapapeles
    /// ([`Service::set_clipboard_with`]).
    AccessAsked { id: EndpointId, name: String, what: Access },
    /// Lado que mira: lo que `id` dice de si puedo controlar su pantalla.
    ScreenControl { id: EndpointId, state: ControlState },
    /// Lado que comparte: cambió lo que `id` puede hacer con esta pantalla (On: la controla; Paused: en pausa por uso local; Off: ya no).
    ScreenControlledBy { id: EndpointId, name: String, state: ControlState },
    /// El cursor de `id` se acerca (o se alejó, `near` = 0) al borde `side` de este equipo.
    Approach { id: EndpointId, side: Side, along: f64, near: f32 },
    /// Cambió el historial del portapapeles (lista completa, lo más nuevo primero).
    ClipHistory { entries: Vec<ClipEntry> },
    /// Lo copiado `seq` llegó al portapapeles de `id` (ClipAck).
    ClipDelivered { seq: u64, id: EndpointId },
    /// Un arrastre de archivos llegó al borde hacia `id` y espera a que se
    /// suelte el botón para mandar `count` archivos (o se desarma).
    DragArmed { id: EndpointId, name: String, count: usize },
    /// El arrastre al borde se desarmó o ya se soltó: apagar la pista.
    DragDisarmed,
    /// Lo que dice el otro de un traspaso de reuniones ([`Service::migrate_send`]).
    Migrate { id: EndpointId, name: String, msg: MigrateMsg },
    /// Lado que recibe: los archivos de la reunión `item` ya están completos en
    /// `dir`, una carpeta nueva dentro de la que se abrió con
    /// [`Service::migrate_accept`].
    MigrateItemReceived { id: EndpointId, session: u64, item: String, dir: PathBuf },
    /// Avance de los archivos de una reunión, como [`Event::FilesProgress`].
    MigrateProgress { id: EndpointId, session: u64, item: String, outgoing: bool, have: u64, total: u64, bps: u64 },
    /// Lado que manda: los archivos de la reunión llegaron completos.
    MigrateItemSent { id: EndpointId, session: u64, item: String },
    /// Los archivos de la reunión no pasaron. Puede llegar después de un
    /// `Cancel` del otro (su corte a veces llega antes que su aviso).
    MigrateItemFailed { id: EndpointId, session: u64, item: String, outgoing: bool, reason: String },
}

/// Por dónde va el vínculo con otro equipo ahora.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route { Direct, Relay }

/// La ruta y la latencia del vínculo con otro equipo (`None` en cada campo
/// si todavía no se conocen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkQuality { pub route: Option<Route>, pub rtt_ms: Option<u32> }

/// Un dispositivo que no es un equipo kvm (un celular conectado por otro
/// canal) puesto en el lienzo como un rectángulo más. Es solo local: jamás
/// entra al documento de orden (`layout3`), ni al saludo ni a lo que se manda
/// a otros equipos; se junta con él únicamente al calcular las salidas del
/// gancho (ver [`Service::set_virtual`]).
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualDevice {
    pub name: String,
    /// Rectángulo en las unidades del documento (su `id` es el `EndpointId`
    /// en texto del virtual).
    pub rect: DeviceRect,
    /// Tamaño de su pantalla en píxeles, tal como está girada.
    pub size: (f64, f64),
}

/// Lo que hay que hacer «allá» en un equipo virtual, en orden. Lo recibe el
/// `sink` de [`Service::set_virtual`] fuera de todo candado: no debe bloquear.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VirtualInput {
    /// El cursor entró a su pantalla, en fracción 0..1 de su tamaño.
    Enter { x: f64, y: f64 },
    /// El cursor va a este punto, en fracción 0..1 de su pantalla.
    PointerTo { x: f64, y: f64 },
    Button { button: Button, down: bool },
    Wheel { dx: f32, dy: f32 },
    Key { hid: u16, down: bool },
    /// El cursor se fue de este equipo: soltar todo lo que quedó apretado.
    Leave,
}

/// Cada cuánto se juntan los movimientos hacia un equipo virtual: si llegan
/// más seguido que esto, sale un solo `PointerTo` con la última posición (y
/// lo pendiente se manda al vencer el plazo o antes de cualquier otro evento).
const VIRTUAL_POINTER_COALESCE: Duration = Duration::from_millis(8);

/// Cuánto se escala un movimiento del anfitrión a píxeles del virtual: el
/// lado corto del virtual dividido por 500, acotado a 0.5..4. Así el mismo
/// gesto del mouse no se siente distinto en un celular de 1080×2400 (factor
/// 2,16) que en una pantalla de 1440×900 (1,8): el recorrido en píxeles crece
/// con el tamaño de la pantalla de destino.
fn virtual_factor(size: (f64, f64)) -> f64 {
    (size.0.min(size.1) / 500.0).clamp(0.5, 4.0)
}

/// Entrada de quien mira y controla la pantalla de otro.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScreenInput {
    PointerAt { x: f64, y: f64 },
    Button { button: Button, down: bool },
    Wheel { dx: f32, dy: f32 },
    Key { hid: u16, down: bool },
}

/// Lo que se copia y pasa de esto no se manda solo (se puede arrastrar al borde).
pub const MAX_CLIP_FILES: u64 = 200 * 1024 * 1024;

/// Cuánto guarda el emisor un envío cortado a medias antes de darlo por
/// perdido (se reintenta solo si vuelve el vínculo con ese equipo).
const XFER_RESUME_WAIT: Duration = Duration::from_secs(120);
/// Cuánto recuerda el receptor un envío a medias de `xfer2` para reanudarlo
/// desde donde quedó. Pasado esto, lo parcial se borra y el envío se da por
/// fallido: un poco más que [`XFER_RESUME_WAIT`] del emisor, con margen para
/// que el corte y la vuelta calcen en los dos lados.
const XFER_KEEP_INCOMING: Duration = Duration::from_secs(3 * 60);
/// Cuánto recuerda el receptor los ids ya completados (y los cancelados):
/// si el emisor reintenta porque el `Ack` se perdió en el corte, se le
/// contesta lo mismo sin escribir ni avisar de nuevo.
const XFER_KEEP_DONE: Duration = Duration::from_secs(10 * 60);
/// Cuántos ids completados/cancelados se recuerdan como mucho.
const XFER_MAX_DONE: usize = 32;
/// Cuánto espera el emisor el `Resume` del receptor (y, tras mandar todo, el
/// `Ack`) antes de dar el intento por cortado.
const XFER_RESUME_TIMEOUT: Duration = Duration::from_secs(30);
const XFER_ACK_TIMEOUT: Duration = Duration::from_secs(30);
/// Cada cuánto va el `Progress` por el cable y el [`Event::FilesProgress`]:
/// a lo más 4 por segundo por envío.
const XFER_PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// Cuánto espera un pedido de ver esta pantalla sin que nadie lo conteste
/// (ver [`Event::ScreenAsked`]).
pub const SCREEN_ASK_TIMEOUT: Duration = Duration::from_secs(30);

/// Cada cuánto se reintenta la conexión con el equipo con que se comparte.
const RETRY: Duration = Duration::from_secs(3);
/// Cuántas respuestas del receptor de un envío esperan su turno, como mucho.
const XFER_REPLIES: usize = 16;
/// Cuántos mensajes leídos de la sesión esperan su turno, como mucho.
const SESSION_QUEUE: usize = 8;
/// Con el cursor en el otro, cada cuánto se le pregunta si sigue ahí, y
/// cuánto sin oír nada antes de devolverle el mouse y el teclado a este.
const PING_EVERY: Duration = Duration::from_secs(1);
const PING_LOST: Duration = Duration::from_secs(3);
/// Sin el cursor allá, cada cuántas vueltas de [`PING_EVERY`] se pregunta, y
/// cuántas preguntas seguidas sin oír nada dan la sesión por muerta.
const IDLE_PING_ROUNDS: u32 = 10;
const IDLE_PING_MISSED: u32 = 3;
/// Cada cuánto el vigilante mira si el cursor que está en el otro sigue bien allá.
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// Hueco máximo, en unidades del documento, entre dos rectángulos para que
/// compartan un borde por el que se puede cruzar.
const EDGE_TOLERANCE: f64 = 4.0;
/// Con qué se cierra la sesión que sobra o la del equipo que dejó de contestar.
const CLOSE_DUPLICATE: u32 = 4;
const CLOSE_SILENT: u32 = 5;
const CLOSE_SCREEN_STOP: u32 = 6;

pub struct Service {
    shared: Arc<Shared>,
}

struct Shared {
    node: Arc<Node>,
    events: UnboundedSender<Event>,
    links: Mutex<HashMap<EndpointId, Link>>,
    next_link: AtomicU64,
    share: Mutex<Option<Share>>,
    /// Los equipos con que se comparte, en orden de agregado. El primero es
    /// el de `share` (para quien aún usa el modelo de uno solo).
    share_peers: Mutex<Vec<EndpointId>>,
    /// El documento de orden completo; vacío si nadie lo puso todavía (en
    /// ese caso se deriva de los `Placement` viejos).
    layout3_doc: Mutex<Layout3>,
    connectors: Mutex<HashMap<EndpointId, JoinHandle<()>>>,
    grab: OnceLock<Arc<Grab>>,
    /// Por dónde salió el cursor, mientras está en el otro equipo.
    cross: Mutex<Option<Cross>>,
    clip: Arc<Clip>,
    clipboard: AtomicBool,
    /// De qué lado de este está cada equipo, como lo acordaron.
    layouts: Mutex<HashMap<EndpointId, Placement>>,
    /// Lo que dice un equipo de una versión anterior (que no puede adoptar el
    /// lado de aquí) cuando no coincide: de qué lado de este dice estar.
    claims: Mutex<HashMap<EndpointId, Side>>,
    /// El mouse de otro equipo está en este: mientras tanto el cursor de aquí
    /// no cruza, porque el mouse que mueve el otro llega inyectado y el borde
    /// lo atendería como si fuera el de este (el cursor "volvería" dos veces).
    controlled_by_peer: AtomicBool,
    /// Cuándo se usó este equipo localmente por última vez (lo anota el gancho
    /// vía [`Grab::on_local_use`](crate::source::Grab::on_local_use)): si fue
    /// hace menos de 1,5 s, un `Enter` se rechaza (`Busy`).
    last_local_use: Mutex<Option<Instant>>,
    /// Aviso a las sesiones de que hubo uso local: la que controla este equipo
    /// cede el cursor al tiro ([`Msg::Yield`](crate::proto::Msg::Yield)). Es un
    /// contador en un `watch`: cada sesión ve cada aviso aunque llegue mientras
    /// atiende un mensaje (con `Notify` despertaba a una sola, quizá la que no
    /// controla, y el aviso se perdía).
    local_use: watch::Sender<u64>,
    /// Ya se intentó instalar el gancho solo para vigilar el uso local y
    /// falló (p. ej. sin permiso): no insistir en cada sesión controlada.
    local_watch_failed: AtomicBool,
    /// Desde cuándo el equipo con que se comparte avisa estar bloqueado con
    /// el cursor allá: pasados 2 s, el cursor vuelve solo.
    peer_blocked: Mutex<Option<(EndpointId, Instant)>>,
    /// El número de cada pedido de ver esta pantalla va creciendo.
    next_screen_ask: AtomicU64,
    /// Quién comparte esta pantalla; sin él, todo pedido se rechaza.
    screen_handler: Mutex<Option<Arc<atic_sync::video::ScreenHandler>>>,
    /// Los pedidos de pantalla que esperan respuesta, por su número.
    screen_asks: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    /// Quién está mirando esta pantalla ahora, por el número del pedido.
    watching: Mutex<HashMap<u64, (EndpointId, Connection)>>,
    /// Si quien mira la pantalla de cada equipo la puede controlar (el
    /// permiso lo pone la app, por equipo; nunca se hereda del de ver).
    screen_control_allowed: Mutex<HashMap<EndpointId, bool>>,
    /// Con quién se comparte el portapapeles, si es distinto de lo que vale para todos (`clipboard`).
    clipboard_with: Mutex<HashMap<EndpointId, bool>>,
    /// El monitor que se le comparte a cada equipo que mira esta pantalla.
    screen_areas: Mutex<HashMap<EndpointId, Rect>>,
    /// El último estado de control que se le mandó a cada equipo que mira
    /// esta pantalla (lado que comparte).
    control_sent: Mutex<HashMap<EndpointId, ControlState>>,
    /// El último estado de control que dijo cada equipo cuya pantalla se
    /// mira (lado que mira): al caerse el vínculo hay que avisar `Off`.
    control_received: Mutex<HashMap<EndpointId, ControlState>>,
    /// Aviso a las sesiones de que cambió el estado de control de pantalla
    /// de algún equipo: cada sesión pone o quita el área en su `Target`.
    screen_control_watch: watch::Sender<u64>,
    /// Si el gancho quedó vigilando el uso local por el último aviso que se
    /// le dio (para no prenderlo y apagarlo en cada recalculo).
    watch_local_on: AtomicBool,
    /// Equipos en pausa con la reanudación ya agendada: el uso local llega
    /// muchas veces por segundo y basta una espera por equipo.
    control_resume: Mutex<HashSet<EndpointId>>,
    /// El id local de cada envío de archivos en este proceso (el de los
    /// eventos `Files*` y de [`Service::cancel_files`]): va creciendo y no se
    /// repite entre envíos que se mandan y que llegan. Distinto del `id` del
    /// `Offer` en el cable (`xfer2`).
    next_xfer: AtomicU64,
    /// Los envíos en curso (mandando, llegando o pausados esperando volver a
    /// conectarse), por su id local: cancelar es marcar su señal.
    xfers: Mutex<HashMap<u64, XferHandle>>,
    /// Lo que un receptor alcanzó a escribir de un envío `xfer2` cortado a
    /// medias, por (equipo, id del cable): si el emisor reintenta el mismo
    /// envío dentro del plazo, se sigue desde ahí.
    incoming_partial: Mutex<HashMap<(EndpointId, u64), PartialIncoming>>,
    /// Los entrantes `xfer2` activos ahora, por (equipo, id del cable), con
    /// su señal de interrupción: si llega el mismo `Offer` cuando la tarea
    /// anterior todavía no notó el corte, el intento nuevo interrumpe al
    /// anterior (que guarda su parcial) y sigue desde ahí, sin duplicar
    /// archivos.
    incoming_active: Mutex<HashMap<(EndpointId, u64), CancelSignal>>,
    /// Los envíos `xfer2` ya completados aquí, en orden de llegada: si el
    /// emisor reintenta porque el `Ack` se perdió, se le contesta
    /// `Resume`/`Ack` con el total sin escribir ni avisar de nuevo.
    incoming_done: Mutex<Vec<((EndpointId, u64), DoneIncoming)>>,
    /// Los envíos `xfer2` cancelados aquí (también los pausados): si el
    /// emisor reintenta, se le contesta que se canceló.
    incoming_cancelled: Mutex<Vec<((EndpointId, u64), Instant)>>,
    /// Los últimos copiados (a lo más 5, lo más nuevo primero), con su
    /// contenido para volver a copiarlos.
    clip_history: Mutex<Vec<ClipRecord>>,
    /// El próximo número de copia local: parte en la hora actual (ms).
    clip_seq: AtomicU64,
    /// El último `ClipMeta` de cada equipo, esperando su contenido (texto o
    /// imagen por mensajes o imagen por su corriente). Los archivos copiados
    /// llevan su `seq` dentro del `Offer`, así que no necesitan uno aparte.
    clip_pending: Mutex<HashMap<EndpointId, PendingClip>>,
    /// Los archivos de un arrastre armado al borde, esperando a que se suelte.
    drag_pending: Mutex<Option<(EndpointId, Vec<PathBuf>)>>,
    /// La recolección de archivos de un arrastre en curso (época, equipo y
    /// resultado): si se suelta antes de que termine, se espera este canal
    /// y se manda lo que junte, en vez de no mandar nada sin avisar.
    drag_collecting: Mutex<Option<(u64, EndpointId, oneshot::Receiver<Vec<PathBuf>>)>>,
    /// Generación del arrastre armado: al desarmar o soltar sube, así lo que
    /// un armado ya apagado alcanzó a juntar no queda pendiente.
    drag_epoch: AtomicU64,
    /// Los equipos virtuales puestos en este lienzo (solo locales, jamás en
    /// el documento compartido): id, rectángulo, tamaño, sink y la cuenta de
    /// dónde va el cursor «allá» (el virtual no sabe de bordes).
    virtuals: Mutex<HashMap<EndpointId, Arc<VirtualEntry>>>,
    /// El traspaso de reuniones: puertas, filas y cancelados.
    migrate: Mutex<migrate::State>,
}

/// Un equipo virtual puesto y su sink.
struct VirtualEntry {
    device: VirtualDevice,
    sink: Option<Arc<dyn Fn(VirtualInput) + Send + Sync>>,
    runtime: Mutex<VirtualRuntime>,
}

/// La cuenta del cursor en un equipo virtual: su posición en píxeles de la
/// pantalla del virtual, por dónde entró y qué quedó apretado allá.
struct VirtualRuntime {
    pos: (f64, f64),
    entered: bool,
    leave_sent: bool,
    /// Lado del rectángulo del virtual (en el lienzo) por donde entró.
    entry_side: Side,
    /// Lado de este equipo por donde salió (para dibujar su regreso).
    exit_side: Side,
    buttons: HashSet<Button>,
    keys: HashSet<u16>,
    /// `PointerTo` pendiente por juntar (normalizado), y desde cuándo.
    pending: Option<(f64, f64)>,
    pending_since: Option<Instant>,
    /// Ya se quitó (o se está cambiando) este virtual y su vuelta va por el
    /// canal del `Grab`: la bomba lo saca del mapa al procesar el `Leave`,
    /// en orden con lo que ya venía encolado. Mientras tanto no cuenta como
    /// puesto (ni en `virtuals()` ni en las salidas).
    gone: bool,
    /// El virtual que lo reemplaza, si se cambió con el cursor allá: la
    /// bomba lo pone en el mapa al procesar el `Leave` del anterior.
    replacement: Option<Arc<VirtualEntry>>,
}

impl Default for VirtualRuntime {
    fn default() -> Self {
        Self {
            pos: (0.0, 0.0),
            entered: false,
            leave_sent: false,
            entry_side: Side::Left,
            exit_side: Side::Right,
            buttons: HashSet::new(),
            keys: HashSet::new(),
            pending: None,
            pending_since: None,
            gone: false,
            replacement: None,
        }
    }
}

/// Un envío en curso y su señal de cancelación local (la que aprieta
/// [`Service::cancel_files`]), con el equipo contraparte (para terminar
/// justo los suyos en [`Service::forget`]).
struct XferHandle {
    cancel: CancelSignal,
    peer: EndpointId,
    /// Si es de un traspaso de reuniones: cuál, y si sale de aquí.
    migrate: Option<(u64, bool)>,
}

/// Un envío `xfer2` ya completado en este receptor: lo que hace falta para
/// contestarle a un reintento del emisor sin volver a escribir nada.
struct DoneIncoming {
    entries: Vec<files::Entry>,
    purpose: Purpose,
    expires: Instant,
}

/// Lo que quedó escrito de un envío recibido a medias (`xfer2`): la carpeta
/// base, el renombre de cada raíz y los bytes completos contiguos, para
/// seguir escribiendo donde quedó si vuelve el mismo envío.
struct PartialIncoming {
    entries: Vec<files::Entry>,
    purpose: Purpose,
    base: PathBuf,
    renames: Vec<(String, String)>,
    roots: Vec<PathBuf>,
    have: u64,
    /// El id local ya anunciado con `FilesIncoming`: se reusa al reanudar.
    local_xfer: u64,
    expires: Instant,
    /// Si es de un traspaso de reuniones.
    tag: Option<migrate::Tag>,
}

/// Si `(peer, wire)` ya terminó aquí (mismo contenido), dentro del plazo.
fn done_lookup(shared: &Shared, key: &(EndpointId, u64), entries: &[files::Entry], purpose: Purpose) -> bool {
    let mut done = lock(&shared.incoming_done);
    let now = Instant::now();
    done.retain(|(_, d)| d.expires > now);
    done.iter().any(|(k, d)| k == key && d.entries == entries && d.purpose == purpose)
}

/// Anota `(peer, wire)` como completado, con tope de cantidad (lo más viejo
/// se olvida primero).
fn done_remember(shared: &Shared, key: (EndpointId, u64), record: DoneIncoming) {
    let mut done = lock(&shared.incoming_done);
    let now = Instant::now();
    done.retain(|(_, d)| d.expires > now);
    done.retain(|(k, _)| *k != key);
    done.push((key, record));
    while done.len() > XFER_MAX_DONE {
        done.remove(0);
    }
}

/// Si `(peer, wire)` se canceló aquí hace poco: hay que contestarle eso a un
/// reintento del emisor.
fn cancelled_lookup(shared: &Shared, key: &(EndpointId, u64)) -> bool {
    let mut cancelled = lock(&shared.incoming_cancelled);
    let now = Instant::now();
    cancelled.retain(|(_, expires)| *expires > now);
    cancelled.iter().any(|(k, _)| k == key)
}

/// Anota `(peer, wire)` como cancelado aquí, con tope de cantidad.
fn cancelled_remember(shared: &Shared, key: (EndpointId, u64)) {
    let mut cancelled = lock(&shared.incoming_cancelled);
    let now = Instant::now();
    cancelled.retain(|(_, expires)| *expires > now);
    cancelled.retain(|(k, _)| *k != key);
    cancelled.push((key, now + XFER_KEEP_DONE));
    while cancelled.len() > XFER_MAX_DONE {
        cancelled.remove(0);
    }
}

/// El reloj de la pausa de un envío que sale: desde cuándo está pausado y si
/// ya se avisó. Cuando un intento avanza (el receptor confirmó más bytes que
/// la vez anterior), ambos se reinician: un segundo corte, mucho después, no
/// debe fallar al tiro ni quedarse sin avisar la pausa.
struct PauseTracker {
    since: Option<Instant>,
    announced: bool,
    last_have: u64,
}

impl PauseTracker {
    fn new() -> Self {
        Self { since: None, announced: false, last_have: 0 }
    }

    /// Anota un corte con `have` bytes confirmados hasta aquí. Devuelve
    /// `true` si hay que avisar `FilesPaused` ahora. `resumed`: el intento alcanzó a
    /// retomar el envío (ya se mostró avanzando), así que este corte se avisa aunque no
    /// haya pasado de donde iba; el plazo, en cambio, solo se reinicia si avanzó.
    fn al_cortarse(&mut self, have: u64, resumed: bool, now: Instant) -> bool {
        if resumed {
            self.announced = false;
        }
        if have > self.last_have {
            self.last_have = have;
            self.since = None;
            self.announced = false;
        }
        if self.since.is_none() {
            self.since = Some(now);
        }
        let announce = !self.announced;
        self.announced = true;
        announce
    }

    fn vencio(&self, now: Instant, wait: Duration) -> bool {
        self.since.is_some_and(|since| now >= since + wait)
    }
}

/// La señal de cancelación de UN envío: al marcarse, quien manda o recibe el
/// envío lo nota al tiro (incluso dormido esperando al otro).
#[derive(Clone)]
struct CancelSignal {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelSignal {
    fn new() -> Self {
        Self { flag: Arc::new(AtomicBool::new(false)), notify: Arc::new(Notify::new()) }
    }

    fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// Espera hasta que se cancele. Segura aunque se cree de nuevo en cada
    /// vuelta de un `select!`: se mira la marca antes y después de anotarse.
    async fn wait(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// El ritmo de un envío: cuándo toca avisar el avance (a lo más cada
/// [`XFER_PROGRESS_EVERY`]) y los bytes por segundo promediados en ~2 s.
struct ProgressMeter {
    samples: std::collections::VecDeque<(Instant, u64)>,
    last_emit: Option<Instant>,
}

impl ProgressMeter {
    fn new(have: u64) -> Self {
        Self { samples: std::collections::VecDeque::from([(Instant::now(), have)]), last_emit: None }
    }

    /// Si toca avisar ahora: el primero siempre, después cada
    /// [`XFER_PROGRESS_EVERY`], y el final (`have == total`) también.
    fn due(&self, now: Instant, have: u64, total: u64) -> bool {
        have >= total || self.last_emit.is_none_or(|at| now.duration_since(at) >= XFER_PROGRESS_EVERY)
    }

    /// Anota el aviso dado y devuelve los bytes por segundo de los últimos ~2 s.
    fn mark(&mut self, now: Instant, have: u64) -> u64 {
        self.last_emit = Some(now);
        self.samples.push_back((now, have));
        // Queda una muestra ancla de hace ~2 s (la última que quedó fuera).
        while self.samples.len() >= 2 && self.samples[1].0 + Duration::from_secs(2) <= now {
            self.samples.pop_front();
        }
        let (t0, h0) = *self.samples.front().unwrap();
        let secs = now.duration_since(t0).as_secs_f64();
        if secs <= 0.0 {
            0
        } else {
            ((have.saturating_sub(h0)) as f64 / secs) as u64
        }
    }
}

/// Lo que anunció un `ClipMeta` y todavía no llegó (o no llegó el aviso).
#[derive(Clone, Copy, Debug)]
struct PendingClip {
    seq: u64,
    kind: ClipItemKind,
    size: u64,
    ts: u64,
}

/// La sesión por la que se le mandan cosas a un equipo.
struct Link {
    id: u64,
    tx: UnboundedSender<Msg>,
    conn: Connection,
    /// La abrió este equipo.
    outgoing: bool,
    /// El otro entiende [`Msg::Layout`].
    layout2: bool,
    /// El otro entiende [`Msg::Layout3`] y [`Msg::Exit`].
    layout3: bool,
    /// El otro manda y entiende [`Msg::Held`]: confirma cuando tiene el cursor.
    held: bool,
    /// El otro manda y entiende las imágenes del portapapeles por su propia corriente.
    clip_stream: bool,
    /// El otro manda y entiende `ClipMeta`/`ClipAck` del portapapeles.
    clip2: bool,
    /// El otro sirve su pantalla por `atic/video/2`.
    screen: bool,
    /// El otro mira y controla pantallas ajenas ([`Msg::PointerAt`], [`Msg::Control`]).
    screen_control: bool,
    /// Entiende [`Msg::Ask`] y [`Msg::Grants`].
    ask: bool,
    /// El otro comparte su portapapeles con este (lo dice con [`Msg::Grants`]; uno de antes no
    /// lo dice y se supone que sí).
    shares_clipboard: bool,
    /// El otro entiende [`Msg::Approach`]: se le avisa cuando este cursor se acerca a su borde.
    approach: bool,
    /// El otro manda y entiende el protocolo de archivos `xfer2`.
    xfer2: bool,
    /// El otro entiende el traspaso de reuniones ([`CAP_MIGRATE`], con `xfer2`).
    migrate: bool,
}

/// Por qué sesión salió el cursor hacia el otro equipo y qué se ha oído de allá desde entonces.
struct Cross {
    /// El equipo donde está el cursor (puede ser un salto más allá del
    /// primero en una cadena).
    peer: EndpointId,
    link: u64,
    since: Instant,
    /// La última confirmación ([`Msg::Held`]) de esa sesión.
    held: Option<Instant>,
    /// Por qué lado de este equipo salió el cursor (para dibujar su regreso).
    side: Side,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Los equipos con que se comparte: la lista de [`Service::set_share`] más,
/// por compatibilidad, el `share` viejo de uno solo si no está en la lista.
fn share_peers_of(shared: &Shared) -> Vec<EndpointId> {
    let mut peers = lock(&shared.share_peers).clone();
    if let Some(share) = *lock(&shared.share) {
        if !peers.contains(&share.peer) {
            peers.insert(0, share.peer);
        }
    }
    peers
}

/// De qué lado de este está `peer`, según lo que haya más a mano (el compartido
/// viejo, el `Placement` acordado o el documento); `Right` si nada se sabe.
fn side_for_peer(shared: &Shared, peer: EndpointId) -> Side {
    if let Some(share) = *lock(&shared.share) {
        if share.peer == peer {
            return share.side;
        }
    }
    if let Some(placement) = lock(&shared.layouts).get(&peer).copied() {
        return placement.side;
    }
    let doc = current_doc(shared);
    crate::layout::to_side(&doc, &shared.node.id().to_string(), &peer.to_string()).unwrap_or(Side::Right)
}

/// El documento vigente: el guardado, o derivado de los `Placement` viejos
/// (con [`crate::layout::from_placements`]) si todavía no hay ninguno.
fn current_doc(shared: &Shared) -> Layout3 {
    let stored = lock(&shared.layout3_doc).clone();
    if !stored.devices.is_empty() {
        return stored;
    }
    let mut placements: Vec<(String, Side)> = lock(&shared.layouts)
        .iter()
        .map(|(peer, placement)| (peer.to_string(), placement.side))
        .collect();
    if placements.is_empty() {
        return stored;
    }
    placements.sort_by(|a, b| a.0.cmp(&b.0));
    crate::layout::from_placements(&shared.node.id().to_string(), &sys::screens(), &placements)
}

/// Deja el `share` viejo apuntando al primero de la lista (o a ninguno).
fn sync_legacy_share(shared: &Shared) {
    let peers = lock(&shared.share_peers).clone();
    let first = peers.first().copied();
    if let Some(peer) = first {
        let side = side_for_peer(shared, peer);
        *lock(&shared.share) = Some(Share { peer, side });
    } else {
        *lock(&shared.share) = None;
    }
}

fn spawn_connector(shared: &Arc<Shared>, peer: EndpointId) {
    let mut connectors = lock(&shared.connectors);
    if !connectors.contains_key(&peer) {
        connectors.insert(peer, tokio::spawn(connect_loop(shared.clone(), peer)));
    }
}

/// Un intento de abrir la sesión con `peer` sin compartir el mouse (para
/// reanudar un envío pausado): en su propia tarea, y avisa por el canal
/// devuelto cuando terminó de intentarlo. Función síncrona que spawnea,
/// para no meter el futuro de `run_session` dentro del de `run_outgoing`.
fn spawn_reconnect_attempt(shared: Arc<Shared>, peer: EndpointId) -> oneshot::Receiver<()> {
    let (done_tx, done_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        if let Ok(session) = shared.node.connect(peer, hello(&shared, peer)).await {
            tokio::spawn(run_session(shared.clone(), peer, session, true));
        }
        let _ = done_tx.send(());
    });
    done_rx
}

fn abort_connector(shared: &Shared, peer: &EndpointId) {
    if let Some(task) = lock(&shared.connectors).remove(peer) {
        task.abort();
    }
}

fn abort_all_connectors(shared: &Shared) {
    for (_, task) in lock(&shared.connectors).drain() {
        task.abort();
    }
}

/// Pega `peer` al lado dicho en el documento guardado (lo crea desde los
/// `Placement` si faltaba) y devuelve el documento ya guardado.
fn peg_doc_from_placement(shared: &Shared, peer: EndpointId, side: Side, rev: u64) -> Layout3 {
    let base = current_doc(shared);
    let mut doc = crate::layout::place_beside(&base, &shared.node.id().to_string(), &peer.to_string(), side, &sys::screens());
    doc.rev = doc.rev.max(rev);
    *lock(&shared.layout3_doc) = doc.clone();
    doc
}

/// Refleja en los `Placement` lo que el documento dice de cada equipo (para
/// los vínculos viejos) y avisa `PeerLayout` si `avisar` y cambió el lado.
fn sync_placements_from_doc(shared: &Shared, doc: &Layout3, avisar: bool) {
    let me = shared.node.id();
    for device in &doc.devices {
        let Ok(peer) = device.id.parse::<EndpointId>() else { continue };
        if peer == me {
            continue;
        }
        let Some(side) = crate::layout::to_side(doc, &me.to_string(), &device.id) else { continue };
        let placement = {
            let mut layouts = lock(&shared.layouts);
            let prev = layouts.get(&peer).copied();
            match prev {
                None => {
                    let placement = Placement { side, rev: doc.rev };
                    layouts.insert(peer, placement);
                    Some(placement)
                }
                Some(prev) if prev.side != side && doc.rev >= prev.rev => {
                    let placement = Placement { side, rev: doc.rev };
                    layouts.insert(peer, placement);
                    Some(placement)
                }
                Some(_) => None,
            }
        };
        if let Some(placement) = placement {
            follow_side(shared, peer, side);
            if avisar {
                let _ = shared.events.send(Event::PeerLayout { id: peer, side, rev: placement.rev });
            }
            send_layout(shared, peer, placement);
        }
    }
}

/// Manda el documento a todos los vínculos capaces, salvo `except` si viene.
fn send_layout3_to_capable(shared: &Shared, doc: &Layout3, except: Option<EndpointId>) {
    let targets: Vec<UnboundedSender<Msg>> = lock(&shared.links)
        .iter()
        .filter(|(peer, link)| link.layout3 && except.is_none_or(|e| **peer != e))
        .map(|(_, link)| link.tx.clone())
        .collect();
    for tx in targets {
        let _ = tx.send(Msg::Layout3 { doc: doc.clone() });
    }
}

/// Le dice a `peer` el orden acordado: el documento si lo entiende; si no, su
/// lado (`Msg::Layout` como hoy).
fn send_placement_or_doc(shared: &Shared, peer: EndpointId, placement: Placement) {
    let capable = lock(&shared.links).get(&peer).is_some_and(|l| l.layout3);
    if capable {
        let doc = current_doc(shared);
        if !doc.devices.is_empty() {
            if let Some(link) = lock(&shared.links).get(&peer) {
                let _ = link.tx.send(Msg::Layout3 { doc });
            }
            return;
        }
    }
    send_layout(shared, peer, placement);
}

/// Lo que dijo `from` por `layout3`: si gana (rev mayor; empate, el id mayor),
/// se adopta lo que trae y se conservan los equipos propios que no trae; se
/// reenvía a los demás vínculos capaces cuando algo cambió aquí, para que una
/// cadena A–B–C se entere sin bucles (un documento igual al que llegó no se
/// devuelve a quien lo mandó). Si pierde, se le devuelve el de aquí.
fn heard_layout3(shared: &Arc<Shared>, from: EndpointId, incoming: Layout3) {
    if incoming.devices.is_empty() {
        if lock(&shared.layout3_doc).devices.is_empty() {
            *lock(&shared.layout3_doc) = incoming;
        }
        return;
    }
    let ours = current_doc(shared);
    if incoming == ours {
        return;
    }
    let own = shared.node.id();
    let incoming_wins = incoming.rev > ours.rev || (incoming.rev == ours.rev && from > own);
    if !incoming_wins {
        if let Some(link) = lock(&shared.links).get(&from).filter(|l| l.layout3) {
            let _ = link.tx.send(Msg::Layout3 { doc: ours });
        }
        return;
    }
    let merged = crate::layout::merge_layouts(&ours, &incoming);
    if merged == ours {
        return;
    }
    *lock(&shared.layout3_doc) = merged.clone();
    sync_placements_from_doc(shared, &merged, true);
    let _ = shared.events.send(Event::Layout3Changed { doc: merged.clone() });
    // A quien lo mandó solo si la fusión es más de lo que él traía (equipos
    // propios que él no tenía); a los demás, siempre que algo cambió aquí.
    let except = if merged == incoming { Some(from) } else { None };
    send_layout3_to_capable(shared, &merged, except);
    refresh_grab_exits(shared);
}

/// El virtual puesto con ese id, si hay.
fn virtual_entry(shared: &Shared, id: EndpointId) -> Option<Arc<VirtualEntry>> {
    lock(&shared.virtuals).get(&id).cloned()
}

/// Si `id` es un equipo virtual puesto ahora (solo local).
fn is_virtual(shared: &Shared, id: EndpointId) -> bool {
    lock(&shared.virtuals).contains_key(&id)
}

/// El nombre como se muestra en los eventos: el del virtual si lo es; si no,
/// el del equipo vinculado del `Node` (como hasta ahora).
fn peer_name(shared: &Shared, peer: EndpointId) -> String {
    if let Some(entry) = virtual_entry(shared, peer) {
        return entry.device.name.clone();
    }
    shared.node.peer(&peer).map(|p| p.name).unwrap_or_default()
}

/// Los virtuales puestos, con su `EndpointId` (los marcados como idos
/// mientras su vuelta va por la bomba ya no cuentan).
fn virtuals_snapshot(shared: &Shared) -> Vec<(EndpointId, VirtualDevice)> {
    lock(&shared.virtuals)
        .iter()
        .filter(|(_, entry)| !lock(&entry.runtime).gone)
        .map(|(id, entry)| (*id, entry.device.clone()))
        .collect()
}

/// Si hay al menos un virtual puesto (sin contar a los que ya se quitaron y
/// esperan su turno en la bomba).
fn has_virtuals(shared: &Shared) -> bool {
    lock(&shared.virtuals).values().any(|entry| !lock(&entry.runtime).gone)
}

/// Si el cursor está ahora en el virtual `id` según el `Grab` (aunque la
/// bomba aún no haya procesado el `Enter`).
fn virtual_cursor_there(shared: &Shared, id: EndpointId) -> bool {
    shared.grab.get().is_some_and(|grab| {
        grab.is_remote() && (grab.remote_peer() == Some(id) || lock(&shared.cross).as_ref().is_some_and(|c| c.peer == id))
    })
}

/// Si a ese virtual todavía le falta su `Leave`: el cursor está allá, o ya
/// volvió y la bomba no lo procesa aún. Sacarlo del mapa en ese momento
/// dejaría al celular creyendo que el cursor sigue adentro.
fn virtual_leave_pending(shared: &Shared, id: EndpointId) -> bool {
    let Some(entry) = virtual_entry(shared, id) else { return false };
    let waiting = {
        let rt = lock(&entry.runtime);
        rt.gone || (rt.entered && !rt.leave_sent)
    };
    waiting || virtual_cursor_there(shared, id)
}

/// Marca un virtual como ido y trae el cursor si está allá: la bomba lo saca
/// al procesar el `Leave` y pone `replacement` (el último que se pidió).
fn retire_virtual(shared: &Shared, id: EndpointId, replacement: Option<Arc<VirtualEntry>>) {
    if let Some(entry) = virtual_entry(shared, id) {
        let mut rt = lock(&entry.runtime);
        rt.gone = true;
        rt.replacement = replacement;
    }
    if virtual_cursor_there(shared, id) {
        if let Some(grab) = shared.grab.get() {
            grab.recall_with(ReturnReason::ConnectionLost);
        }
    }
}

/// El documento de aquí más los rectángulos virtuales, solo para calcular
/// aristas y cruces en este equipo: este documento ampliado jamás se guarda
/// en `layout3_doc` ni se manda a ningún equipo.
fn augmented_doc(shared: &Shared) -> Layout3 {
    let mut doc = current_doc(shared);
    let virtuales = virtuals_snapshot(shared);
    if virtuales.is_empty() {
        return doc;
    }
    if doc.devices.is_empty() {
        // Sin documento guardado, este equipo va en sus pantallas (o en una
        // de 1920×1080 si el sistema no reporta ninguna, como en los tests).
        let r = sys::screens().bounds().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 });
        doc.devices.push(DeviceRect { id: shared.node.id().to_string(), x: r.x, y: r.y, w: r.w, h: r.h, rot: 0 });
    }
    for (_, device) in virtuales {
        if !doc.devices.iter().any(|d| d.id == device.rect.id) {
            doc.devices.push(device.rect);
        }
    }
    doc
}

/// Manda una tanda al sink del virtual. Se llama sin ningún candado tomado.
fn send_virtual_inputs(sink: &Option<Arc<dyn Fn(VirtualInput) + Send + Sync>>, inputs: Vec<VirtualInput>) {
    if let Some(sink) = sink {
        for input in inputs {
            sink(input);
        }
    }
}

/// El `PointerTo` pendiente, si hay, consumiéndolo.
fn take_pending_input(rt: &mut VirtualRuntime) -> Option<VirtualInput> {
    rt.pending_since = None;
    rt.pending.take().map(|(x, y)| VirtualInput::PointerTo { x, y })
}

/// Lo que cierra una estadía en el virtual: primero la posición pendiente,
/// después soltar en orden todo lo que quedó apretado (botones y teclas,
/// con su `down: false`) y al final un solo `Leave`.
fn take_leave_inputs(rt: &mut VirtualRuntime) -> Vec<VirtualInput> {
    let mut out = Vec::new();
    if let Some(input) = take_pending_input(rt) {
        out.push(input);
    }
    for button in [Button::Left, Button::Right, Button::Middle, Button::Back, Button::Forward] {
        if rt.buttons.remove(&button) {
            out.push(VirtualInput::Button { button, down: false });
        }
    }
    let mut keys: Vec<u16> = rt.keys.drain().collect();
    keys.sort_unstable();
    for hid in keys {
        out.push(VirtualInput::Key { hid, down: false });
    }
    out.push(VirtualInput::Leave);
    rt.entered = false;
    rt.leave_sent = true;
    out
}

/// Manda ya el `PointerTo` que estaba juntándose hacia el virtual `id`.
fn flush_virtual_pending(shared: &Shared, id: EndpointId) {
    let Some(entry) = virtual_entry(shared, id) else { return };
    let input = {
        let mut rt = lock(&entry.runtime);
        take_pending_input(&mut rt)
    };
    if let Some(input) = input {
        send_virtual_inputs(&entry.sink, vec![input]);
    }
}

/// Manda ya todo `PointerTo` pendiente hacia cualquier virtual.
fn flush_all_virtual_pending(shared: &Shared) {
    let ids: Vec<EndpointId> = lock(&shared.virtuals).keys().copied().collect();
    for id in ids {
        flush_virtual_pending(shared, id);
    }
}

/// Cuándo vence el `PointerTo` pendiente más antiguo, si hay alguno.
fn virtual_pending_deadline(shared: &Shared) -> Option<Instant> {
    let entries: Vec<Arc<VirtualEntry>> = lock(&shared.virtuals).values().cloned().collect();
    entries
        .iter()
        .filter_map(|entry| lock(&entry.runtime).pending_since)
        .map(|since| since + VIRTUAL_POINTER_COALESCE)
        .min()
}

/// Cierra la estadía en el virtual `id` de inmediato y sincrónicamente:
/// manda la posición pendiente, la suelta de lo apretado y un solo `Leave`
/// a su sink. Devuelve `true` si el cursor estaba allá. Quien llama trae el
/// cursor de vuelta en el `Grab` por su camino normal (sin esperar a la
/// bomba), así que por el canal del `Grab` no viene otro `Leave`.
fn virtual_leave_now(shared: &Shared, id: EndpointId) -> bool {
    let Some(entry) = virtual_entry(shared, id) else { return false };
    let inputs = {
        let mut rt = lock(&entry.runtime);
        if !rt.entered {
            return false;
        }
        take_leave_inputs(&mut rt)
    };
    send_virtual_inputs(&entry.sink, inputs);
    true
}

/// Le da las salidas vigentes al `Grab`: las aristas del documento desde este
/// equipo hacia los equipos con que se comparte y con vínculo arriba, más
/// las de los equipos virtuales puestos (estas solo locales, calculadas con
/// el documento ampliado en [`augmented_doc`]). Sin documento ni virtuales,
/// queda el modo viejo de un solo lado.
fn refresh_grab_exits(shared: &Shared) {
    let Some(grab) = shared.grab.get() else { return };
    let doc = current_doc(shared);
    let virtuales: HashSet<EndpointId> = virtuals_snapshot(shared).iter().map(|(id, _)| *id).collect();
    if doc.devices.is_empty() && virtuales.is_empty() {
        grab.clear_exits();
        // Foto primero: el candado del escrutinio de un `match` vive hasta el
        // final del `match` y `share_peers_of` lo volvería a pedir.
        let legacy = *lock(&shared.share);
        let side = match legacy {
            Some(share) => Some(share.side),
            None => share_peers_of(shared).first().map(|peer| side_for_peer(shared, *peer)),
        };
        grab.set_side(side);
        return;
    }
    let me = shared.node.id().to_string();
    let peers = share_peers_of(shared);
    let connected: HashSet<EndpointId> = lock(&shared.links).keys().copied().collect();
    // Las aristas se calculan con el documento ampliado localmente con los
    // virtuales; ese documento nunca sale de aquí.
    let doc = augmented_doc(shared);
    let mut exits = Vec::new();
    for edge in crate::layout::edges(&doc, EDGE_TOLERANCE) {
        if edge.from != me {
            continue;
        }
        let Ok(peer) = edge.to.parse::<EndpointId>() else { continue };
        let es_virtual = virtuales.contains(&peer);
        if !es_virtual && (!peers.contains(&peer) || !connected.contains(&peer)) {
            continue;
        }
        let to_rot = doc.devices.iter().find(|d| d.id == edge.to).map_or(0, |d| d.rot);
        exits.push(GrabExit {
            peer: Some(peer),
            side: edge.side,
            lo: edge.lo,
            hi: edge.hi,
            to_lo: edge.to_lo,
            to_hi: edge.to_hi,
            to_side: edge.side.opposite(),
            gap: edge.gap,
            to_rot,
            es_virtual,
        });
    }
    grab.set_exits(exits);
}

/// Si el cursor está afuera, lo trae de vuelta avisándole a donde está: al
/// dejar de compartir con ese equipo (o al cambiar de equipo) el otro no debe
/// quedar con botones o teclas apretadas esperando un cursor que no viene.
fn retire_remote(shared: &Shared, fallback: Option<EndpointId>) {
    let Some(grab) = shared.grab.get() else { return };
    if !grab.is_remote() {
        return;
    }
    let dest = grab
        .remote_peer()
        .or(fallback)
        .or_else(|| lock(&shared.cross).as_ref().map(|c| c.peer))
        .or_else(|| share_peers_of(shared).first().copied());
    // En un equipo virtual no hay vínculo al que mandarle el `Leave`: se le
    // manda a su sink (posición pendiente, suelta de lo apretado y `Leave`,
    // una sola vez) y el cursor vuelve aquí por el camino de siempre.
    if let Some(peer) = dest.filter(|peer| is_virtual(shared, *peer)) {
        if virtual_leave_now(shared, peer) {
            grab.set_connected(false);
            let _ = grab.take_return_reason();
            *lock(&shared.cross) = None;
            let _ = shared.events.send(Event::Home);
            return;
        }
    }
    if let Some(peer) = dest {
        if let Some(tx) = lock(&shared.links).get(&peer).map(|l| l.tx.clone()) {
            let _ = tx.send(Msg::Leave);
        }
    }
    grab.set_connected(false);
    let _ = grab.take_return_reason();
    *lock(&shared.cross) = None;
    let _ = shared.events.send(Event::Home);
}

/// Completa el paso del cursor de `from` a `dest`: `Leave` a quien lo tiene
/// y `Enter` al siguiente, con el `Grab` ya apuntando al destino. Solo si el
/// cursor sigue donde salió (nadie lo trajo de vuelta mientras tanto).
fn pass_cursor_to(shared: &Shared, grab: &Grab, from_tx: &UnboundedSender<Msg>, from: EndpointId, from_link: u64, dest: EndpointId, side_in: Side, along_in: f64) -> bool {
    if !grab.is_remote() {
        return false;
    }
    let cur = lock(&shared.cross).as_ref().map(|c| (c.peer, c.link, c.side));
    if let Some((peer, link, _)) = cur {
        if peer != from || link != from_link {
            return false;
        }
    }
    let Some((dest_link_id, dest_tx)) = lock(&shared.links).get(&dest).map(|l| (l.id, l.tx.clone())) else { return false };
    let _ = from_tx.send(Msg::Leave);
    let _ = dest_tx.send(Msg::Enter { side: side_in, along: along_in });
    grab.move_remote_to(Some(dest));
    let exit_side = cur.map_or_else(|| grab.exit_side(), |(_, _, side)| side);
    *lock(&shared.cross) = Some(Cross { peer: dest, link: dest_link_id, since: Instant::now(), held: None, side: exit_side });
    tracing::info!(to = %dest.fmt_short(), "kvm: el cursor pasa de un equipo al siguiente de la cadena");
    true
}

/// Un `Exit` (o un `Back` de un viejo, que es el `Exit` por su lado de
/// entrada): el controlador calcula por el documento a dónde va el cursor.
/// Si es este equipo, vuelve aquí; si es otro con que se comparte, se le
/// manda `Leave` a quien avisa y `Enter` a ese otro, y el cursor sigue afuera
/// (apuntando al nuevo destino); si no hay destino, no pasa nada y quien
/// avisó conserva el cursor.
fn handle_exit_like(shared: &Arc<Shared>, from: EndpointId, link_id: u64, side: Side, along: f64, is_exit: bool, tx: &UnboundedSender<Msg>) {
    let Some(grab) = shared.grab.get().cloned() else { return };
    if !grab.is_remote() {
        return;
    }
    let cross_snap = lock(&shared.cross).as_ref().map(|c| (c.peer, c.link, c.side));
    let ours = match cross_snap {
        Some((peer, link, _)) => peer == from && link == link_id,
        None => grab.remote_peer() == Some(from) || (grab.remote_peer().is_none() && share_peers_of(shared).contains(&from)),
    };
    if !ours {
        return;
    }
    let me = shared.node.id();
    let doc = current_doc(shared);
    let fallback_side = crate::layout::to_side(&doc, &from.to_string(), &me.to_string()).unwrap_or_else(|| cross_snap.map_or(side, |(_, _, exit)| exit.opposite()));
    let (from_side, from_along) = if is_exit { (side, along) } else { (fallback_side, along) };
    let crossing = crate::layout::cross(&crate::layout::edges(&doc, EDGE_TOLERANCE), &from.to_string(), from_side, from_along);

    // Vuelve a este equipo (o, un viejo sin arista en el documento, como hoy).
    let go_home = |shared: &Shared, grab: &Grab, tx: &UnboundedSender<Msg>, home_side: Option<Side>, home_along: f64| {
        if let Some(side) = home_side {
            grab.back_at(side, home_along);
        } else {
            grab.back(home_along);
        }
        *lock(&shared.cross) = None;
        let _ = tx.send(Msg::Leave);
        if let Some((_, _, exit)) = cross_snap {
            let _ = shared.events.send(Event::Crossed { arrival: true, side: exit, along: home_along });
        }
        let _ = shared.events.send(Event::Home);
    };

    let Some(cr) = crossing else {
        if !is_exit {
            go_home(shared, &grab, tx, None, along);
        }
        return;
    };
    let Ok(dest) = cr.to.parse::<EndpointId>() else {
        if !is_exit {
            go_home(shared, &grab, tx, None, along);
        }
        return;
    };
    let to_rot = doc.devices.iter().find(|d| d.id == cr.to).map_or(0, |d| d.rot);
    let (side_in, along_in) = crate::layout::reorient(cr.side_in, cr.along_in, to_rot);
    if dest == me {
        go_home(shared, &grab, tx, Some(side_in), along_in);
        return;
    }
    if !is_exit || !share_peers_of(shared).contains(&dest) {
        if !is_exit {
            go_home(shared, &grab, tx, None, along);
        }
        return;
    }
    if lock(&shared.links).contains_key(&dest) {
        pass_cursor_to(shared, &grab, tx, from, link_id, dest, side_in, along_in);
        return;
    }
    // El vínculo con el siguiente no está arriba: se abre bajo demanda con el
    // conector de siempre y, si aparece dentro de 1 s, una tarea liviana
    // completa el paso (si el cursor sigue en `from`). Si tarda más se
    // abandona: el usuario ya siguió en `from` y un paso tardío le sacaría el
    // cursor de las manos; el próximo empujón cruza con el vínculo ya abierto.
    // Abrir la conexión no se espera aquí: su futuro no es `Send` dentro de
    // esta sesión.
    if shared.node.peer(&dest).is_none() {
        return;
    }
    spawn_connector(shared, dest);
    let (shared2, grab2, tx2) = (shared.clone(), grab.clone(), tx.clone());
    tokio::spawn(async move {
        for _ in 0..50 {
            if lock(&shared2.links).contains_key(&dest) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if lock(&shared2.links).contains_key(&dest) {
            pass_cursor_to(&shared2, &grab2, &tx2, from, link_id, dest, side_in, along_in);
        }
    });
}

impl Service {
    /// Abre la conexión con la identidad de `dir` y empieza a recibir. Hay que
    /// llamarlo dentro de un runtime de tokio.
    pub async fn start(dir: &Path, name: String, events: UnboundedSender<Event>) -> Result<Self> {
        sys::prepare();
        Ok(Self::run(Node::start(dir, name).await?, events))
    }

    /// Como [`Service::start`], con la identidad en el llavero del sistema
    /// ([`Node::start_in_keychain`]). Es lo que usa la app.
    pub async fn start_in_keychain(dir: &Path, name: String, events: UnboundedSender<Event>) -> Result<Self> {
        sys::prepare();
        Ok(Self::run(Node::start_in_keychain(dir, name).await?, events))
    }

    fn run(node: Arc<Node>, events: UnboundedSender<Event>) -> Self {
        let shared = Arc::new(Shared {
            node,
            events,
            links: Mutex::new(HashMap::new()),
            next_link: AtomicU64::new(1),
            share: Mutex::new(None),
            share_peers: Mutex::new(Vec::new()),
            layout3_doc: Mutex::new(Layout3::default()),
            connectors: Mutex::new(HashMap::new()),
            grab: OnceLock::new(),
            cross: Mutex::new(None),
            clip: Arc::new(Clip::default()),
            clipboard: AtomicBool::new(true),
            layouts: Mutex::new(HashMap::new()),
            claims: Mutex::new(HashMap::new()),
            controlled_by_peer: AtomicBool::new(false),
            last_local_use: Mutex::new(None),
            local_use: watch::channel(0).0,
            local_watch_failed: AtomicBool::new(false),
            peer_blocked: Mutex::new(None),
            next_screen_ask: AtomicU64::new(1),
            screen_handler: Mutex::new(None),
            screen_asks: Mutex::new(HashMap::new()),
            watching: Mutex::new(HashMap::new()),
            screen_control_allowed: Mutex::new(HashMap::new()),
            clipboard_with: Mutex::new(HashMap::new()),
            screen_areas: Mutex::new(HashMap::new()),
            control_sent: Mutex::new(HashMap::new()),
            control_received: Mutex::new(HashMap::new()),
            screen_control_watch: watch::channel(0).0,
            watch_local_on: AtomicBool::new(false),
            control_resume: Mutex::new(HashSet::new()),
            next_xfer: AtomicU64::new(1),
            xfers: Mutex::new(HashMap::new()),
            incoming_partial: Mutex::new(HashMap::new()),
            incoming_active: Mutex::new(HashMap::new()),
            incoming_done: Mutex::new(Vec::new()),
            incoming_cancelled: Mutex::new(Vec::new()),
            clip_history: Mutex::new(Vec::new()),
            clip_seq: AtomicU64::new(now_ms()),
            clip_pending: Mutex::new(HashMap::new()),
            drag_pending: Mutex::new(None),
            drag_collecting: Mutex::new(None),
            drag_epoch: AtomicU64::new(0),
            virtuals: Mutex::new(HashMap::new()),
            migrate: Mutex::default(),
        });
        // Lo que llegó para pegar en una sesión anterior ya no hace falta.
        let _ = std::fs::remove_dir_all(shared.node.dir().join("clip"));
        tokio::spawn(accept_loop(shared.clone()));
        // Lo parcial que venció sin reanudar se borra solo (con su aviso):
        // nadie debería depender de que llegue otro envío para enterarse.
        {
            let shared = shared.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    sweep_incoming(&shared).await;
                }
            });
        }
        // Lo que se copia aquí va a todos los equipos conectados.
        let (clip_tx, mut clip_rx) = mpsc::unbounded_channel();
        shared.clip.watch(clip_tx);
        {
            let shared = shared.clone();
            tokio::spawn(async move {
                while let Some(noticed) = clip_rx.recv().await {
                    if !shares_clipboard(&shared) {
                        continue;
                    }
                    match noticed {
                        Noticed::Copied(copied) => match copied {
                            Copied::Msg(msg) => send_local_clip(&shared, &msg),
                            Copied::Files(paths) => send_local_clip_files(&shared, &paths).await,
                        },
                        Noticed::TooBig { kind, size } => {
                            let _ = shared.events.send(Event::ClipboardTooBig { kind, size });
                        }
                    }
                }
            });
        }
        // Si se conecta o se mueve un monitor.
        {
            let shared = shared.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Some(grab) = shared.grab.get() {
                        grab.set_screens(sys::screens());
                    }
                }
            });
        }
        Self { shared }
    }

    pub fn id(&self) -> EndpointId {
        self.shared.node.id()
    }

    pub fn node(&self) -> &Arc<Node> {
        &self.shared.node
    }

    pub fn name(&self) -> &str {
        &self.shared.node.name
    }

    pub fn peers(&self) -> Vec<(EndpointId, Peer)> {
        self.shared.node.peers()
    }

    /// Los equipos vinculados con una sesión arriba.
    pub fn connected(&self) -> Vec<EndpointId> {
        lock(&self.shared.links).keys().copied().collect()
    }

    /// La ruta (`Direct` o `Relay`, según el camino que iroh usa ahora) y la
    /// latencia del vínculo con `peer`; `None` si no hay vínculo con él.
    pub fn link_quality(&self, peer: &EndpointId) -> Option<LinkQuality> {
        let links = lock(&self.shared.links);
        let link = links.get(peer)?;
        let quality = {
            let paths = link.conn.paths();
            paths.iter().find(|p| p.is_selected()).map(|p| LinkQuality {
                route: Some(if p.is_relay() { Route::Relay } else { Route::Direct }),
                rtt_ms: u32::try_from(p.rtt().as_millis()).ok(),
            })
        };
        Some(quality.unwrap_or(LinkQuality { route: None, rtt_ms: None }))
    }

    /// Los equipos con esto abierto en la red local (los ya vinculados incluidos).
    pub async fn nearby(&self, wait: Duration) -> Vec<(EndpointId, String)> {
        self.shared.node.nearby(wait).await
    }

    /// Abre el vínculo por `window`: solo mientras tanto se atiende a un equipo
    /// que pida vincularse con este (y se muestra su código). Se cierra solo
    /// al vincularse uno.
    pub fn open_pairing(&self, window: Duration) {
        self.shared.node.open_pairing(window);
    }

    pub fn close_pairing(&self) {
        self.shared.node.close_pairing();
    }

    pub fn pairing_open(&self) -> bool {
        self.shared.node.pairing_open()
    }

    /// Abierto, cerrado o bloqueado por intentos fallidos, y cuánto le queda.
    pub fn pairing_state(&self) -> PairingState {
        self.shared.node.pairing_state()
    }

    /// El código corto vigente para vincular desde otra red, si se está
    /// esperando un vínculo (lo publica [`Node::open_pairing`] en el
    /// directorio; se olvida al cerrarse, vencerse o vincularse).
    pub fn invite_code(&self) -> Option<String> {
        self.shared.node.invite_code()
    }

    /// Resuelve un código corto al id real y el nombre de quien espera el
    /// vínculo. Lento (la derivación + la red): no lo llames en el hilo de UI.
    pub async fn resolve_invite(&self, code: &str) -> Result<(EndpointId, String)> {
        self.shared.node.resolve_invite(code).await
    }

    /// Pide vincularse con `id`; `code` es el código que muestra el otro.
    pub async fn pair(&self, id: EndpointId, code: impl Future<Output = Result<String>>) -> Result<Peer> {
        match self.shared.node.pair(id, code).await {
            Ok(peer) => {
                let _ = self.shared.events.send(Event::Paired { id, name: peer.name.clone() });
                Ok(peer)
            }
            Err(e) => {
                let _ = self.shared.events.send(Event::PairFailed { reason: format!("{e:#}") });
                Err(e)
            }
        }
    }

    /// Olvida un equipo y corta su sesión.
    pub fn forget(&self, id: &EndpointId) -> Result<()> {
        if share_peers_of(&self.shared).contains(id) {
            self.set_share(*id, false)?;
        }
        self.stop_screen(Some(*id));
        migrate::close(&self.shared, Some(*id), None, true);
        // El control de su pantalla termina en `Off` (lo mandó `stop_screen`
        // por el cambio de vista) y el de la suya para este equipo también:
        // sin esto, lo anotado quedaría para un equipo que ya no existe.
        let received = lock(&self.shared.control_received).remove(id).unwrap_or(ControlState::Off);
        if matches!(received, ControlState::On | ControlState::Paused) {
            let _ = self.shared.events.send(Event::ScreenControl { id: *id, state: ControlState::Off });
        }
        lock(&self.shared.screen_control_allowed).remove(id);
        lock(&self.shared.clipboard_with).remove(id);
        lock(&self.shared.screen_areas).remove(id);
        lock(&self.shared.control_sent).remove(id);
        // Los envíos con este equipo terminan: los activos se cancelan por su
        // señal (el emisor/receptor lo nota al tiro) y lo parcial pausado se
        // borra, avisando su cancelación. Lo anotado de portapapeles y de
        // arrastre de este equipo ya no hace falta.
        abort_connector(&self.shared, id);
        {
            let cancels: Vec<CancelSignal> = lock(&self.shared.xfers).values().filter(|h| h.peer == *id).map(|h| h.cancel.clone()).collect();
            for cancel in cancels {
                cancel.cancel();
            }
        }
        lock(&self.shared.incoming_active).retain(|(peer, _), _| *peer != *id);
        lock(&self.shared.incoming_done).retain(|((peer, _), _)| *peer != *id);
        lock(&self.shared.incoming_cancelled).retain(|((peer, _), _)| *peer != *id);
        lock(&self.shared.clip_pending).remove(id);
        {
            let mut pending = lock(&self.shared.drag_pending);
            if pending.as_ref().is_some_and(|(peer, _)| peer == id) {
                *pending = None;
                self.shared.drag_epoch.fetch_add(1, Ordering::Relaxed);
            }
        }
        let paused: Vec<((EndpointId, u64), PartialIncoming)> = {
            let mut partials = lock(&self.shared.incoming_partial);
            let keys: Vec<_> = partials.keys().filter(|(peer, _)| *peer == *id).copied().collect();
            keys.iter().filter_map(|k| partials.remove(k).map(|p| (*k, p))).collect()
        };
        for (key, partial) in paused {
            cancelled_remember(&self.shared, key);
            lock(&self.shared.xfers).remove(&partial.local_xfer);
            let roots = partial.roots.clone();
            // Fuera del runtime también vale: un hilo que borra lo que este
            // envío creó, sin seguir enlaces.
            let _ = std::thread::Builder::new().name("atic-kvm-forget".into()).spawn(move || remove_roots_sync(&roots));
            migrate::xfer_event(&self.shared, partial.tag.as_ref(), Event::FilesCancelled { xfer: partial.local_xfer, outgoing: false, by_peer: false });
        }
        self.shared.node.forget(id)?;
        lock(&self.shared.layouts).remove(id);
        lock(&self.shared.claims).remove(id);
        // Sale también del orden de pantallas de este equipo (la fusión nunca
        // quita equipos: si otro lo sigue mandando vuelve, pero sin vínculo
        // no hay salida hacia él y la pill no lo muestra).
        let key = id.to_string();
        lock(&self.shared.layout3_doc).devices.retain(|d| d.id != key);
        refresh_grab_exits(&self.shared);
        if let Some(link) = lock(&self.shared.links).remove(id) {
            link.conn.close(2u32.into(), b"olvidado");
        }
        Ok(())
    }

    /// Abre la sesión con un equipo vinculado aunque no se comparta el mouse
    /// con él (para mandarle archivos o el portapapeles).
    pub async fn connect(&self, peer: EndpointId) -> Result<()> {
        if lock(&self.shared.links).contains_key(&peer) {
            return Ok(());
        }
        let session = self.shared.node.connect(peer, hello(&self.shared, peer)).await?;
        tokio::spawn(run_session(self.shared.clone(), peer, session, true));
        for _ in 0..50 {
            if lock(&self.shared.links).contains_key(&peer) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::bail!("la sesión no quedó arriba")
    }

    /// Manda archivos o carpetas a un equipo conectado: quedan en sus Descargas.
    pub fn send_files(&self, peer: EndpointId, paths: Vec<PathBuf>) {
        tokio::spawn(send_files(self.shared.clone(), peer, paths, Purpose::Drop, None));
    }

    /// Cancela el envío `xfer` en curso, el que se manda o el que llega (el
    /// id de los eventos `Files*`): el otro se entera y, si recibía, borra lo
    /// que alcanzó a escribir. Sin efecto si ese envío ya terminó.
    pub fn cancel_files(&self, xfer: u64) {
        if let Some(handle) = lock(&self.shared.xfers).get(&xfer) {
            handle.cancel.cancel();
        }
        // Un entrante pausado a medias ya no tiene tarea que escuche la
        // señal: se borra lo parcial aquí mismo y se recuerda la
        // cancelación, para contestarle al emisor si reintenta.
        let paused = {
            let mut partials = lock(&self.shared.incoming_partial);
            let key = partials.iter().find(|(_, p)| p.local_xfer == xfer).map(|(k, _)| *k);
            key.and_then(|k| partials.remove(&k).map(|p| (k, p)))
        };
        if let Some((key, partial)) = paused {
            cancelled_remember(&self.shared, key);
            lock(&self.shared.xfers).remove(&xfer);
            let roots = partial.roots.clone();
            if tokio::runtime::Handle::try_current().is_ok() {
                tokio::spawn(async move {
                    remove_roots(&roots).await;
                });
            } else {
                let _ = std::thread::Builder::new().name("atic-kvm-cancel".into()).spawn(move || remove_roots_sync(&roots));
            }
            migrate::xfer_event(&self.shared, partial.tag.as_ref(), Event::FilesCancelled { xfer, outgoing: false, by_peer: false });
        }
    }

    /// Compartir el portapapeles con los equipos conectados (prendido por defecto). Vale para
    /// todos: borra lo que se haya elegido para alguno ([`Service::set_clipboard_with`]).
    pub fn set_clipboard(&self, on: bool) {
        lock(&self.shared.clipboard_with).clear();
        self.shared.clipboard.store(on, Ordering::Relaxed);
        tell_grants(&self.shared, None);
    }

    /// Los últimos copiados (a lo más 5, lo más nuevo primero): los de este
    /// equipo y los que llegaron del otro.
    pub fn clip_history(&self) -> Vec<ClipEntry> {
        lock(&self.shared.clip_history).iter().map(|r| r.entry.clone()).collect()
    }

    /// Vuelve a dejar en el portapapeles de este equipo la entrada `seq` (y
    /// por eso se comparte de nuevo con los equipos conectados).
    pub fn recopy(&self, seq: u64) -> Result<()> {
        let found = lock(&self.shared.clip_history).iter().find(|r| r.entry.seq == seq).cloned();
        let Some(record) = found else { anyhow::bail!("no hay una copia con ese número") };
        let Some(content) = record.content.clone() else { anyhow::bail!("esa copia no se puede volver a copiar") };
        let entry = &record.entry;
        // Con el portapapeles compartido apagado, recopyar solo copia aquí:
        // nada va a los otros equipos.
        let compartir = shares_clipboard(&self.shared);
        match &content {
            ClipContent::Text(text) => {
                let msg = Msg::ClipText { text: text.clone() };
                self.shared.clip.apply(&msg)?;
                if compartir {
                    send_clip_to_links(&self.shared, &msg, entry.seq, entry.kind, entry.size);
                }
            }
            ClipContent::Image(png) => {
                let msg = Msg::ClipImage { png: STANDARD.encode(png) };
                self.shared.clip.apply(&msg)?;
                if compartir {
                    send_clip_to_links(&self.shared, &msg, entry.seq, entry.kind, entry.size);
                }
            }
            ClipContent::Files(paths) => {
                self.shared.clip.set_files(paths)?;
                if compartir {
                    send_clip_files_to_links(&self.shared, paths, entry.seq, entry.size);
                }
            }
        }
        touch_clip_record(&self.shared, seq);
        Ok(())
    }

    /// El primero de los equipos con que se comparte, para quien aún usa el
    /// modelo de uno solo (ver [`Service::shares`]).
    pub fn sharing(&self) -> Option<Share> {
        let legacy = *lock(&self.shared.share);
        if let Some(share) = legacy {
            let first = share_peers_of(&self.shared).first().copied();
            if first.is_none_or(|peer| peer == share.peer) {
                return Some(share);
            }
        }
        let peer = *share_peers_of(&self.shared).first()?;
        Some(Share { peer, side: side_for_peer(&self.shared, peer) })
    }

    /// Lo guardado de una vez anterior (al arrancar): de qué lado está cada
    /// equipo. No pisa algo más nuevo que ya haya llegado del otro.
    pub fn set_placements(&self, saved: impl IntoIterator<Item = (EndpointId, Placement)>) {
        for (peer, placement) in saved {
            let newer = {
                let mut layouts = lock(&self.shared.layouts);
                let newer = layouts.get(&peer).is_none_or(|p| placement.rev > p.rev);
                if newer {
                    layouts.insert(peer, placement);
                }
                newer
            };
            if newer {
                follow_side(&self.shared, peer, placement.side);
                peg_doc_from_placement(&self.shared, peer, placement.side, placement.rev);
                refresh_grab_exits(&self.shared);
                send_placement_or_doc(&self.shared, peer, placement);
            }
        }
    }

    /// De qué lado de este está `peer`, si se eligió (aquí o allá).
    pub fn placement(&self, peer: &EndpointId) -> Option<Placement> {
        lock(&self.shared.layouts).get(peer).copied()
    }

    /// Lo que dice `peer` de qué lado de este está, cuando no coincide con lo
    /// de aquí y no se puede acordar (el otro tiene una versión anterior).
    pub fn claim(&self, peer: &EndpointId) -> Option<Side> {
        lock(&self.shared.claims).get(peer).copied()
    }

    /// El usuario eligió de qué lado de este está `peer`: si se comparte con
    /// él, el cursor cruza por ese borde, y se le avisa al otro para que
    /// quede igual allá. Devuelve lo que hay que guardar. No empieza a
    /// compartir.
    pub fn set_side(&self, peer: EndpointId, side: Side) -> Placement {
        let shared = &self.shared;
        let placement = {
            let mut layouts = lock(&shared.layouts);
            // Más nuevo que lo que ya se sabe, aunque el reloj del otro vaya adelantado.
            let rev = now_ms().max(layouts.get(&peer).map_or(0, |p| p.rev + 1));
            let placement = Placement { side, rev };
            layouts.insert(peer, placement);
            placement
        };
        lock(&shared.claims).remove(&peer);
        follow_side(shared, peer, side);
        peg_doc_from_placement(shared, peer, side, placement.rev);
        refresh_grab_exits(shared);
        send_placement_or_doc(shared, peer, placement);
        placement
    }

    /// Comparte este mouse y teclado con un equipo vinculado (o deja de
    /// compartir). La primera vez instala el gancho del sistema: falla sin
    /// el permiso para escuchar el teclado y el mouse.
    pub fn share(&self, share: Option<Share>) -> Result<()> {
        let shared = &self.shared;
        abort_all_connectors(shared);
        let previous = *lock(&shared.share);
        *lock(&shared.share) = share;
        *lock(&shared.share_peers) = share.map(|s| vec![s.peer]).unwrap_or_default();
        // Pausar o cambiar de equipo con el cursor afuera: primero vuelve,
        // avisándole al otro por su sesión (directo por `links`). Así el otro
        // no queda con botones o teclas apretadas esperando un cursor que ya
        // no viene.
        if previous != share {
            retire_remote(shared, previous.map(|s| s.peer));
        }
        // Compartir por un lado que no es el acordado es elegirlo.
        if let Some(share) = share {
            if lock(&shared.layouts).get(&share.peer).is_none_or(|p| p.side != share.side) {
                self.set_side(share.peer, share.side);
            }
        }
        let Some(share) = share else {
            if let Some(grab) = shared.grab.get() {
                grab.set_side(None);
                disconnect_grab(shared, grab);
            }
            refresh_grab_exits(shared);
            return Ok(());
        };
        let grab = ensure_grab(shared)?;
        grab.set_side(Some(share.side));
        spawn_connector(shared, share.peer);
        update_connected(shared);
        Ok(())
    }

    /// Pone el documento de orden completo (lo guardado o lo arrastrado en el
    /// lienzo): sube su `rev` si no supera al vigente y lo manda a los
    /// vínculos capaces; a los viejos les llega su lado derivado.
    pub fn set_layout3(&self, mut doc: Layout3) {
        let shared = &self.shared;
        let prev_rev = {
            let stored_rev = lock(&shared.layout3_doc).rev;
            let placed_rev = lock(&shared.layouts).values().map(|p| p.rev).max().unwrap_or(0);
            stored_rev.max(placed_rev)
        };
        if doc.rev <= prev_rev {
            doc.rev = now_ms().max(prev_rev + 1);
        }
        *lock(&shared.layout3_doc) = doc.clone();
        sync_placements_from_doc(shared, &doc, false);
        send_layout3_to_capable(shared, &doc, None);
        refresh_grab_exits(shared);
    }

    /// Pone el documento guardado al arrancar, SIN subir su `rev`: si otro
    /// equipo lo cambió mientras este estaba apagado, el suyo (más nuevo)
    /// gana al conectarse. Un lado elegido después de guardarlo (un
    /// `Placement` con `rev` mayor, p. ej. lo que dijo un equipo viejo) se
    /// pega encima. Llamar después de `set_placements`.
    pub fn restore_layout3(&self, saved: Layout3) {
        let shared = &self.shared;
        let me = shared.node.id().to_string();
        let mut doc = saved;
        let mut newer: Vec<(EndpointId, Placement)> =
            lock(&shared.layouts).iter().filter(|(_, p)| p.rev > doc.rev).map(|(peer, p)| (*peer, *p)).collect();
        newer.sort_by_key(|(_, p)| p.rev);
        for (peer, placement) in newer {
            let id = peer.to_string();
            if crate::layout::to_side(&doc, &me, &id) != Some(placement.side) {
                doc = crate::layout::place_beside(&doc, &me, &id, placement.side, &sys::screens());
            }
            doc.rev = doc.rev.max(placement.rev);
        }
        *lock(&shared.layout3_doc) = doc.clone();
        sync_placements_from_doc(shared, &doc, false);
        refresh_grab_exits(shared);
    }

    /// El documento de orden vigente (derivado de los `Placement` viejos si
    /// todavía no se puso ninguno).
    pub fn layout3(&self) -> Layout3 {
        current_doc(&self.shared)
    }

    /// «Llevar el mouse» a `peer` (o dejar de hacerlo). Puede haber varios a
    /// la vez: el cursor cruza a cada uno por su borde del documento.
    pub fn set_share(&self, peer: EndpointId, on: bool) -> Result<()> {
        let shared = &self.shared;
        if on {
            ensure_grab(shared)?;
            {
                let mut peers = lock(&shared.share_peers);
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
            sync_legacy_share(shared);
            spawn_connector(shared, peer);
            refresh_grab_exits(shared);
            update_connected(shared);
            return Ok(());
        }
        abort_connector(shared, &peer);
        let was_first = share_peers_of(shared).first() == Some(&peer);
        {
            let mut peers = lock(&shared.share_peers);
            peers.retain(|p| *p != peer);
        }
        if lock(&shared.share).is_some_and(|s| s.peer == peer) {
            sync_legacy_share(shared);
        }
        // Si el cursor estaba en ese equipo, vuelve aquí y se le avisa.
        let there = shared.grab.get().is_some_and(|g| {
            g.is_remote()
                && (g.remote_peer() == Some(peer) || lock(&shared.cross).as_ref().is_some_and(|c| c.peer == peer) || (g.remote_peer().is_none() && was_first))
        });
        if there {
            retire_remote(shared, Some(peer));
        }
        refresh_grab_exits(shared);
        update_connected(shared);
        Ok(())
    }

    /// Los equipos con que se comparte este mouse y teclado.
    pub fn shares(&self) -> Vec<EndpointId> {
        share_peers_of(&self.shared)
    }

    /// El botón «Volver»: trae el cursor de vuelta como Ctrl+Alt+Esc (llega
    /// [`Event::Returned`] con [`ReturnReason::Button`]). Sin el cursor
    /// afuera, no hace nada.
    pub fn come_back(&self) {
        if let Some(grab) = self.shared.grab.get() {
            grab.recall_with(ReturnReason::Button);
        }
    }

    /// Pone o cambia un equipo virtual en el lienzo (`None` lo quita).
    ///
    /// El virtual es solo local: su rectángulo jamás entra al documento de
    /// orden, ni al saludo, ni a lo que se recibe por [`Service::layout3`];
    /// se junta con el documento únicamente al calcular las salidas del
    /// gancho. Con un virtual puesto se instala el gancho y el servicio
    /// cuenta como «conectado» aunque no haya ningún vínculo kvm, igual que
    /// el cursor deja de mostrarse aquí al cruzar (el mismo `Grab`).
    ///
    /// `sink` recibe en orden lo que hay que hacer «allá» ([`VirtualInput`]),
    /// sin ningún candado tomado al llamarlo: no debe bloquear. Al quitar el
    /// virtual (o al cambiarlo) con el cursor allá, el cursor vuelve, se
    /// suelta lo que quedó apretado y se manda un solo
    /// [`VirtualInput::Leave`]; las salidas se recalculan.
    ///
    /// Error si `id` ya está en el documento, es un equipo kvm vinculado, es
    /// este mismo equipo, o el rectángulo o el tamaño no son válidos.
    pub fn set_virtual(&self, id: EndpointId, device: Option<VirtualDevice>, sink: Option<Arc<dyn Fn(VirtualInput) + Send + Sync>>) -> Result<()> {
        let shared = &self.shared;
        let Some(mut device) = device else {
            // Quitar: sin virtual puesto con ese id no hay nada que hacer.
            if !is_virtual(shared, id) {
                return Ok(());
            }
            if virtual_leave_pending(shared, id) {
                // Con el cursor allá, la vuelta va por el canal del `Grab`
                // (detrás de lo que ya venía encolado, para no reordenar): se
                // marca como ido y la bomba lo saca del mapa al procesar el
                // `Leave` (con su suelta y un solo `Leave` al sink).
                retire_virtual(shared, id, None);
            } else {
                lock(&shared.virtuals).remove(&id);
            }
            refresh_grab_exits(shared);
            update_connected(shared);
            return Ok(());
        };
        if id == shared.node.id() {
            bail!("un equipo virtual no puede ser este mismo equipo");
        }
        if current_doc(shared).devices.iter().any(|d| d.id == id.to_string()) {
            bail!("ese id ya está en el documento de orden");
        }
        if shared.node.peer(&id).is_some() || lock(&shared.links).contains_key(&id) || share_peers_of(shared).contains(&id) {
            bail!("ese id ya es un equipo kvm vinculado");
        }
        if !device.size.0.is_finite() || !device.size.1.is_finite() || device.size.0 <= 0.0 || device.size.1 <= 0.0 {
            bail!("el tamaño de la pantalla del virtual no es válido");
        }
        if !device.rect.w.is_finite() || !device.rect.h.is_finite() || device.rect.w <= 0.0 || device.rect.h <= 0.0 {
            bail!("el rectángulo del virtual no es válido");
        }
        // El id del rectángulo es el `EndpointId` en texto, por contrato.
        device.rect.id = id.to_string();
        // Con un virtual puesto el gancho se instala, como al compartir.
        ensure_grab(shared)?;
        let nueva = Arc::new(VirtualEntry { device, sink, runtime: Mutex::new(VirtualRuntime::default()) });
        // Al cambiarlo con el cursor allá, primero vuelve el cursor (con la
        // suelta y el `Leave` al sink anterior, una sola vez, por el canal
        // del `Grab` para no reordenar lo encolado): el nuevo entra al mapa
        // cuando la bomba procesa ese `Leave`.
        if virtual_leave_pending(shared, id) {
            retire_virtual(shared, id, Some(nueva));
            refresh_grab_exits(shared);
            update_connected(shared);
            return Ok(());
        }
        lock(&shared.virtuals).insert(id, nueva);
        refresh_grab_exits(shared);
        update_connected(shared);
        Ok(())
    }

    /// Si el cursor está en el virtual `id`, lo trae de vuelta avisándole a
    /// su sink (suelta de lo apretado y un solo `Leave`): el celular devolvió
    /// el cursor (lo tocó su dueño, se bloqueó, se cortó el otro canal…).
    /// Sin el cursor allá, no hace nada.
    pub fn virtual_left(&self, id: EndpointId, reason: ReturnReason) {
        let Some(grab) = self.shared.grab.get() else { return };
        let there = grab.is_remote()
            && (grab.remote_peer() == Some(id) || lock(&self.shared.cross).as_ref().is_some_and(|c| c.peer == id));
        if there {
            grab.recall_with(reason);
        }
    }

    /// Los equipos virtuales puestos ahora, con su id.
    pub fn virtuals(&self) -> Vec<(EndpointId, VirtualDevice)> {
        virtuals_snapshot(&self.shared)
    }

    /// El portapapeles de este servicio, para el equipo simulado
    /// (feature `simulado`, en memoria por construcción): escribir ahí es
    /// como copiar en este equipo, y sale por el camino normal de `Clip::watch`.
    #[cfg(feature = "simulado")]
    pub(crate) fn clip(&self) -> Arc<Clip> {
        self.shared.clip.clone()
    }

    /// Quién comparte esta pantalla cuando un equipo vinculado pide verla;
    /// `None` quita al que había. Sin uno puesto, todo pedido se rechaza.
    pub fn set_screen_handler(&self, handler: Option<Arc<atic_sync::video::ScreenHandler>>) {
        *lock(&self.shared.screen_handler) = handler;
    }

    /// Si `peer` anunció que sirve su pantalla ([`CAP_SCREEN`]) en la sesión
    /// actual con él: hay con qué pedirle verla.
    pub fn screen_capable(&self, peer: &EndpointId) -> bool {
        lock(&self.shared.links).get(peer).is_some_and(|l| l.screen)
    }

    /// Permiso para que `peer` controle esta pantalla si está mirándola (lo
    /// pone la app desde sus preferencias, al abrir y al cambiar). Sin
    /// permiso, aunque mire, no se le inyecta nada.
    pub fn set_screen_control(&self, peer: EndpointId, allowed: bool) {
        lock(&self.shared.screen_control_allowed).insert(peer, allowed);
        refresh_control(&self.shared, peer);
    }

    /// Si `peer` tiene permiso ahora para controlar esta pantalla mientras la mira.
    pub fn screen_control_allowed(&self, peer: &EndpointId) -> bool {
        lock(&self.shared.screen_control_allowed).get(peer).copied().unwrap_or(false)
    }

    /// El monitor que se le comparte a `peer` cuando mira esta pantalla
    /// (`None` al terminar): con él se traduce su puntero a este equipo.
    pub fn set_screen_area(&self, peer: EndpointId, area: Option<Rect>) {
        match area {
            Some(area) => {
                lock(&self.shared.screen_areas).insert(peer, area);
            }
            None => {
                lock(&self.shared.screen_areas).remove(&peer);
            }
        }
        refresh_control(&self.shared, peer);
    }

    /// Si el vínculo actual con `peer` anunció [`CAP_SCREEN_CONTROL`]: se le
    /// puede mandar entradas de control y él le dice a este si puede
    /// controlar la suya.
    pub fn screen_control_capable(&self, peer: &EndpointId) -> bool {
        lock(&self.shared.links).get(peer).is_some_and(|l| l.screen_control)
    }

    /// Lado que mira: manda una entrada de control a `peer` por su vínculo.
    /// `false` si no hay vínculo con él o el otro no anunció la capacidad
    /// (a un equipo viejo no se le manda nada nuevo). No toca el cursor
    /// local ni el mouse compartido.
    pub fn screen_input(&self, peer: &EndpointId, input: ScreenInput) -> bool {
        let links = lock(&self.shared.links);
        let Some(link) = links.get(peer).filter(|l| l.screen_control) else {
            return false;
        };
        let msg = match input {
            ScreenInput::PointerAt { x, y } => Msg::PointerAt { x, y },
            ScreenInput::Button { button, down } => Msg::Button { button, down },
            ScreenInput::Wheel { dx, dy } => Msg::Wheel { dx, dy },
            ScreenInput::Key { hid, down } => Msg::Key { hid, down },
        };
        link.tx.send(msg).is_ok()
    }

    /// Le pide un permiso a `peer`. `false` si no hay vínculo o su versión no lo entiende (ahí
    /// se da desde sus Ajustes).
    pub fn ask_access(&self, peer: &EndpointId, what: Access) -> bool {
        lock(&self.shared.links).get(peer).filter(|l| l.ask).is_some_and(|l| l.tx.send(Msg::Ask { what }).is_ok())
    }

    /// Comparte (o no) el portapapeles con `peer`, aparte de lo que valga para todos
    /// ([`Service::set_clipboard`]); `None` vuelve a lo de todos.
    pub fn set_clipboard_with(&self, peer: EndpointId, on: Option<bool>) {
        match on {
            Some(on) => lock(&self.shared.clipboard_with).insert(peer, on),
            None => lock(&self.shared.clipboard_with).remove(&peer),
        };
        tell_grants(&self.shared, Some(peer));
    }

    /// Si este equipo comparte el portapapeles con `peer`, y si `peer` lo comparte con este
    /// (lo copiado pasa solo si los dos).
    pub fn clipboard_with(&self, peer: &EndpointId) -> (bool, bool) {
        (shares_clipboard_with(&self.shared, peer), lock(&self.shared.links).get(peer).is_some_and(|l| l.shares_clipboard))
    }

    /// Mientras se controla otra pantalla desde una ventana, el cursor no cruza por los bordes.
    pub fn pause_crossing(&self, paused: bool) {
        if let Some(grab) = self.shared.grab.get() {
            grab.pause_crossing(paused);
        }
    }

    /// Manda todo el teclado de este equipo a `peer`, que se controla desde una ventana, o lo
    /// devuelve (`None`). `false` si no se puede escuchar el teclado (falta el permiso) o no hay
    /// vínculo. Hace falta estar dentro de un runtime de tokio.
    pub fn send_keys_to(&self, peer: Option<EndpointId>) -> bool {
        let Some(peer) = peer else {
            if let Some(grab) = self.shared.grab.get() {
                grab.send_keys_to(None);
            }
            return true;
        };
        if !self.screen_control_capable(&peer) {
            return false;
        }
        match ensure_grab(&self.shared) {
            Ok(grab) => {
                grab.send_keys_to(Some(peer));
                true
            }
            Err(_) => false,
        }
    }

    /// A quién va el teclado ahora (Ctrl+Alt+Esc lo suelta sin avisar aparte).
    pub fn keys_to(&self) -> Option<EndpointId> {
        self.shared.grab.get().and_then(|grab| grab.keys_to())
    }

    /// Contesta un pedido de ver esta pantalla ([`Event::ScreenAsked`]): `true`
    /// lo acepta y `false` lo rechaza. Si el pedido ya no está pendiente (venció
    /// o el otro se fue), no hace nada.
    pub fn answer_screen(&self, ask: u64, accept: bool) {
        if let Some(tx) = lock(&self.shared.screen_asks).remove(&ask) {
            let _ = tx.send(accept);
        }
    }

    /// Corta a quien esté mirando esta pantalla: uno solo con `Some(peer)`, o
    /// todos con `None`. Llega [`Event::ScreenWatched`] con `on: false`.
    pub fn stop_screen(&self, peer: Option<EndpointId>) {
        let mut closing = Vec::new();
        let mut affected = Vec::new();
        lock(&self.shared.watching).retain(|_, (id, conn)| {
            if peer.is_none_or(|p| p == *id) {
                closing.push(conn.clone());
                affected.push(*id);
                false
            } else {
                true
            }
        });
        for conn in closing {
            conn.close(CLOSE_SCREEN_STOP.into(), b"dejo de compartir");
        }
        // Sin vista, el control termina en `Off` en cuanto se corta.
        for peer in affected {
            refresh_control(&self.shared, peer);
        }
    }

    /// Pide ver la pantalla de `peer` (un equipo vinculado): los cuadros llegan
    /// a `on_frame`, las pantallas del otro a `on_ready` y el fin (con el motivo
    /// si lo rechazó o se cortó) a `on_end`. Soltar el [`atic_sync::video::ScreenView`]
    /// devuelto detiene la vista. `None` si `peer` no está vinculado. Hay que
    /// llamarlo dentro de un runtime de tokio.
    pub fn watch_screen(
        &self,
        peer: EndpointId,
        max_width: u32,
        monitor: Option<u32>,
        on_ready: Box<dyn FnOnce(Vec<atic_sync::video::ScreenInfo>, u32) + Send>,
        on_frame: Box<dyn Fn(atic_sync::video::VideoFrame) + Send + Sync>,
        on_end: Box<dyn FnOnce(Option<String>) + Send>,
    ) -> Option<atic_sync::video::ScreenView> {
        if self.shared.node.peer(&peer).is_none() {
            return None;
        }
        Some(atic_sync::video::watch_screen(self.shared.node.endpoint.clone(), peer, max_width, monitor, on_ready, on_frame, on_end))
    }

    /// Antes de salir: el cursor vuelve a este equipo y deja de compartir.
    pub fn stop(&self) {
        let _ = self.share(None);
        migrate::close(&self.shared, None, None, true);
        for (_, link) in lock(&self.shared.links).drain() {
            link.conn.close(0u32.into(), b"");
        }
    }
}

/// Lo que pasa con un arrastre al borde: al armarse se juntan los archivos
/// en segundo plano; al soltarse se mandan los ya juntados o, si la
/// recolección todavía va, se espera su resultado y se mandan esos. Al
/// desarmarse (el cursor se alejó) no se manda nada, como siempre.
fn manejar_drag_edge(shared: Arc<Shared>, runtime: tokio::runtime::Handle, edge: DragEdge) {
    match edge {
        DragEdge::Armed(dest) => {
            // Hacia un virtual el arrastre no se arma: no hay a quién mandarle archivos.
            if dest.is_some_and(|peer| is_virtual(&shared, peer)) {
                return;
            }
            let epoch = shared.drag_epoch.fetch_add(1, Ordering::Relaxed) + 1;
            let Some(peer) = dest.or_else(|| share_peers_of(&shared).first().copied()) else { return };
            let (tx, rx) = oneshot::channel::<Vec<PathBuf>>();
            *lock(&shared.drag_collecting) = Some((epoch, peer, rx));
            runtime.spawn(async move {
                let paths = tokio::task::spawn_blocking(sys::dragged_files).await.unwrap_or_default();
                if !paths.is_empty() && shared.drag_epoch.load(Ordering::Relaxed) == epoch {
                    // La época se mira con el candado puesto: un desarme
                    // que llegó mientras se juntaba ya no deja pendiente.
                    let mut pending = lock(&shared.drag_pending);
                    if shared.drag_epoch.load(Ordering::Relaxed) == epoch {
                        let name = shared.node.peer(&peer).map(|p| clean_name(&p.name)).unwrap_or_default();
                        let count = paths.len();
                        *pending = Some((peer, paths.clone()));
                        // Con el candado puesto: suelto, el aviso de un desarme
                        // podría salir antes que este y la pill quedaría armada.
                        let _ = shared.events.send(Event::DragArmed { id: peer, name, count });
                    }
                }
                let _ = tx.send(paths);
            });
        }
        DragEdge::Disarmed => {
            shared.drag_epoch.fetch_add(1, Ordering::Relaxed);
            *lock(&shared.drag_pending) = None;
            *lock(&shared.drag_collecting) = None;
            let _ = shared.events.send(Event::DragDisarmed);
        }
        DragEdge::Dropped(_) => {
            let pending = lock(&shared.drag_pending).take();
            let collecting = lock(&shared.drag_collecting).take();
            shared.drag_epoch.fetch_add(1, Ordering::Relaxed);
            let _ = shared.events.send(Event::DragDisarmed);
            if let Some((peer, paths)) = pending {
                runtime.spawn(async move {
                    send_files(shared, peer, paths, Purpose::Drop, None).await;
                });
            } else if let Some((_, peer, rx)) = collecting {
                // Soltó muy rápido: la recolección sigue en curso y su
                // resultado llega por este canal; se manda al llegar.
                runtime.spawn(async move {
                    if let Ok(paths) = rx.await {
                        if !paths.is_empty() {
                            send_files(shared, peer, paths, Purpose::Drop, None).await;
                        }
                    }
                });
            }
        }
    }
}

/// El gancho del sistema y la tarea que manda lo que captura, una sola vez.
fn ensure_grab(shared: &Arc<Shared>) -> Result<Arc<Grab>> {
    if let Some(grab) = shared.grab.get() {
        return Ok(grab.clone());
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let grab = Arc::new(Grab::new(None, sys::screens(), tx));
    if let Err(e) = sys::start_capture(grab.clone()) {
        let _ = shared.events.send(Event::Error(format!("{e:#}")));
        return Err(e);
    }
    let _ = shared.grab.set(grab.clone());
    // Alguien usó este equipo mientras otro lo controla: se anota cuándo fue
    // y se avisa a la sesión que cede el cursor (ver `run_session`).
    {
        let weak = Arc::downgrade(shared);
        grab.on_local_use(move || {
            let Some(shared) = weak.upgrade() else { return };
            *lock(&shared.last_local_use) = Some(Instant::now());
            shared.local_use.send_modify(|n| *n = n.wrapping_add(1));
        });
    }
    // Un arrastre de archivos que llega al borde: espera a que se suelte el
    // botón ahí mismo para mandar los archivos a las Descargas del otro; si
    // el cursor se aleja, se desarma y no se manda nada.
    {
        let weak = Arc::downgrade(shared);
        let runtime = tokio::runtime::Handle::current();
        grab.on_drag_edge(move |edge| {
            let Some(shared) = weak.upgrade() else { return };
            manejar_drag_edge(shared, runtime.clone(), edge);
        });
    }
    tokio::spawn(watchdog(shared.clone()));
    let pump = shared.clone();
    tokio::spawn(async move {
        loop {
            // Un `PointerTo` juntándose hacia un virtual vence a los 8 ms:
            // si no llega otro mensaje antes, ahí se manda solo. Nunca queda
            // atrasado esperando el próximo evento.
            let item = match virtual_pending_deadline(&pump) {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    tokio::select! {
                        got = rx.recv() => got,
                        _ = tokio::time::sleep(wait) => {
                            flush_all_virtual_pending(&pump);
                            continue;
                        }
                    }
                }
                None => rx.recv().await,
            };
            let Some((dest, msg)) = item else { break };
            // Cada mensaje del `Grab` lleva su destino; sin destino (modo
            // viejo), va al primero con que se comparte o a donde estaba el
            // cursor. Sin ninguno de los dos, no hay a dónde mandarlo.
            let peer = dest
                .or_else(|| lock(&pump.cross).as_ref().map(|c| c.peer))
                .or_else(|| share_peers_of(&pump).first().copied());
            let Some(peer) = peer else { continue };
            // Hacia un equipo virtual nada va a ningún vínculo: la bomba lo
            // traduce a `VirtualInput` para su sink (ver `handle_virtual_msg`).
            if let Some(entry) = virtual_entry(&pump, peer) {
                handle_virtual_msg(&pump, &entry, peer, &msg);
                continue;
            }
            match &msg {
                Msg::Enter { side, .. } => {
                    let link = lock(&pump.links).get(&peer).map(|l| l.id);
                    // El lado y la altura de salida son los de este equipo
                    // (el `Enter` puede venir reorientado si el otro está girado).
                    let (exit_side, exit_along) = pump.grab.get().map(|g| (g.exit_side(), g.exit_along())).unwrap_or_else(|| (side.opposite(), 0.5));
                    *lock(&pump.cross) = link.map(|link| Cross { peer, link, since: Instant::now(), held: None, side: exit_side });
                    let name = pump.node.peer(&peer).map(|p| p.name).unwrap_or_default();
                    let _ = pump.events.send(Event::Away { id: peer, name });
                    tracing::info!(exit = ?exit_side, along = exit_along, "kvm: el cursor sale de este equipo");
                    let _ = pump.events.send(Event::Crossed { arrival: false, side: exit_side, along: exit_along });
                }
                Msg::Leave => {
                    *lock(&pump.cross) = None;
                    let _ = pump.events.send(Event::Home);
                    // La vuelta sin borde (atajo, sacudida, botón, gancho
                    // perdido) deja su motivo anotado en el `Grab`.
                    if let Some(reason) = pump.grab.get().and_then(|g| g.take_return_reason()) {
                        let name = peer_name(&pump, peer);
                        let _ = pump.events.send(Event::Returned { id: peer, name, reason });
                    }
                }
                _ => {}
            }
            if let Some(link) = lock(&pump.links).get(&peer) {
                // El aviso de cercanía solo va a quien lo entiende: a uno viejo no se le manda nada nuevo.
                if link.approach || !matches!(msg, Msg::Approach { .. }) {
                    let _ = link.tx.send(msg);
                }
            } else if let Some(grab) = pump.grab.get().filter(|g| g.keys_to() == Some(peer)) {
                // Se cayó el vínculo: el teclado no puede quedar yéndose a ninguna parte.
                grab.send_keys_to(None);
            }
        }
    });
    Ok(grab)
}

/// Traduce un mensaje del `Grab` dirigido a un equipo virtual a
/// `VirtualInput`s para su sink. Lo llama la bomba, en orden del canal; el
/// sink se llama siempre sin candados tomados.
///
/// - `Enter`: la posición de entrada, en fracción de su pantalla tal como
///   está girada (por el documento ampliado, en el lienzo).
/// - `Move`: mueve la posición guardada (en píxeles del virtual, escalada
///   con [`virtual_factor`]) y queda pendiente de juntarse por
///   [`VIRTUAL_POINTER_COALESCE`]; antes de un botón, rueda o tecla se manda
///   lo pendiente, para nunca reordenar.
/// - Empujar hacia fuera más allá del borde por donde entró, dentro del
///   solape con este equipo y sin botones apretados, devuelve el cursor por
///   ahí a la altura que corresponde (el mismo `cross` + `Grab::back_at` de
///   un `Msg::Exit` normal). Por cualquier otro borde (o fuera del solape)
///   el cursor se queda pegado al borde. No hay cruce de un virtual a un
///   tercer equipo: con un botón apretado tampoco vuelve (un arrastre no se
///   parte), igual que entre equipos.
/// - `Leave` del `Grab` (atajo, sacudida, «Volver», gancho perdido o
///   [`Service::virtual_left`]): manda la posición pendiente, suelta lo
///   apretado y un solo `Leave`.
/// - `Approach` hacia un virtual se descarta: no hay a quién avisar.
fn handle_virtual_msg(shared: &Shared, entry: &Arc<VirtualEntry>, peer: EndpointId, msg: &Msg) {
    let size = entry.device.size;
    let normalized = |pos: (f64, f64)| (pos.0 / size.0, pos.1 / size.1);
    match msg {
        // El cursor ya volvió antes de que esto se leyera (se cortó todo): no hay
        // quien mande después la salida.
        Msg::Enter { .. } if shared.grab.get().is_some_and(|g| !g.is_remote()) => {}
        Msg::Enter { side, along } => {
            let (exit_side, exit_along) = shared.grab.get().map(|g| (g.exit_side(), g.exit_along())).unwrap_or_else(|| (side.opposite(), *along));
            let me = shared.node.id().to_string();
            let doc = augmented_doc(shared);
            let cr = crate::layout::cross(&crate::layout::edges(&doc, EDGE_TOLERANCE), &me, exit_side, exit_along).filter(|c| c.to == peer.to_string());
            let enter_at = |side_in: Side, along_in: f64| match side_in {
                Side::Left => (0.0, along_in),
                Side::Right => (1.0, along_in),
                Side::Top => (along_in, 0.0),
                Side::Bottom => (along_in, 1.0),
            };
            let (entry_side, norm) = match &cr {
                Some(c) => (c.side_in, enter_at(c.side_in, c.along_in)),
                None => (*side, enter_at(*side, *along)),
            };
            {
                let mut rt = lock(&entry.runtime);
                // Si justo lo quitaron o cambiaron con el cursor en camino,
                // el `Leave` que ya viene encolado atrás lo sigue sabiendo.
                let (gone, replacement) = (rt.gone, rt.replacement.take());
                *rt = VirtualRuntime {
                    pos: (norm.0 * size.0, norm.1 * size.1),
                    entered: true,
                    leave_sent: false,
                    entry_side,
                    exit_side,
                    buttons: HashSet::new(),
                    keys: HashSet::new(),
                    pending: None,
                    pending_since: None,
                    gone,
                    replacement,
                };
            }
            // Sin vínculo: `link` 0 solo marca el cruce; el vigilante salta a los virtuales.
            *lock(&shared.cross) = Some(Cross { peer, link: 0, since: Instant::now(), held: None, side: exit_side });
            send_virtual_inputs(&entry.sink, vec![VirtualInput::Enter { x: norm.0, y: norm.1 }]);
            let name = entry.device.name.clone();
            let _ = shared.events.send(Event::Away { id: peer, name });
            let _ = shared.events.send(Event::Crossed { arrival: false, side: exit_side, along: exit_along });
        }
        Msg::Move { dx, dy } => {
            enum Outcome {
                Pending,
                Return { clamped: (f64, f64), along: f64, entry_side: Side, exit_side: Side },
            }
            let outcome = {
                let mut rt = lock(&entry.runtime);
                if !rt.entered {
                    return;
                }
                let factor = virtual_factor(size);
                let raw = (rt.pos.0 + *dx as f64 * factor, rt.pos.1 + *dy as f64 * factor);
                let clamped = (raw.0.clamp(0.0, size.0), raw.1.clamp(0.0, size.1));
                rt.pos = clamped;
                let beyond = match rt.entry_side {
                    Side::Left => raw.0 < 0.0,
                    Side::Right => raw.0 > size.0,
                    Side::Top => raw.1 < 0.0,
                    Side::Bottom => raw.1 > size.1,
                };
                let outward = rt.entry_side.outward(*dx as f64, *dy as f64);
                if beyond && outward > 0.0 && rt.buttons.is_empty() {
                    // A qué fracción del borde del virtual quedó el cursor.
                    let along = match rt.entry_side {
                        Side::Left | Side::Right => clamped.1 / size.1,
                        Side::Top | Side::Bottom => clamped.0 / size.0,
                    };
                    Outcome::Return { clamped, along, entry_side: rt.entry_side, exit_side: rt.exit_side }
                } else {
                    // Se junta: el plazo corre desde el primer movimiento sin mandar.
                    if rt.pending.is_none() {
                        rt.pending_since = Some(Instant::now());
                    }
                    rt.pending = Some(normalized(clamped));
                    Outcome::Pending
                }
            };
            let Outcome::Return { clamped, along, entry_side, exit_side } = outcome else { return };
            // ¿Vuelve a este equipo por el borde de entrada, dentro del
            // solape? El mismo cálculo que un `Exit` entre equipos. Si el
            // cruce da a otro equipo o a ninguno, se queda pegado al borde
            // (sin cruce de virtual a un tercero, documentado arriba).
            let doc = augmented_doc(shared);
            let cr = crate::layout::cross(&crate::layout::edges(&doc, EDGE_TOLERANCE), &peer.to_string(), entry_side, along)
                .filter(|c| c.to == shared.node.id().to_string());
            match cr {
                Some(cr) => {
                    let inputs = {
                        let mut rt = lock(&entry.runtime);
                        rt.pending = Some(normalized(clamped));
                        take_leave_inputs(&mut rt)
                    };
                    send_virtual_inputs(&entry.sink, inputs);
                    if let Some(grab) = shared.grab.get() {
                        grab.back_at(cr.side_in, cr.along_in);
                    }
                    *lock(&shared.cross) = None;
                    let _ = shared.events.send(Event::Crossed { arrival: true, side: exit_side, along: cr.along_in });
                    let _ = shared.events.send(Event::Home);
                }
                None => {
                    // Pegado al borde: la posición sujeta queda pendiente, como un movimiento más.
                    let mut rt = lock(&entry.runtime);
                    if rt.entered {
                        if rt.pending.is_none() {
                            rt.pending_since = Some(Instant::now());
                        }
                        rt.pending = Some(normalized(clamped));
                    }
                }
            }
        }
        // Ya volvió (por el borde o porque lo soltaron) y esto venía encolado: allá
        // quedaría algo apretado sin nadie que lo suelte.
        Msg::Button { .. } | Msg::Wheel { .. } | Msg::Key { .. } if !lock(&entry.runtime).entered => {}
        Msg::Button { button, down } => {
            // Antes de otro evento, la posición pendiente: nunca se reordena.
            flush_virtual_pending(shared, peer);
            {
                let mut rt = lock(&entry.runtime);
                if rt.entered {
                    if *down {
                        rt.buttons.insert(*button);
                    } else {
                        rt.buttons.remove(button);
                    }
                }
            }
            send_virtual_inputs(&entry.sink, vec![VirtualInput::Button { button: *button, down: *down }]);
        }
        Msg::Wheel { dx, dy } => {
            flush_virtual_pending(shared, peer);
            send_virtual_inputs(&entry.sink, vec![VirtualInput::Wheel { dx: *dx, dy: *dy }]);
        }
        Msg::Key { hid, down } => {
            flush_virtual_pending(shared, peer);
            {
                let mut rt = lock(&entry.runtime);
                if rt.entered {
                    if *down {
                        rt.keys.insert(*hid);
                    } else {
                        rt.keys.remove(hid);
                    }
                }
            }
            send_virtual_inputs(&entry.sink, vec![VirtualInput::Key { hid: *hid, down: *down }]);
        }
        Msg::Leave => {
            // Vuelta sin borde comandada por el `Grab` (atajo, sacudida,
            // «Volver», gancho perdido, `virtual_left`, o quitar/cambiar el
            // virtual con el cursor allá): posición pendiente, suelta de lo
            // apretado y un solo `Leave`, una vez.
            virtual_leave_now(shared, peer);
            // El nombre se lee antes de sacarlo del mapa, para el `Returned`.
            let name = peer_name(shared, peer);
            // Si este virtual se quitó o se cambió, aquí sale del mapa (y
            // entra su reemplazo, si hay), antes de avisar la vuelta.
            let (gone, replacement) = {
                let mut rt = lock(&entry.runtime);
                (rt.gone, rt.replacement.take())
            };
            if gone {
                {
                    let mut virtuales = lock(&shared.virtuals);
                    virtuales.remove(&peer);
                    if let Some(nueva) = replacement {
                        virtuales.insert(peer, nueva);
                    }
                }
                refresh_grab_exits(shared);
                update_connected(shared);
            }
            *lock(&shared.cross) = None;
            let _ = shared.events.send(Event::Home);
            if let Some(reason) = shared.grab.get().and_then(|g| g.take_return_reason()) {
                let _ = shared.events.send(Event::Returned { id: peer, name, reason });
            }
        }
        // No hay a quién avisarle la cercanía: se descarta.
        Msg::Approach { .. } => {}
        _ => {}
    }
}

/// El cursor solo cruza si hay sesión con algún equipo con que se comparte
/// (y nadie controla este equipo). Si la sesión del equipo donde está el
/// cursor se cayó, el cursor vuelve a este equipo aunque otros vínculos sigan.
fn update_connected(shared: &Shared) {
    let Some(grab) = shared.grab.get() else { return };
    let controlled = shared.controlled_by_peer.load(Ordering::Relaxed);
    if grab.is_remote() {
        let target = grab.remote_peer().or_else(|| lock(&shared.cross).as_ref().map(|c| c.peer));
        let dead = controlled
            || match target {
                // Un virtual no tiene sesión que se pueda caer: mientras siga
                // puesto, el cursor está bien allá.
                Some(peer) if is_virtual(shared, peer) => false,
                Some(peer) => !lock(&shared.links).contains_key(&peer),
                None => share_peers_of(shared).first().is_some_and(|peer| !lock(&shared.links).contains_key(peer)),
            };
        if dead {
            disconnect_grab(shared, grab);
        }
    }
    // Con un virtual puesto cuenta como «conectado» aunque no haya ningún
    // vínculo kvm arriba.
    let up = !controlled
        && (share_peers_of(shared).iter().any(|peer| lock(&shared.links).contains_key(peer)) || has_virtuals(shared));
    if up {
        grab.set_connected(true);
    } else if !grab.is_remote() {
        grab.set_connected(false);
    }
    refresh_grab_exits(shared);
}

/// Sin sesión el cursor no cruza; si estaba en el otro, vuelve (y se avisa).
fn disconnect_grab(shared: &Shared, grab: &Grab) {
    let peer = grab.remote_peer().or_else(|| lock(&shared.cross).as_ref().map(|c| c.peer)).or_else(|| share_peers_of(shared).first().copied());
    let was_away = grab.is_remote();
    // Si estaba en un virtual, su `Leave` va a su sink (con la suelta de lo
    // apretado), no a ningún vínculo.
    if was_away {
        if let Some(peer) = peer.filter(|peer| is_virtual(shared, *peer)) {
            virtual_leave_now(shared, peer);
        }
    }
    grab.set_connected(false);
    let _ = grab.take_return_reason();
    *lock(&shared.cross) = None;
    if was_away {
        let _ = shared.events.send(Event::Home);
        if let Some(peer) = peer {
            let name = peer_name(shared, peer);
            let _ = shared.events.send(Event::Returned { id: peer, name, reason: ReturnReason::ConnectionLost });
        }
    }
}

/// Prende o apaga la vigilancia de uso local en el gancho (mientras otro
/// equipo controla este). Para prenderla hace falta el gancho aunque este
/// equipo no comparta: si no se puede instalar (p. ej. sin el permiso de
/// Monitoreo de entrada en macOS), se avisa una vez y se sigue sin detección,
/// sin romper el control que ya entró.
fn watch_local(shared: &Arc<Shared>, on: bool) {
    if on {
        if shared.grab.get().is_none() && !shared.local_watch_failed.load(Ordering::Relaxed) {
            if let Err(e) = ensure_grab(shared) {
                shared.local_watch_failed.store(true, Ordering::Relaxed);
                tracing::warn!("sin gancho para vigilar el uso local en este equipo: {e:#}");
            }
        }
        if let Some(grab) = shared.grab.get() {
            shared.local_watch_failed.store(false, Ordering::Relaxed);
            grab.set_watch_local(true);
        }
    } else if let Some(grab) = shared.grab.get() {
        grab.set_watch_local(false);
    }
}

/// Si este equipo comparte el portapapeles con `peer`: lo que se le dijo a él o, si no, lo
/// que vale para todos.
fn shares_clipboard_with(shared: &Shared, peer: &EndpointId) -> bool {
    lock(&shared.clipboard_with).get(peer).copied().unwrap_or_else(|| shared.clipboard.load(Ordering::Relaxed))
}

/// Si lo copiado puede ir a alguien: para todos, o para alguno.
fn shares_clipboard(shared: &Shared) -> bool {
    shared.clipboard.load(Ordering::Relaxed) || lock(&shared.clipboard_with).values().any(|on| *on)
}

/// Le dice a `peer` (o a todos) si este equipo comparte el portapapeles con él.
fn tell_grants(shared: &Shared, peer: Option<EndpointId>) {
    for (id, link) in lock(&shared.links).iter() {
        if link.ask && peer.is_none_or(|p| p == *id) {
            let _ = link.tx.send(Msg::Grants { clipboard: shares_clipboard_with(shared, id) });
        }
    }
}

/// Lo que `peer` puede hacer con esta pantalla ahora: `On` si está mirando,
/// tiene permiso, se le comparte un monitor y su vínculo anunció la
/// capacidad; `Paused` si se cumple todo eso pero hubo uso local físico
/// hace menos de [`LOCAL_USE_BUSY`]; si no, `Off`.
fn control_state(watching: bool, allowed: bool, area: bool, capable: bool, last_local_use: Option<Instant>, now: Instant) -> ControlState {
    if !(watching && allowed && area && capable) {
        return ControlState::Off;
    }
    let busy = last_local_use.is_some_and(|at| now.checked_duration_since(at).is_none_or(|d| d < LOCAL_USE_BUSY));
    if busy {
        ControlState::Paused
    } else {
        ControlState::On
    }
}

/// El monitor que la sesión con `peer` debe tener puesto en su `Target`:
/// el compartido solo mientras su control está en `On`.
fn screen_area_for(shared: &Shared, peer: EndpointId) -> Option<Rect> {
    let on = lock(&shared.control_sent).get(&peer).copied().unwrap_or(ControlState::Off) == ControlState::On;
    if on {
        lock(&shared.screen_areas).get(&peer).copied()
    } else {
        None
    }
}

/// El gancho vigila el uso local mientras el mouse compartido está aquí o
/// algún equipo controla esta pantalla (`On` o `Paused`): al volver todo a
/// `Off` y sin cursor ajeno, se apaga como antes.
fn update_watch_local(shared: &Arc<Shared>) {
    let screen = lock(&shared.control_sent).values().any(|s| matches!(s, ControlState::On | ControlState::Paused));
    let on = screen || shared.controlled_by_peer.load(Ordering::Relaxed);
    let was = shared.watch_local_on.swap(on, Ordering::Relaxed);
    if on != was {
        watch_local(shared, on);
    }
}

/// Recalcula lo que `peer` puede hacer con esta pantalla y, si cambió,
/// se lo manda y se avisa con [`Event::ScreenControlledBy`]. Se llama al
/// empezar y terminar una vista, al cambiar el permiso o el área, al
/// conectarse o caerse el vínculo, al detectar uso local y, en pausa,
/// otra vez a los 1,5 s para reanudar solo.
fn refresh_control(shared: &Arc<Shared>, peer: EndpointId) {
    let now = Instant::now();
    let watching = lock(&shared.watching).values().any(|(id, _)| *id == peer);
    let allowed = lock(&shared.screen_control_allowed).get(&peer).copied().unwrap_or(false);
    let area = lock(&shared.screen_areas).get(&peer).copied();
    let capable = lock(&shared.links).get(&peer).is_some_and(|l| l.screen_control);
    let last_local_use = *lock(&shared.last_local_use);
    let desired = control_state(watching, allowed, area.is_some(), capable, last_local_use, now);
    let previous = lock(&shared.control_sent).get(&peer).copied().unwrap_or(ControlState::Off);
    let changed = desired != previous;
    if changed {
        lock(&shared.control_sent).insert(peer, desired);
    }
    update_watch_local(shared);
    if changed {
        // A un equipo sin la capacidad no se le manda nada nuevo; el estado
        // local igual queda en `Off` (sin vínculo capaz nunca pasa de ahí).
        if capable {
            if let Some(link) = lock(&shared.links).get(&peer) {
                let _ = link.tx.send(Msg::Control { state: desired });
            }
        }
        let name = shared.node.peer(&peer).map(|p| clean_name(&p.name)).unwrap_or_default();
        let _ = shared.events.send(Event::ScreenControlledBy { id: peer, name, state: desired });
        // Las sesiones ponen o quitan el área en su `Target` al ver esto.
        shared.screen_control_watch.send_modify(|n| *n = n.wrapping_add(1));
    }
    if desired == ControlState::Paused {
        if let Some(last) = last_local_use {
            let wait = (last + LOCAL_USE_BUSY).checked_duration_since(now).unwrap_or_default();
            // A los 1,5 s del último uso local se recalca: si todo sigue,
            // vuelve a `On` solo. Fuera de un runtime no se puede armar.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                if lock(&shared.control_resume).insert(peer) {
                    let shared = shared.clone();
                    handle.spawn(async move {
                        tokio::time::sleep(wait).await;
                        // Si siguió el uso local, el recalculo agenda otra espera.
                        lock(&shared.control_resume).remove(&peer);
                        refresh_control(&shared, peer);
                    });
                }
            }
        }
    }
}

/// El [`YieldReason`] del otro como [`ReturnReason`] de aquí: lo que no se
/// entiende (`Other`, de una versión más nueva) se trata como uso local, que
/// es lo que el `Yield` quiere decir en la práctica.
fn returned_reason(reason: YieldReason) -> ReturnReason {
    match reason {
        YieldReason::LocalUse | YieldReason::Other => ReturnReason::LocalUse,
        YieldReason::Busy => ReturnReason::Busy,
        YieldReason::Blocked => ReturnReason::Blocked,
    }
}

/// Cuánto lleva el otro equipo bloqueado con el cursor allá para que vuelva
/// solo (`Some` desde cuándo): pasados 2 s, sí.
const BLOCKED_RETURN: Duration = Duration::from_secs(2);

fn blocked_too_long(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|at| now.duration_since(at) > BLOCKED_RETURN)
}

/// Una sesión nueva con `peer` reemplazó a la vieja sin que esta se diera por cortada. Si aquí el
/// cursor estaba en `peer`, vuelve: la sesión nueva no sabe que estaba allá y, sin esto, este
/// equipo seguiría tragándose el mouse y el teclado hacia uno que ya no los inyecta.
fn session_replaced(shared: &Shared, peer: EndpointId) {
    // Solo si el cursor estaba en este equipo: una sesión nueva con otro de
    // la cadena (al abrir su vínculo para pasarle el cursor) no debe traerlo.
    let there = shared.grab.get().is_some_and(|grab| {
        grab.is_remote()
            && (grab.remote_peer() == Some(peer)
                || lock(&shared.cross).as_ref().is_some_and(|c| c.peer == peer)
                || (grab.remote_peer().is_none() && lock(&shared.cross).is_none() && share_peers_of(shared).contains(&peer)))
    });
    if there {
        if let Some(grab) = shared.grab.get() {
            disconnect_grab(shared, grab);
        }
    }
    update_connected(shared);
}

fn hello(shared: &Shared, peer: EndpointId) -> Msg {
    // De qué lado del otro está este equipo, si comparte con él (las versiones
    // anteriores lo leen como «comparte conmigo»: solo entonces).
    let layout = share_peers_of(shared).contains(&peer).then(|| side_for_peer(shared, peer).opposite());
    // Y siempre que haya un lado elegido, con cuándo se eligió.
    let place = lock(&shared.layouts).get(&peer).copied();
    let doc = current_doc(shared);
    Msg::Hello {
        name: shared.node.name.clone(),
        os: Os::current(),
        screens: sys::screens().0,
        layout,
        caps: caps(),
        place: place.map(|p| p.side.opposite()),
        layout_rev: place.map_or(0, |p| p.rev),
        layout3: (!doc.devices.is_empty()).then_some(doc),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Un `ts` ajeno (milisegundos desde 1970) como hora: con `checked_add` un
/// número enorme no entra en pánico, y nunca una hora futura (se topa en
/// ahora). El único ayudante para esto: había varias copias.
fn system_time_from_ms(ts: u64) -> SystemTime {
    let capped = ts.min(now_ms());
    UNIX_EPOCH.checked_add(Duration::from_millis(capped)).unwrap_or(UNIX_EPOCH)
}

/// Si lo que dice el otro (`theirs`, ya visto desde este equipo) gana a lo de
/// aquí: el cambio más nuevo y, si son del mismo momento, el del equipo de id
/// mayor. Los dos lados llegan a lo mismo.
fn theirs_wins(ours: Option<Placement>, theirs: Placement, own: EndpointId, peer: EndpointId) -> bool {
    match ours {
        None => true,
        Some(ours) if ours == theirs => false,
        Some(ours) => theirs.rev > ours.rev || (theirs.rev == ours.rev && peer > own),
    }
}

/// Si se comparte con `peer`, el cursor sigue cruzando por `side`.
fn follow_side(shared: &Shared, peer: EndpointId, side: Side) {
    let mut share = lock(&shared.share);
    if let Some(share) = share.as_mut().filter(|s| s.peer == peer) {
        share.side = side;
        if let Some(grab) = shared.grab.get() {
            grab.set_side(Some(side));
        }
    }
}

/// Le dice a `peer` de qué lado de él está este equipo, si lo entiende y no
/// entiende el documento (a uno capaz solo le va el documento).
fn send_layout(shared: &Shared, peer: EndpointId, placement: Placement) {
    if let Some(link) = lock(&shared.links).get(&peer).filter(|l| l.layout2 && !l.layout3) {
        let _ = link.tx.send(Msg::Layout { side: placement.side.opposite(), rev: placement.rev });
    }
}

/// Lo que dice `peer` de qué lado de este está. `answers`: entiende
/// [`Msg::Layout`] (puede adoptar el de aquí).
fn heard_layout(shared: &Shared, peer: EndpointId, theirs: Placement, answers: bool) {
    let ours = {
        let mut layouts = lock(&shared.layouts);
        let ours = layouts.get(&peer).copied();
        if theirs_wins(ours, theirs, shared.node.id(), peer) {
            layouts.insert(peer, theirs);
            None
        } else {
            Some(ours)
        }
    };
    let Some(ours) = ours else {
        lock(&shared.claims).remove(&peer);
        follow_side(shared, peer, theirs.side);
        // Lo que un viejo dice por `Layout` también entra al documento, pegado
        // a ese lado y centrado, para los vínculos capaces y las salidas.
        peg_doc_from_placement(shared, peer, theirs.side, theirs.rev);
        refresh_grab_exits(shared);
        let _ = shared.events.send(Event::PeerLayout { id: peer, side: theirs.side, rev: theirs.rev });
        return;
    };
    let Some(ours) = ours.filter(|ours| ours.side != theirs.side) else {
        lock(&shared.claims).remove(&peer);
        return;
    };
    if answers {
        // Gana el de aquí: se le repite, por si no lo tenía.
        send_placement_or_doc(shared, peer, ours);
    } else {
        lock(&shared.claims).insert(peer, theirs.side);
    }
}

/// Entre dos sesiones con el mismo equipo, si la nueva reemplaza a la que
/// había: se queda la que abrió el de id mayor (los dos lados eligen la
/// misma). Si las abrió el mismo, la nueva: la otra puede estar muerta sin
/// saberlo todavía.
fn replaces(new_outgoing: bool, old_outgoing: bool, own: EndpointId, peer: EndpointId) -> bool {
    new_outgoing == old_outgoing || new_outgoing == (own > peer)
}

/// Mantiene arriba la sesión con el equipo con que se comparte.
async fn connect_loop(shared: Arc<Shared>, peer: EndpointId) {
    loop {
        if !share_peers_of(&shared).contains(&peer) {
            return;
        }
        if !lock(&shared.links).contains_key(&peer) {
            match shared.node.connect(peer, hello(&shared, peer)).await {
                // En su propia tarea: si `share` aborta este conector, la sesión sigue y se limpia
                // sola al cortarse. Abortada a medias, quedaba en `links` sin nadie que la leyera.
                Ok(session) => {
                    let _ = tokio::spawn(run_session(shared.clone(), peer, session, true)).await;
                }
                Err(e) => tracing::debug!("sin conexión con {}: {e:#}", peer.fmt_short()),
            }
        }
        tokio::time::sleep(RETRY).await;
    }
}

async fn accept_loop(shared: Arc<Shared>) {
    while let Some(incoming) = shared.node.endpoint.accept().await {
        let shared = shared.clone();
        tokio::spawn(async move {
            let conn = match incoming.accept() {
                Ok(accepting) => match accepting.await {
                    Ok(conn) => conn,
                    Err(e) => return tracing::debug!("conexión fallida: {e:#}"),
                },
                Err(e) => return tracing::debug!("conexión rechazada: {e:#}"),
            };
            let id = conn.remote_id();
            // Ver la pantalla: va por su propia conexión (`atic/video/2`), como
            // el video del celular en `crates/sync/src/desktop.rs`.
            if conn.alpn() == atic_sync::video::VIDEO_ALPN_2 {
                serve_screen_conn(shared.clone(), conn).await;
                return;
            }
            if conn.alpn() == PAIR_ALPN {
                let events = shared.events.clone();
                let show = move |name: &str, code: &str| {
                    let _ = events.send(Event::PairCode { name: name.into(), code: code.into() });
                };
                let event = match shared.node.serve_pair(conn, show).await {
                    Ok(Some(peer)) => Event::Paired { id, name: peer.name },
                    // No se atendió (el vínculo no está abierto): sin aviso, para
                    // que un desconocido no pueda llenar la pantalla de errores.
                    Ok(None) => return tracing::debug!("pedido de vínculo de {} sin atender", id.fmt_short()),
                    Err(e) => Event::PairFailed { reason: format!("{e:#}") },
                };
                let _ = shared.events.send(event);
                return;
            }
            match shared.node.accept_session(conn, hello(&shared, id)).await {
                Ok(session) => run_session(shared, id, session, false).await,
                Err(e) => tracing::debug!("{e:#}"),
            }
        });
    }
}

/// Atiende a un equipo vinculado que pide ver esta pantalla por `atic/video/2`:
/// le avisa a la app con [`Event::ScreenAsked`] y espera su respuesta (o el
/// vencimiento) antes de compartir o rechazar con el motivo.
async fn serve_screen_conn(shared: Arc<Shared>, conn: Connection) {
    let id = conn.remote_id();
    let Some(peer) = shared.node.peer(&id) else {
        // Sin aviso: un desconocido no debe llenar la pantalla de pedidos.
        conn.close(1u32.into(), b"no vinculado");
        tracing::debug!("pedido de pantalla de un equipo no vinculado ({})", id.fmt_short());
        return;
    };
    let name = clean_name(&peer.name);
    let ask = shared.next_screen_ask.fetch_add(1, Ordering::Relaxed);
    let (answer_tx, answer_rx) = oneshot::channel::<bool>();
    lock(&shared.screen_asks).insert(ask, answer_tx);
    let _ = shared.events.send(Event::ScreenAsked { ask, id, name: name.clone() });
    enum Answer {
        Yes,
        No,
        Timeout,
        Gone,
    }
    let answer = tokio::select! {
        got = answer_rx => match got {
            Ok(true) => Answer::Yes,
            Ok(false) => Answer::No,
            // Quien contestaba soltó sin contestar: no queda nadie que responda.
            Err(_) => Answer::Gone,
        },
        _ = tokio::time::sleep(SCREEN_ASK_TIMEOUT) => Answer::Timeout,
        _ = conn.closed() => Answer::Gone,
    };
    lock(&shared.screen_asks).remove(&ask);
    if matches!(answer, Answer::Timeout | Answer::Gone) {
        let _ = shared.events.send(Event::ScreenAskGone { ask });
    }
    if matches!(answer, Answer::Gone) {
        return;
    }
    let started = Arc::new(AtomicBool::new(false));
    let share: std::result::Result<Arc<atic_sync::video::ScreenHandler>, String> = match answer {
        Answer::Yes => match lock(&shared.screen_handler).clone() {
            Some(handler) => {
                let in_shared = shared.clone();
                let in_started = started.clone();
                let in_events = shared.events.clone();
                let in_conn = conn.clone();
                let in_name = name.clone();
                Ok(Arc::new(move |request: atic_sync::video::ScreenRequest| -> std::result::Result<atic_sync::video::ScreenSource, String> {
                    let source = handler(request)?;
                    lock(&in_shared.watching).insert(ask, (id, in_conn.clone()));
                    in_started.store(true, Ordering::Relaxed);
                    tracing::info!("{in_name} empezó a ver esta pantalla");
                    let _ = in_events.send(Event::ScreenWatched { ask, id, name: in_name.clone(), on: true });
                    // Con vista activa, el control puede pasar a `On` (si el
                    // permiso y el área ya estaban puestos).
                    refresh_control(&in_shared, id);
                    Ok(source)
                }))
            }
            None => Err("Este equipo no comparte su pantalla.".into()),
        },
        Answer::No => Err("No aceptaron compartir la pantalla.".into()),
        Answer::Timeout => Err("No contestaron a tiempo.".into()),
        Answer::Gone => unreachable!(),
    };
    if let Err(e) = atic_sync::video::serve_screen(conn, share).await {
        tracing::debug!("la pantalla para {name} terminó: {e:#}");
    }
    if started.load(Ordering::Relaxed) {
        lock(&shared.watching).remove(&ask);
        tracing::info!("{name} dejó de ver esta pantalla");
        let _ = shared.events.send(Event::ScreenWatched { ask, id, name, on: false });
        // Sin vista, su control termina en `Off`.
        refresh_control(&shared, id);
    }
}

/// Atiende una sesión hasta que se corta: inyecta lo que llega, devuelve el
/// cursor, escribe el portapapeles del otro y manda lo que toque por ella.
/// `outgoing`: la abrió este equipo.
async fn run_session(shared: Arc<Shared>, peer: EndpointId, session: Session, outgoing: bool) {
    let Session { conn, mut send, mut recv, hello } = session;
    let Msg::Hello { name, os, layout, caps, place, layout_rev, layout3: hello_doc, .. } = hello else { return };
    let name = clean_name(&name);
    let layout2 = caps.iter().any(|c| c == CAP_LAYOUT2);
    let ping = caps.iter().any(|c| c == CAP_PING);
    let held = caps.iter().any(|c| c == CAP_HELD);
    let clip_stream = caps.iter().any(|c| c == CAP_CLIP_STREAM);
    let clip2 = caps.iter().any(|c| c == CAP_CLIP2);
    let screen = caps.iter().any(|c| c == CAP_SCREEN);
    let screen_control = caps.iter().any(|c| c == CAP_SCREEN_CONTROL);
    let ask_cap = caps.iter().any(|c| c == CAP_ASK);
    let blocked_cap = caps.iter().any(|c| c == CAP_BLOCKED);
    let yield_cap = caps.iter().any(|c| c == CAP_YIELD);
    let approach_cap = caps.iter().any(|c| c == CAP_APPROACH);
    let layout3_cap = caps.iter().any(|c| c == CAP_LAYOUT3);
    let xfer2_cap = caps.iter().any(|c| c == CAP_XFER2);
    let migrate_cap = xfer2_cap && caps.iter().any(|c| c == CAP_MIGRATE);
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let link_id = shared.next_link.fetch_add(1, Ordering::Relaxed);
    let link = Link { id: link_id, tx: tx.clone(), conn: conn.clone(), outgoing, layout2, layout3: layout3_cap, held, clip_stream, clip2, screen, screen_control, ask: ask_cap, shares_clipboard: true, approach: approach_cap, xfer2: xfer2_cap, migrate: migrate_cap };
    // `None`: sobra (ya hay una mejor). `Some(old)`: queda esta; `old`, la que reemplazó.
    let registered = {
        let mut links = lock(&shared.links);
        let keep = links.get(&peer).is_none_or(|old| replaces(outgoing, old.outgoing, shared.node.id(), peer));
        keep.then(|| links.insert(peer, link))
    };
    let Some(replaced) = registered else {
        tracing::debug!("sesión repetida con {name}: se cierra");
        conn.close(CLOSE_DUPLICATE.into(), b"repetida");
        return;
    };
    match replaced {
        Some(old) => {
            old.conn.close(CLOSE_DUPLICATE.into(), b"repetida");
            // La sesión nueva no sabe que el cursor estaba allá (su `Enter` fue por la vieja):
            // si aquí seguía en el otro, quedaría tragando el mouse y el teclado hacia un
            // equipo que ya no los inyecta, y el latido no lo notaría porque este sí contesta.
            // El cursor vuelve a este equipo y la sesión nueva parte limpia.
            session_replaced(&shared, peer);
        }
        None => {
            let _ = shared.events.send(Event::Connected { id: peer, name: name.clone() });
            update_connected(&shared);
        }
    }
    tell_grants(&shared, Some(peer));
    // Con el vínculo arriba, el control de pantalla de `peer` se recalca
    // (quizá el permiso y el área ya estaban puestos).
    refresh_control(&shared, peer);
    // De qué lado dice estar. Una versión anterior solo lo dice si comparte.
    // Si trajo el documento, manda él y el lado suelto no se aplica (quedaría
    // pegado al centro pisando el orden libre); si no, vale el lado como hoy.
    if let Some(doc) = hello_doc {
        heard_layout3(&shared, peer, doc);
    } else {
        let claim = if layout2 { place.map(|side| Placement { side, rev: layout_rev }) } else { layout.map(|side| Placement { side, rev: 0 }) };
        if let Some(theirs) = claim {
            heard_layout(&shared, peer, theirs, layout2);
        }
    }
    // Con el documento ya en casa (quizá ajustado al recibir el suyo), se le
    // manda el vigente a un vínculo capaz, por si el saludo salió antes.
    if layout3_cap {
        let doc = current_doc(&shared);
        if !doc.devices.is_empty() {
            let _ = tx.send(Msg::Layout3 { doc });
        }
    }
    if layout.is_some() {
        if let Some(placement) = lock(&shared.layouts).get(&peer).copied() {
            let _ = shared.events.send(Event::PeerShares { id: peer, side: placement.side });
        }
    }
    // Lo último que se oyó del otro (cualquier mensaje).
    let heard = Arc::new(Mutex::new(Instant::now()));
    let pinger = ping.then(|| tokio::spawn(keep_alive(shared.clone(), peer, link_id, tx.clone(), heard.clone(), conn.clone())));
    let writer = {
        let conn = conn.clone();
        tokio::spawn(async move {
            loop {
                let Some(first) = rx.recv().await else { break };
                // Todo lo que ya está en la cola va en un solo envío, y los
                // `Move` seguidos se juntan sumando sus deltas (un evento que
                // no es `Move` corta la fusión y va después).
                let mut batch = Vec::with_capacity(4);
                coalesce(first, &mut rx, &mut batch);
                let mut buf = Vec::new();
                let mut ok = true;
                for msg in &batch {
                    match encode_frame(msg) {
                        Ok(bytes) => buf.extend_from_slice(&bytes),
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok || send.write_all(&buf).await.is_err() || send.flush().await.is_err() {
                    break;
                }
            }
            conn.close(0u32.into(), b"");
        })
    };
    // Los archivos y las imágenes del portapapeles llegan por corrientes aparte.
    let receiver = tokio::spawn(receive_streams(shared.clone(), peer, name.clone(), conn.clone()));
    // Los envíos `xfer2` llegan por corrientes bidi nuevas: la primera de esta
    // conexión ya la tomó la sesión al saludar (en `accept_session`, antes de
    // llegar aquí), así que todo `accept_bi` que sigue es un envío de archivos.
    let bi_receiver = tokio::spawn(receive_bi_streams(shared.clone(), peer, name.clone(), conn.clone()));
    let mut target = Target::new(os);
    target.set_yield_capable(yield_cap);
    target.set_layout3_capable(layout3_cap);
    target.set_screen_area(screen_area_for(&shared, peer));
    // El mouse del otro está en este equipo.
    let mut controlled = false;
    // Por qué lado de este entró (para dibujar su salida).
    let mut entry_side: Option<Side> = None;
    // Lo último que el cursor del otro avisó de su cercanía a un borde de
    // este equipo: al entrar (o al cortarse la sesión) se apaga una vez.
    let mut last_approach: Option<(Side, f64, f32)> = None;
    let mut local_use = shared.local_use.subscribe();
    let mut control_changed = shared.screen_control_watch.subscribe();
    // La sesión se lee en su propia tarea: `read_msg` usa `read_exact`, que no
    // aguanta que lo corten a medias (cuando otra rama del `select!` gana, los
    // bytes ya leídos se pierden y la sesión queda desfasada). El canal sí se
    // puede cancelar sin perder nada.
    let (incoming_tx, mut incoming_rx) = mpsc::channel(SESSION_QUEUE);
    let reader = tokio::spawn(async move {
        loop {
            let got = read_msg(&mut recv).await;
            let last = !matches!(got, Ok(Some(_)));
            if incoming_tx.send(got).await.is_err() || last {
                return;
            }
        }
    });
    enum Step {
        Incoming(Incoming),
        LocalUse,
        ControlChanged,
        End,
    }
    loop {
        // Lo que llega del otro, o el aviso de que alguien usó este equipo
        // localmente mientras el otro lo controla: se cede al tiro (C1). Un
        // aviso que llega entre mensajes queda marcado en el `watch` para la
        // próxima vuelta en vez de perderse.
        let step = tokio::select! {
            got = incoming_rx.recv() => match got {
                Some(Ok(Some(incoming))) => Step::Incoming(incoming),
                Some(Ok(None)) | None => Step::End,
                Some(Err(e)) => {
                    tracing::debug!("la sesión con {name} terminó: {e:#}");
                    Step::End
                }
            },
            Ok(()) = local_use.changed() => Step::LocalUse,
            Ok(()) = control_changed.changed() => Step::ControlChanged,
        };
        if matches!(step, Step::ControlChanged) {
            // Cambió lo que `peer` puede hacer con esta pantalla: el área de
            // su `Target` sigue al estado (al quitarla se suelta lo apretado).
            target.set_screen_area(screen_area_for(&shared, peer));
            continue;
        }
        if matches!(step, Step::LocalUse) {
            if controlled {
                // La entrada física del dueño de este equipo gana: primero
                // se suelta todo lo inyectado y se deja de estar controlado;
                // después se le avisa al otro (`Yield`, o `Back` a uno viejo).
                if let Some(along) = target.yield_now() {
                    let msg = if yield_cap {
                        Msg::Yield { reason: YieldReason::LocalUse }
                    } else {
                        Msg::Back { along }
                    };
                    let _ = tx.send(msg);
                    if let Some(side) = entry_side {
                        tracing::info!(?side, along, "kvm: el cursor sale de este equipo de vuelta");
                        let _ = shared.events.send(Event::Crossed { arrival: false, side, along });
                    }
                }
                controlled = false;
                entry_side = None;
                shared.controlled_by_peer.store(false, Ordering::Relaxed);
                update_watch_local(&shared);
                update_connected(&shared);
                let _ = shared.events.send(Event::Controlled { id: peer, name: name.clone(), on: false });
                let _ = shared.events.send(Event::Reclaimed { id: peer, name: name.clone() });
                tracing::info!(peer = %name, "kvm: uso local en este equipo, el mouse del otro se fue");
            }
            // Uso local hace menos de 1,5 s: si `peer` controlaba esta
            // pantalla, pasa a `Paused` (y vuelve solo a `On`).
            refresh_control(&shared, peer);
            target.set_screen_area(screen_area_for(&shared, peer));
            continue;
        }
        let Step::Incoming(incoming) = step else { break };
        *lock(&heard) = Instant::now();
        // De una versión más nueva del otro: se salta.
        let Incoming::Msg(msg) = incoming else { continue };
        match msg {
            Msg::Layout { side, rev } => heard_layout(&shared, peer, Placement { side, rev }, true),
            Msg::Layout3 { doc } => heard_layout3(&shared, peer, doc),
            Msg::Exit { side, along } => {
                handle_exit_like(&shared, peer, link_id, side, along, true, &tx);
            }
            Msg::Control { state } => {
                // Lado que mira: el otro dice si puedo controlar su pantalla.
                lock(&shared.control_received).insert(peer, state);
                let _ = shared.events.send(Event::ScreenControl { id: peer, state });
            }
            Msg::Ask { what } => {
                if what != Access::Other {
                    let _ = shared.events.send(Event::AccessAsked { id: peer, name: name.clone(), what });
                }
            }
            Msg::Grants { clipboard } => {
                if let Some(link) = lock(&shared.links).get_mut(&peer) {
                    link.shares_clipboard = clipboard;
                }
            }
            Msg::Approach { side, along, near } => {
                let along = along.clamp(0.0, 1.0);
                let near = near.clamp(0.0, 1.0);
                last_approach = Some((side, along, near));
                let _ = shared.events.send(Event::Approach { id: peer, side, along, near });
            }
            Msg::Ping => {
                let _ = tx.send(Msg::Pong);
                // Además de estar vivo, que el otro sepa que de verdad lo controlan desde allá.
                if controlled && held {
                    let _ = tx.send(Msg::Held);
                }
            }
            Msg::Pong => {}
            Msg::Blocked { reason } => {
                // Desde cuándo está bloqueado allá (el vigilante trae el
                // cursor de vuelta solo si pasa de 2 s).
                {
                    let mut blocked = lock(&shared.peer_blocked);
                    let mine = blocked.as_ref().is_some_and(|(p, _)| *p == peer);
                    match reason {
                        Some(_) if !mine => *blocked = Some((peer, Instant::now())),
                        None if mine => *blocked = None,
                        _ => {}
                    }
                }
                let _ = shared.events.send(Event::Blocked { id: peer, name: name.clone(), reason, here: false });
            }
            Msg::Held => {
                if let Some(cross) = lock(&shared.cross).as_mut().filter(|c| c.link == link_id) {
                    cross.held = Some(Instant::now());
                }
            }
            Msg::Back { along } => {
                // Un `Back` de un viejo es el `Exit` por su lado de entrada: el
                // controlador decide igual (y si el documento no da arista,
                // vuelve como hoy, confirmándole con `Leave`).
                handle_exit_like(&shared, peer, link_id, Side::Right, along, false, &tx);
            }
            Msg::Yield { reason } => {
                // El equipo controlado cedió (uso local, ocupado o
                // bloqueado): el cursor vuelve a donde salió, como con
                // `Back`, pero con enfriamiento para no rebotar entrando y
                // saliendo mientras se empuja el borde. Vale solo el `Yield`
                // de la sesión por la que salió el cursor, igual que `Back`.
                let ours = lock(&shared.cross).as_ref().is_none_or(|c| c.link == link_id);
                if let Some(grab) = shared.grab.get().filter(|_| ours) {
                    if grab.is_remote() {
                        let exit = lock(&shared.cross).as_ref().map(|c| c.side);
                        let along = grab.exit_along();
                        tracing::info!(?reason, along, ?exit, "kvm: el otro equipo cedió el cursor");
                        grab.back(along);
                        grab.cool_down();
                        *lock(&shared.cross) = None;
                        let _ = tx.send(Msg::Leave);
                        if let Some(side) = exit {
                            let _ = shared.events.send(Event::Crossed { arrival: true, side, along });
                        }
                        let _ = shared.events.send(Event::Home);
                        let _ = shared.events.send(Event::Returned { id: peer, name: name.clone(), reason: returned_reason(reason) });
                    }
                }
            }
            Msg::ClipMeta { seq, kind, size, ts } => {
                // Lo que sigue por este canal (o por su corriente) es esta copia.
                // Los archivos copiados ya no se recuerdan aparte: su `seq`
                // viene dentro del `Offer`, así que un `ClipMeta` de archivos
                // (de una versión anterior) no deja huérfano que se le pegue
                // a la copia siguiente.
                if kind != ClipItemKind::Files {
                    lock(&shared.clip_pending).insert(peer, PendingClip { seq, kind, size, ts });
                }
            }
            Msg::ClipAck { seq } => {
                heard_clip_ack(&shared, peer, seq);
            }
            Msg::ClipText { .. } | Msg::ClipImage { .. } => {
                let pending = lock(&shared.clip_pending).remove(&peer);
                if shares_clipboard_with(&shared, &peer) {
                    let image = matches!(msg, Msg::ClipImage { .. });
                    let _ = shared.events.send(Event::Clipboard { id: peer, name: name.clone(), image });
                    let shared2 = shared.clone();
                    let name2 = name.clone();
                    let tx2 = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        finish_received_clip(&shared2, peer, &name2, &msg, pending, Some(&tx2));
                    });
                }
            }
            Msg::Hello { .. } => {}
            Msg::Migrate { msg } => migrate::heard(&shared, peer, &name, msg, &tx),
            msg => {
                let entering = matches!(msg, Msg::Enter { .. });
                let leaving = matches!(msg, Msg::Leave);
                let entry = if let Msg::Enter { side, along } = &msg { Some((*side, *along)) } else { None };
                // Al cruzar, el borde deja de ser solo una cercanía: se apaga
                // una vez si estaba encendido, para que no quede iluminado
                // mientras el cursor ya está aquí.
                if entering && last_approach.is_some_and(|(_, _, near)| near > 0.0) {
                    last_approach = None;
                    if let Some((side, along)) = entry {
                        let _ = shared.events.send(Event::Approach { id: peer, side, along: along.clamp(0.0, 1.0), near: 0.0 });
                    }
                }
                // Si hubo uso local hace menos de 1,5 s, `Target` no deja
                // entrar (`Busy`, o `Back` a uno viejo).
                if entering {
                    target.set_last_local_use(*lock(&shared.last_local_use));
                }
                // El área de control de pantalla al día con el estado de
                // `peer` antes de inyectar nada de él: con el control en
                // `On` pasan puntero, botones, rueda y teclas; si no, nada.
                target.set_screen_area(screen_area_for(&shared, peer));
                let reply = target.handle(msg);
                // `Busy` (ocupado) tampoco entra; sin poder inyectar, `Target`
                // no acepta el cursor y lo devuelve: no se cuenta como controlado.
                let refused = entering && matches!(reply, Some(Msg::Back { .. }) | Some(Msg::Yield { .. }));
                // Solo es falta de permiso si de verdad no se puede inyectar: a un equipo viejo
                // también se le contesta `Back` cuando este está en uso (`Busy`).
                if refused && !target.can_inject_now() {
                    let _ = shared.events.send(Event::Error("falta el permiso para mover el mouse y el teclado en este equipo".into()));
                }
                let entering = entering && !refused;
                let gone = leaving || matches!(reply, Some(Msg::Back { .. }));
                if entering != controlled && (entering || gone) {
                    // Se va devolviendo el cursor por donde entró: la salida, antes de avisar
                    // que ya no lo controlan (así el aviso sabe de qué equipo se va).
                    if gone {
                        if let (Some(Msg::Back { along }), Some(side)) = (&reply, entry_side) {
                            tracing::info!(?side, along, "kvm: el cursor sale de este equipo de vuelta");
                            let _ = shared.events.send(Event::Crossed { arrival: false, side, along: *along });
                        }
                    }
                    controlled = entering;
                    entry_side = entry.map(|(side, _)| side).filter(|_| controlled);
                    tracing::info!(peer = %name, controlled, "kvm: el mouse del otro {}", if controlled { "entra a este equipo" } else { "se va de este equipo" });
                    shared.controlled_by_peer.store(controlled, Ordering::Relaxed);
                    // Mientras lo controla el otro, el gancho vigila si el
                    // dueño usa su equipo (y cede al tiro si pasa); también
                    // si alguien controla esta pantalla.
                    update_watch_local(&shared);
                    // Lo que se usó antes de que entrara no cuenta.
                    local_use.borrow_and_update();
                    update_connected(&shared);
                    let _ = shared.events.send(Event::Controlled { id: peer, name: name.clone(), on: controlled });
                    if let Some((side, along)) = entry.filter(|_| controlled) {
                        tracing::info!(?side, along, "kvm: el cursor entra a este equipo");
                        let _ = shared.events.send(Event::Crossed { arrival: true, side, along });
                    }
                }
                // Lo que no deja inyectar: se muestra aquí y se le dice al otro (la pantalla
                // segura tapa todo en esta; el otro sí puede mostrarlo).
                if let Some(reason) = target.take_blocked() {
                    tracing::info!(?reason, "kvm: el sistema {} mover el mouse y el teclado aquí", if reason.is_some() { "no deja" } else { "vuelve a dejar" });
                    let _ = shared.events.send(Event::Blocked { id: peer, name: name.clone(), reason, here: true });
                    if blocked_cap {
                        let _ = tx.send(Msg::Blocked { reason });
                    }
                }
                if let Some(reply) = reply {
                    let _ = tx.send(reply);
                }
                // Un arrastre con el botón apretado llegó al borde de vuelta: si trae archivos
                // van al equipo que lo controla (a Descargas, como cuando se arrastra desde
                // allá), y después el cursor vuelve por donde entró.
                if let Some((side, along)) = target.take_edge_exit() {
                    let (shared, tx) = (shared.clone(), tx.clone());
                    tokio::spawn(async move {
                        let paths = tokio::task::spawn_blocking(sys::dragged_files).await.unwrap_or_default();
                        if !paths.is_empty() {
                            tracing::info!(n = paths.len(), "kvm: archivos arrastrados hacia el equipo que controla");
                            send_files(shared, peer, paths, Purpose::Drop, None).await;
                        }
                        let _ = tx.send(if layout3_cap { Msg::Exit { side, along } } else { Msg::Back { along } });
                    });
                }
            }
        }
    }
    target.release_all();
    if let Some(reason) = target.take_blocked() {
        let _ = shared.events.send(Event::Blocked { id: peer, name: name.clone(), reason, here: true });
    }
    // El gancho deja de vigilar por esta sesión si nada más lo necesita
    // (el mouse compartido o un control de pantalla): se mira al final.
    {
        let mut blocked = lock(&shared.peer_blocked);
        if blocked.as_ref().is_some_and(|(p, _)| *p == peer) {
            *blocked = None;
        }
    }
    reader.abort();
    receiver.abort();
    bi_receiver.abort();
    if let Some(pinger) = pinger {
        pinger.abort();
    }
    if controlled {
        shared.controlled_by_peer.store(false, Ordering::Relaxed);
        update_connected(&shared);
        let _ = shared.events.send(Event::Controlled { id: peer, name: name.clone(), on: false });
    }
    writer.abort();
    conn.close(0u32.into(), b"");
    let removed = {
        let mut links = lock(&shared.links);
        let mine = links.get(&peer).is_some_and(|l| l.id == link_id);
        if mine {
            links.remove(&peer);
        }
        mine
    };
    update_watch_local(&shared);
    if removed {
        update_connected(&shared);
        // Lado que mira: si el otro decía que se podía controlar su
        // pantalla, al caerse el vínculo ya no se puede.
        let received = lock(&shared.control_received).get(&peer).copied().unwrap_or(ControlState::Off);
        if matches!(received, ControlState::On | ControlState::Paused) {
            lock(&shared.control_received).insert(peer, ControlState::Off);
            let _ = shared.events.send(Event::ScreenControl { id: peer, state: ControlState::Off });
        }
        // Sin sesión ya no viene ningún «me alejé»: el borde queda apagado.
        if let Some((side, along, _near)) = last_approach.filter(|(_, _, near)| *near > 0.0) {
            let _ = shared.events.send(Event::Approach { id: peer, side, along, near: 0.0 });
        }
        let _ = shared.events.send(Event::Disconnected { id: peer, name });
    }
    // Lado que comparte: sin vínculo capaz, su control termina en `Off`.
    refresh_control(&shared, peer);
}

/// Por qué el cursor que está en el otro equipo ya no tiene a quién obedecer, si es el caso.
/// `now` entra como parámetro para probarlo. `link`: la sesión actual con el otro, con su id y
/// si manda [`Msg::Held`]. `cross`: la sesión por la que salió el cursor.
fn cross_lost(cross: &Cross, link: Option<(u64, bool)>, now: Instant) -> Option<&'static str> {
    let Some((id, confirms)) = link else {
        return Some("la sesión se cortó");
    };
    if id != cross.link {
        return Some("la sesión cambió");
    }
    // Sin confirmación no se puede saber si el otro lo controla: el `Pong` solo dice que vive.
    if confirms && now.duration_since(cross.held.unwrap_or(cross.since)) > PING_LOST {
        return Some("el otro equipo no confirma que lo controla");
    }
    None
}

/// Vigila el cursor que está en el otro equipo, una vez por segundo y sin depender de ninguna
/// sesión: si la sesión por la que salió ya no es la actual, se cortó, o el otro no confirma
/// tenerlo, el mouse y el teclado vuelven a este equipo. Es la red de seguridad de todo lo
/// demás (latido, `Back`, sesiones reemplazadas), que fallaban cada uno por su lado.
async fn watchdog(shared: Arc<Shared>) {
    // Desde cuándo se ve el cursor fuera sin que el cruce esté anotado (la anotación llega un
    // instante después de que el gancho lo cruza).
    let mut unlogged: Option<Instant> = None;
    loop {
        tokio::time::sleep(WATCH_EVERY).await;
        let Some(grab) = shared.grab.get() else { continue };
        if !grab.is_remote() {
            unlogged = None;
            *lock(&shared.peer_blocked) = None;
            continue;
        }
        // El equipo que importa es donde está el cursor ahora (en una cadena
        // puede ser un salto más allá del primero con que se comparte).
        let Some(peer) = lock(&shared.cross)
            .as_ref()
            .map(|c| c.peer)
            .or_else(|| grab.remote_peer())
            .or_else(|| share_peers_of(&shared).first().copied())
        else {
            tracing::warn!("el cursor estaba en el otro equipo sin compartir: vuelve");
            disconnect_grab(&shared, grab);
            continue;
        };
        // En un equipo virtual no hay sesión que vigilar ni confirmación que
        // esperar (ni `Ping`/`Held`): el cursor está bien allá mientras el
        // virtual siga puesto.
        if is_virtual(&shared, peer) {
            unlogged = None;
            continue;
        }
        let link = lock(&shared.links).get(&peer).map(|l| (l.id, l.held, l.conn.clone()));
        let now = Instant::now();
        // El otro equipo lleva bloqueado más de 2 s con el cursor allá (p. ej.
        // la pantalla segura de Windows): vuelve solo, con motivo `Blocked`.
        let blocked_since = lock(&shared.peer_blocked).as_ref().filter(|(p, _)| *p == peer).map(|(_, at)| *at);
        if blocked_too_long(blocked_since, now) {
            tracing::info!("el otro equipo sigue sin poder mover el mouse: el cursor vuelve a este equipo");
            *lock(&shared.peer_blocked) = None;
            grab.recall_with(ReturnReason::Blocked);
            continue;
        }
        let reason = match lock(&shared.cross).as_ref() {
            Some(cross) => {
                unlogged = None;
                cross_lost(cross, link.as_ref().map(|(id, held, _)| (*id, *held)), now)
            }
            None => match *unlogged.get_or_insert(now) {
                since if now.duration_since(since) > PING_LOST => Some("no quedó anotado por qué sesión salió"),
                _ => None,
            },
        };
        let Some(reason) = reason else { continue };
        tracing::warn!("{reason}: el cursor vuelve a este equipo");
        unlogged = None;
        // Una sesión que no confirma se cierra: `connect_loop` la reabre y parte limpia.
        if let Some((_, _, conn)) = link.filter(|_| reason.starts_with("el otro")) {
            conn.close(CLOSE_SILENT.into(), b"sin confirmar");
        }
        disconnect_grab(&shared, grab);
        update_connected(&shared);
    }
}

/// Cuenta las preguntas sin respuesta de una sesión sin el cursor allá. Son
/// vueltas y no tiempo transcurrido: al despertar de una suspensión el reloj
/// ya avanzó, y el otro todavía no tuvo cómo contestar.
#[derive(Default)]
struct IdleProbe {
    rounds: u32,
    missed: u32,
    /// Cuándo se había oído al otro por última vez al hacer la pregunta anterior.
    asked: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum Probe {
    Wait,
    Ask,
    Dead,
}

impl IdleProbe {
    /// Una vuelta más; `heard`: la última vez que llegó algo del otro.
    fn round(&mut self, heard: Instant) -> Probe {
        self.rounds += 1;
        if self.rounds < IDLE_PING_ROUNDS {
            return Probe::Wait;
        }
        self.rounds = 0;
        self.missed = if self.asked == Some(heard) { self.missed + 1 } else { 0 };
        self.asked = Some(heard);
        if self.missed >= IDLE_PING_MISSED { Probe::Dead } else { Probe::Ask }
    }
}

/// Con el cursor de este equipo en `peer`, le pregunta cada segundo si sigue
/// ahí. Si deja de contestar (se colgó, se durmió o se cortó la red), se
/// cierra la sesión: el mouse y el teclado vuelven a este equipo enseguida en
/// vez de quedar tragados hasta que QUIC note el corte, y `connect_loop`
/// vuelve a conectar. Sin el cursor allá pregunta más lento ([`IdleProbe`]):
/// tras un corte largo QUIC puede dejar la sesión abierta sin ninguna ruta, y
/// mientras figure conectada nadie la reabre.
async fn keep_alive(shared: Arc<Shared>, peer: EndpointId, link_id: u64, tx: UnboundedSender<Msg>, heard: Arc<Mutex<Instant>>, conn: Connection) {
    let mut asking = false;
    let mut idle = IdleProbe::default();
    loop {
        tokio::time::sleep(PING_EVERY).await;
        let away = shared.grab.get().is_some_and(|g| {
            g.is_remote()
                && (g.remote_peer() == Some(peer)
                    || lock(&shared.cross).as_ref().is_some_and(|c| c.peer == peer && c.link == link_id)
                    || (g.remote_peer().is_none() && lock(&shared.cross).is_none() && share_peers_of(&shared).contains(&peer)))
        }) && lock(&shared.links).get(&peer).is_some_and(|l| l.id == link_id);
        if !away {
            asking = false;
            let last = *lock(&heard);
            match idle.round(last) {
                Probe::Wait => {}
                Probe::Ask => {
                    let _ = tx.send(Msg::Ping);
                }
                Probe::Dead => {
                    tracing::info!("{} no contesta: se cierra la sesión", peer.fmt_short());
                    conn.close(CLOSE_SILENT.into(), b"sin respuesta");
                    return;
                }
            }
            continue;
        }
        idle = IdleProbe::default();
        if !asking {
            // Se cuenta desde que se empieza a preguntar.
            asking = true;
            *lock(&heard) = Instant::now();
        } else if lock(&heard).elapsed() > PING_LOST {
            tracing::info!("{} no contesta: el cursor vuelve", peer.fmt_short());
            conn.close(CLOSE_SILENT.into(), b"sin respuesta");
            return;
        }
        let _ = tx.send(Msg::Ping);
    }
}

/// Un envío que sale: lo que hay que mandar, con el id local de los eventos
/// y la señal de cancelación del usuario.
struct OutJob {
    peer: EndpointId,
    local: u64,
    name: String,
    count: usize,
    total: u64,
    offer: files::Offer,
    sources: Vec<PathBuf>,
    /// La huella de cada archivo de origen al listarlo (mismo orden que
    /// `sources`): un intento `xfer2` que encuentra otra cosa falla, no
    /// mezcla versiones.
    fingerprints: Vec<(u64, Option<SystemTime>)>,
    /// El otro anunció `xfer2` al empezar este envío: manda, espera el
    /// `Resume`, reanuda si se corta y solo termina con el `Ack`.
    xfer2: bool,
    cancel: CancelSignal,
    /// Si es de un traspaso de reuniones.
    tag: Option<migrate::Tag>,
}

/// Cómo terminó UN intento de mandar (de `xfer2` o de antes de él). Lo
/// definitivo lo decide [`run_outgoing`].
enum SendAttempt {
    Done,
    CancelledHere,
    CancelledByPeer,
    /// Se cortó el enlace a mitad (o el intento ni siquiera partió): con
    /// `xfer2` el trabajo se guarda y se reintenta cuando vuelva el vínculo.
    /// El número es lo avanzado confirmado (`have`) al cortarse: si avanzó
    /// desde la vez anterior, la pausa parte de cero.
    Disconnected(anyhow::Error, u64),
    /// Cualquier otra falla (un archivo que no se pudo leer, p. ej.).
    Failed(anyhow::Error),
    /// El otro lado falló de verdad ([`XferMsg::Failed`]): su motivo, ya
    /// limpio y recortado, va a `FilesFailed` al tiro, sin reintentar.
    FailedPeer(String),
}

/// Cancelado en pausa, el otro no tiene cómo saberlo: guardaría lo parcial hasta que
/// venza. Si el vínculo vuelve antes de eso, se abre el mismo envío y se corta con
/// [`XFER_CANCELLED`], para que lo borre al tiro. Si no vuelve, lo borra su plazo.
async fn tell_paused_cancel(shared: &Shared, job: &OutJob) {
    let deadline = Instant::now() + XFER_KEEP_INCOMING;
    while Instant::now() < deadline && shared.node.peer(&job.peer).is_some() {
        let link = lock(&shared.links).get(&job.peer).filter(|l| l.xfer2 && (job.tag.is_none() || l.migrate) && l.conn.close_reason().is_none()).map(|l| l.conn.clone());
        let Some(conn) = link else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        let told = async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &job.offer).await?;
            // Con su respuesta ya leyó el `Offer`: un reset antes se lo podría llevar.
            let _ = read_frame::<_, XferMsg>(&mut recv).await?;
            let _ = send.reset(XFER_CANCELLED.into());
            anyhow::Ok(())
        };
        if matches!(tokio::time::timeout(XFER_RESUME_TIMEOUT, told).await, Ok(Ok(()))) {
            return;
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// Manda archivos a `peer` por su sesión. Los copiados que pasan de
/// [`MAX_CLIP_FILES`] no se mandan (se avisa).
async fn send_files(shared: Arc<Shared>, peer: EndpointId, paths: Vec<PathBuf>, purpose: Purpose, clip_seq: Option<u64>) {
    let Some(link) = lock(&shared.links).get(&peer).map(|l| (l.conn.clone(), l.xfer2)) else {
        return fail(&shared, None, "no hay una conexión con ese equipo".into());
    };
    let name = shared.node.peer(&peer).map(|p| p.name).unwrap_or_default();
    let listed = tokio::task::spawn_blocking(move || {
        let (offer, sources) = files::collect(&paths, purpose)?;
        let fingerprints = sources.iter().map(|s| files::source_fingerprint(s)).collect();
        Ok::<_, anyhow::Error>((offer, sources, fingerprints))
    })
    .await;
    let (mut offer, sources, fingerprints) = match listed {
        Ok(Ok(listed)) => listed,
        Ok(Err(e)) => return fail(&shared, None, format!("{e:#}")),
        Err(e) => return fail(&shared, None, e.to_string()),
    };
    let bytes = offer.total();
    if purpose == Purpose::Clipboard && bytes > MAX_CLIP_FILES {
        tracing::info!("lo copiado pesa {bytes} bytes: no se manda solo");
        let _ = shared.events.send(Event::ClipboardTooBig { kind: ClipKind::Files, size: usize::try_from(bytes).unwrap_or(usize::MAX) });
        return;
    }
    let xfer2 = link.1;
    if xfer2 {
        offer.id = wire_id();
    }
    if purpose == Purpose::Clipboard {
        offer.clip_seq = clip_seq;
    }
    let local = shared.next_xfer.fetch_add(1, Ordering::Relaxed);
    let count = offer.entries.iter().filter(|e| !e.dir).count();
    let cancel = CancelSignal::new();
    lock(&shared.xfers).insert(local, XferHandle { cancel: cancel.clone(), peer, migrate: None });
    let _ = shared.events.send(Event::FilesSending { xfer: local, id: peer, name: name.clone(), count, bytes, purpose });
    run_outgoing(shared, OutJob { peer, local, name, count, total: bytes, offer, sources, fingerprints, xfer2, cancel, tag: None }).await;
}

/// El id del cable de un envío `xfer2`: aleatorio y distinto de cero (un
/// `Offer` viejo llega con 0).
fn wire_id() -> u64 {
    loop {
        let mut b = [0u8; 8];
        match getrandom::fill(&mut b) {
            Ok(()) => {
                let v = u64::from_le_bytes(b);
                if v != 0 {
                    return v;
                }
            }
            Err(_) => return now_ms() ^ ((std::process::id() as u64) << 32) | 1,
        }
    }
}

fn fail(shared: &Shared, xfer: Option<u64>, reason: String) {
    tracing::warn!("archivos: {reason}");
    let _ = shared.events.send(Event::FilesFailed { xfer, reason });
}

/// Quita el envío de los en curso y avisa su evento final.
fn end_xfer(shared: &Shared, local: u64, tag: Option<&migrate::Tag>, event: Event) {
    lock(&shared.xfers).remove(&local);
    migrate::xfer_event(shared, tag, event);
}

/// Avisa el avance si toca (a lo más 4 por segundo; el primero y el final,
/// siempre), con los bytes por segundo promediados.
fn emit_progress(shared: &Shared, job: &OutJob, have: u64, meter: &mut ProgressMeter) {
    let now = Instant::now();
    let total = job.total;
    if meter.due(now, have, total) {
        let bps = meter.mark(now, have);
        migrate::xfer_event(shared, job.tag.as_ref(), Event::FilesProgress { xfer: job.local, outgoing: true, have, total, bps });
    }
}

/// Si este error de lectura de una corriente es la cancelación del otro lado
/// (el código [`XFER_CANCELLED`] con que reseteó su escritura).
fn read_was_cancel(e: &iroh::endpoint::ReadExactError) -> bool {
    use iroh::endpoint::ReadError;
    matches!(e, iroh::endpoint::ReadExactError::ReadError(ReadError::Reset(code)) if code.into_inner() == XFER_CANCELLED as u64)
}

/// Si este error de lectura es el reseteo de falla del emisor
/// ([`XFER_FAILED`]): su corriente ya no sigue, pero no es un corte.
fn read_was_failed(e: &iroh::endpoint::ReadExactError) -> bool {
    use iroh::endpoint::ReadError;
    matches!(e, iroh::endpoint::ReadExactError::ReadError(ReadError::Reset(code)) if code.into_inner() == XFER_FAILED as u64)
}

/// Si este error de escritura es que el otro dejó de recibir con
/// [`XFER_CANCELLED`] (cerró su lectura al cancelar).
fn write_was_cancel(e: &iroh::endpoint::WriteError) -> bool {
    use iroh::endpoint::WriteError;
    matches!(e, WriteError::Stopped(code) if code.into_inner() == XFER_CANCELLED as u64)
}

/// Si este error (de leer un frame, ya con contexto) es el reseteo de
/// cancelación del otro lado: pasa cuando cancela antes de que alcancemos a
/// leer su `Offer`.
fn is_cancel_read(e: &anyhow::Error) -> bool {
    use iroh::endpoint::ReadError;
    e.chain()
        .find_map(|c| c.downcast_ref::<std::io::Error>())
        .and_then(|io| io.get_ref())
        .and_then(|r| r.downcast_ref::<ReadError>())
        .is_some_and(|r| matches!(r, ReadError::Reset(code) if code.into_inner() == XFER_CANCELLED as u64))
}

/// Lleva un envío que sale hasta su evento final. Con `xfer2`, si el enlace
/// se corta a mitad guarda el trabajo ([`Event::FilesPaused`]) y lo reintenta
/// solo cuando vuelve a haber vínculo con ese equipo (una sesión nueva), con
/// el mismo id del cable; vencidos [`XFER_RESUME_WAIT`], falla. Sin `xfer2`,
/// un intento y nada más, como siempre. Devuelve `true` si se dio por perdido
/// el enlace (no volvió a tiempo, o el equipo se olvidó).
async fn run_outgoing(shared: Arc<Shared>, job: OutJob) -> bool {
    let tag = job.tag.as_ref();
    let mut pause = PauseTracker::new();
    loop {
        // El vínculo de ESTE intento: si se corta, se espera uno distinto a
        // este, aunque la sesión nueva ya esté arriba cuando volvamos aquí.
        // A quien no entiende el traspaso no se le manda nada de él.
        if tag.is_some() && lock(&shared.links).get(&job.peer).is_some_and(|l| !l.migrate) {
            end_xfer(&shared, job.local, tag, Event::FilesFailed { xfer: Some(job.local), reason: "el otro equipo no puede recibir reuniones: actualiza Atic allá".into() });
            return false;
        }
        let link = lock(&shared.links).get(&job.peer).map(|l| (l.conn.clone(), l.xfer2, l.id));
        let (attempt, attempt_link) = match &link {
            Some((conn, peer_xfer2, link_id)) if job.xfer2 && *peer_xfer2 => (send_attempt_xfer2(&shared, &job, conn.clone()).await, Some(*link_id)),
            Some((conn, _, link_id)) => (send_attempt_legacy(&shared, &job, conn.clone()).await, Some(*link_id)),
            None => (SendAttempt::Disconnected(anyhow::anyhow!("no hay una conexión con ese equipo"), pause.last_have), None),
        };
        match attempt {
            SendAttempt::Done => {
                end_xfer(&shared, job.local, tag, Event::FilesSent { xfer: job.local, id: job.peer, name: job.name.clone(), count: job.count });
                return false;
            }
            SendAttempt::CancelledHere => {
                end_xfer(&shared, job.local, tag, Event::FilesCancelled { xfer: job.local, outgoing: true, by_peer: false });
                return false;
            }
            SendAttempt::CancelledByPeer => {
                end_xfer(&shared, job.local, tag, Event::FilesCancelled { xfer: job.local, outgoing: true, by_peer: true });
                return false;
            }
            SendAttempt::Failed(e) => {
                end_xfer(&shared, job.local, tag, Event::FilesFailed { xfer: Some(job.local), reason: format!("{e:#}") });
                return false;
            }
            SendAttempt::FailedPeer(reason) => {
                end_xfer(&shared, job.local, tag, Event::FilesFailed { xfer: Some(job.local), reason });
                return false;
            }
            SendAttempt::Disconnected(e, have) => {
                if !job.xfer2 {
                    end_xfer(&shared, job.local, tag, Event::FilesFailed { xfer: Some(job.local), reason: format!("{e:#}") });
                    return false;
                }
                // A guardar el trabajo: se reintenta con la sesión NUEVA que
                // aparezca con este equipo (la que se cortó no sirve). La
                // espera no pasa de `XFER_RESUME_WAIT` desde el corte; si el
                // intento avanzó, la pausa vuelve a partir de cero.
                if pause.al_cortarse(have, attempt_link.is_some() && have > 0, Instant::now()) {
                    migrate::xfer_event(&shared, tag, Event::FilesPaused { xfer: job.local, outgoing: true });
                }
                tracing::info!("el envío {} a «{}» quedó pausado: {e:#}", job.local, job.name);
                let failed_link = attempt_link;
                let mut last_try: Option<Instant> = None;
                let mut connecting: Option<oneshot::Receiver<()>> = None;
                loop {
                    if shared.node.peer(&job.peer).is_none() {
                        end_xfer(&shared, job.local, tag, Event::FilesFailed { xfer: Some(job.local), reason: "ese equipo se olvidó: el envío no puede seguir".into() });
                        return true;
                    }
                    if job.cancel.is_cancelled() {
                        end_xfer(&shared, job.local, tag, Event::FilesCancelled { xfer: job.local, outgoing: true, by_peer: false });
                        tell_paused_cancel(&shared, &job).await;
                        return false;
                    }
                    if pause.vencio(Instant::now(), XFER_RESUME_WAIT) {
                        end_xfer(&shared, job.local, tag, Event::FilesFailed { xfer: Some(job.local), reason: "se cortó la conexión y no se pudo reanudar a tiempo".into() });
                        return true;
                    }
                    if lock(&shared.links).get(&job.peer).is_some_and(|l| failed_link != Some(l.id)) {
                        break;
                    }
                    // Nadie reconecta si la sesión venía de `Service::connect`
                    // (sin compartir): se intenta abrirla cada `RETRY`, sin
                    // duplicar el conector de `share` si ya está andando.
                    if let Some(rx) = connecting.as_mut() {
                        if rx.try_recv().is_ok() {
                            connecting = None;
                        }
                    }
                    let now = Instant::now();
                    if connecting.is_none()
                        && lock(&shared.links).get(&job.peer).is_none()
                        && !lock(&shared.connectors).contains_key(&job.peer)
                        && last_try.is_none_or(|at| now.duration_since(at) >= RETRY)
                    {
                        last_try = Some(now);
                        connecting = Some(spawn_reconnect_attempt(shared.clone(), job.peer));
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    }
}

/// UN intento a lo de antes (equipo sin `xfer2`): corriente de un solo
/// sentido, el `Offer` y detrás los bytes; al cerrar limpio, se da por
/// enviado (sin confirmación del otro, como siempre). Sí hay avance por
/// bytes escritos y cancelación local (reseteando la corriente).
async fn send_attempt_legacy(shared: &Shared, job: &OutJob, conn: Connection) -> SendAttempt {
    let mut stream = match conn.open_uni().await {
        Ok(stream) => stream,
        Err(e) => return SendAttempt::Failed(e.into()),
    };
    if let Err(e) = write_frame(&mut stream, &job.offer).await {
        return if job.cancel.is_cancelled() { SendAttempt::CancelledHere } else { SendAttempt::Failed(e) };
    }
    let mut meter = ProgressMeter::new(0);
    let mut have: u64 = 0;
    emit_progress(shared, job, have, &mut meter);
    let mut buf = vec![0u8; files::CHUNK];
    for (entry, source) in job.offer.entries.iter().filter(|e| !e.dir).zip(&job.sources) {
        let mut file = match tokio::fs::File::open(source).await {
            Ok(file) => file,
            Err(e) => return SendAttempt::Failed(e.into()),
        };
        // Se manda lo que se anunció, ni más ni menos, aunque el archivo cambie mientras tanto.
        let mut left = entry.size;
        while left > 0 {
            let want = (left as usize).min(files::CHUNK);
            let n = match file.read(&mut buf[..want]).await {
                Ok(n) => n,
                Err(e) => return SendAttempt::Failed(e.into()),
            };
            let chunk = if n == 0 {
                buf[..want].fill(0);
                want
            } else {
                n
            };
            tokio::select! {
                _ = job.cancel.wait() => {
                    let _ = stream.reset(XFER_CANCELLED.into());
                    return SendAttempt::CancelledHere;
                }
                r = stream.write_all(&buf[..chunk]) => {
                    if let Err(e) = r {
                        return if job.cancel.is_cancelled() {
                            SendAttempt::CancelledHere
                        } else {
                            SendAttempt::Failed(e.into())
                        };
                    }
                }
            }
            left -= chunk as u64;
            have += chunk as u64;
            emit_progress(shared, job, have, &mut meter);
        }
    }
    if job.cancel.is_cancelled() {
        let _ = stream.reset(XFER_CANCELLED.into());
        return SendAttempt::CancelledHere;
    }
    match stream.finish() {
        Ok(()) => {}
        Err(e) => {
            return if job.cancel.is_cancelled() { SendAttempt::CancelledHere } else { SendAttempt::Failed(e.into()) };
        }
    }
    tokio::select! {
        _ = job.cancel.wait() => SendAttempt::CancelledHere,
        _ = stream.stopped() => SendAttempt::Done,
    }
}

/// UN intento `xfer2`: corriente bidi, el `Offer` con su `id`, se espera el
/// `Resume` del receptor, se mandan los bytes desde ahí (con el avance que el
/// receptor va confirmando), y solo se da por enviado al recibir el `Ack`.
/// Si el otro cancela (mensaje `Cancel` o cierre con [`XFER_CANCELLED`]),
/// se resetea la escritura y se deja de esperar; si se cancela aquí, lo mismo.
async fn send_attempt_xfer2(shared: &Shared, job: &OutJob, conn: Connection) -> SendAttempt {
    let (mut send, mut recv) = match conn.open_bi().await {
        Ok(pair) => pair,
        Err(e) => return SendAttempt::Disconnected(e.into(), 0),
    };
    // Un traspaso son gigas: el mouse, el teclado y el portapapeles van antes.
    if job.tag.is_some() {
        let _ = send.set_priority(-1);
    }
    tokio::select! {
        _ = job.cancel.wait() => {
            let _ = send.reset(XFER_CANCELLED.into());
            return SendAttempt::CancelledHere;
        }
        r = write_frame(&mut send, &job.offer) => {
            if let Err(e) = r {
                return if job.cancel.is_cancelled() { SendAttempt::CancelledHere } else { SendAttempt::Disconnected(e, 0) };
            }
        }
    }
    // Lo que contesta el receptor, en una tarea: el primer mensaje útil va
    // por un `oneshot` (el `Resume`, o un `Cancel`/`Failed` tempranero) y el
    // resto por un canal; `Cancel` y `Failed` además marcan su señal al
    // tiro, para que la escritura en curso lo note aunque nadie esté
    // leyendo el canal. El motivo de un `Failed` ajeno se limpia y se
    // recorta antes de guardarlo.
    let peer_cancel = CancelSignal::new();
    let peer_fail = CancelSignal::new();
    let peer_fail_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (first_tx, first_rx) = oneshot::channel::<XferMsg>();
    let (rest_tx, mut rest_rx) = mpsc::channel::<XferMsg>(XFER_REPLIES);
    {
        let peer_cancel = peer_cancel.clone();
        let peer_fail = peer_fail.clone();
        let peer_fail_reason = peer_fail_reason.clone();
        tokio::spawn(async move {
            let mut first = Some(first_tx);
            loop {
                match read_frame::<_, XferMsg>(&mut recv).await {
                    Ok(Some(msg)) => match &msg {
                        XferMsg::Resume { .. } if first.is_some() => {
                            if let Some(tx) = first.take() {
                                let _ = tx.send(msg);
                            }
                        }
                        XferMsg::Cancel => {
                            peer_cancel.cancel();
                            if let Some(tx) = first.take() {
                                let _ = tx.send(msg);
                            } else {
                                let _ = rest_tx.send(msg).await;
                            }
                        }
                        XferMsg::Failed { reason } => {
                            *lock(&peer_fail_reason) = Some(clean_text(reason, 200));
                            peer_fail.cancel();
                            if let Some(tx) = first.take() {
                                let _ = tx.send(msg.clone());
                            } else {
                                let _ = rest_tx.send(msg.clone()).await;
                            }
                        }
                        // El avance solo dice que sigue vivo: si nadie alcanza a
                        // leerlo, sobra (el otro no puede llenar la memoria).
                        XferMsg::Progress { .. } => {
                            let _ = rest_tx.try_send(msg);
                        }
                        _ => {
                            let _ = rest_tx.send(msg).await;
                        }
                    },
                    _ => break,
                }
            }
        });
    }
    let motivo_fallo = |peer_fail_reason: &Arc<Mutex<Option<String>>>| -> String {
        lock(peer_fail_reason).clone().filter(|r| !r.is_empty()).unwrap_or_else(|| "el otro equipo no pudo recibir el envío".to_string())
    };
    // El `Resume`: desde qué byte global seguimos (0 si es nuevo para él).
    let offset: u64 = tokio::select! {
        _ = job.cancel.wait() => {
            let _ = send.reset(XFER_CANCELLED.into());
            return SendAttempt::CancelledHere;
        }
        _ = peer_cancel.wait() => {
            let _ = send.reset(XFER_CANCELLED.into());
            return SendAttempt::CancelledByPeer;
        }
        _ = peer_fail.wait() => return SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason)),
        _ = tokio::time::sleep(XFER_RESUME_TIMEOUT) => return SendAttempt::Disconnected(anyhow::anyhow!("el otro equipo no contestó el envío"), 0),
        got = first_rx => match got {
            Ok(XferMsg::Resume { offset }) => offset.min(job.total),
            Ok(XferMsg::Cancel) => return SendAttempt::CancelledByPeer,
            Ok(XferMsg::Failed { reason }) => return SendAttempt::FailedPeer(clean_text(&reason, 200)),
            Ok(_) => 0,
            Err(_) => {
                return if peer_fail.is_cancelled() {
                    SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason))
                } else if peer_cancel.is_cancelled() {
                    SendAttempt::CancelledByPeer
                } else if job.cancel.is_cancelled() {
                    SendAttempt::CancelledHere
                } else {
                    SendAttempt::Disconnected(anyhow::anyhow!("se cortó la corriente del envío"), 0)
                };
            }
        },
    };
    // Los bytes que faltan: el índice de cada archivo en `entries` y su
    // fuente en `sources` (van en el mismo orden, sin las carpetas).
    let mut source_of = vec![usize::MAX; job.offer.entries.len()];
    {
        let mut s = 0;
        for (i, entry) in job.offer.entries.iter().enumerate() {
            if !entry.dir {
                source_of[i] = s;
                s += 1;
            }
        }
    }
    let mut meter = ProgressMeter::new(offset);
    let mut have = offset;
    emit_progress(shared, job, have, &mut meter);
    let mut buf = vec![0u8; files::CHUNK];
    for (idx, from, len) in files::tramos_desde(&job.offer.entries, offset) {
        let entry = &job.offer.entries[idx];
        let source = &job.sources[source_of[idx]];
        // La huella de origen manda: si el archivo cambió (tamaño o fecha) o
        // ya no está, este intento falla con motivo claro y el receptor se
        // entera por `Failed`, en vez de mezclar versiones o rellenar ceros.
        let (size_now, modified_now) = files::source_fingerprint(source);
        if size_now != entry.size || job.fingerprints.get(source_of[idx]).map(|(_, m)| *m) != Some(modified_now) {
            let reason = format!("«{}» cambió mientras se mandaba", entry.path);
            notify_peer_failed(&mut send, &reason).await;
            return SendAttempt::Failed(anyhow::anyhow!(reason));
        }
        let mut file = match tokio::fs::File::open(source).await {
            Ok(file) => file,
            Err(e) => {
                notify_peer_failed(&mut send, &format!("no se pudo leer «{}»", entry.path)).await;
                return SendAttempt::Failed(e.into());
            }
        };
        if let Err(e) = file.seek(std::io::SeekFrom::Start(from)).await {
            notify_peer_failed(&mut send, &format!("no se pudo leer «{}»", entry.path)).await;
            return SendAttempt::Failed(e.into());
        }
        let mut left = len;
        while left > 0 {
            let want = (left as usize).min(files::CHUNK);
            let n = match file.read(&mut buf[..want]).await {
                Ok(n) => n,
                Err(e) => {
                    notify_peer_failed(&mut send, &format!("no se pudo leer «{}»", entry.path)).await;
                    return SendAttempt::Failed(e.into());
                }
            };
            if n == 0 {
                // Se acortó mientras se mandaba: lo mismo que cambió.
                let reason = format!("«{}» cambió mientras se mandaba", entry.path);
                notify_peer_failed(&mut send, &reason).await;
                return SendAttempt::Failed(anyhow::anyhow!(reason));
            }
            tokio::select! {
                _ = job.cancel.wait() => {
                    let _ = send.reset(XFER_CANCELLED.into());
                    return SendAttempt::CancelledHere;
                }
                _ = peer_cancel.wait() => {
                    let _ = send.reset(XFER_CANCELLED.into());
                    return SendAttempt::CancelledByPeer;
                }
                _ = peer_fail.wait() => return SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason)),
                r = send.write_all(&buf[..n]) => {
                    if let Err(e) = r {
                        if job.cancel.is_cancelled() {
                            return SendAttempt::CancelledHere;
                        }
                        if peer_fail.is_cancelled() {
                            return SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason));
                        }
                        if peer_cancel.is_cancelled() || write_was_cancel(&e) {
                            return SendAttempt::CancelledByPeer;
                        }
                        return SendAttempt::Disconnected(e.into(), have);
                    }
                }
            }
            left -= n as u64;
            have += n as u64;
            emit_progress(shared, job, have, &mut meter);
        }
    }
    if job.cancel.is_cancelled() {
        let _ = send.reset(XFER_CANCELLED.into());
        return SendAttempt::CancelledHere;
    }
    if peer_fail.is_cancelled() {
        return SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason));
    }
    if peer_cancel.is_cancelled() {
        let _ = send.reset(XFER_CANCELLED.into());
        return SendAttempt::CancelledByPeer;
    }
    if let Err(e) = send.finish() {
        return if job.cancel.is_cancelled() {
            SendAttempt::CancelledHere
        } else if peer_fail.is_cancelled() {
            SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason))
        } else if peer_cancel.is_cancelled() {
            SendAttempt::CancelledByPeer
        } else {
            SendAttempt::Disconnected(e.into(), have)
        };
    }
    emit_progress(shared, job, have, &mut meter);
    // Solo el `Ack` (con todo ya en disco allá) da el envío por terminado.
    loop {
        tokio::select! {
            _ = job.cancel.wait() => {
                let _ = send.reset(XFER_CANCELLED.into());
                return SendAttempt::CancelledHere;
            }
            _ = peer_cancel.wait() => return SendAttempt::CancelledByPeer,
            _ = peer_fail.wait() => return SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason)),
            _ = tokio::time::sleep(XFER_ACK_TIMEOUT) => return SendAttempt::Disconnected(anyhow::anyhow!("el otro equipo no confirmó la llegada"), have),
            got = rest_rx.recv() => match got {
                Some(XferMsg::Ack { .. }) => return SendAttempt::Done,
                Some(XferMsg::Cancel) => return SendAttempt::CancelledByPeer,
                Some(XferMsg::Failed { reason }) => return SendAttempt::FailedPeer(clean_text(&reason, 200)),
                Some(_) => continue,
                None => {
                    return if peer_fail.is_cancelled() {
                        SendAttempt::FailedPeer(motivo_fallo(&peer_fail_reason))
                    } else if peer_cancel.is_cancelled() {
                        SendAttempt::CancelledByPeer
                    } else if job.cancel.is_cancelled() {
                        SendAttempt::CancelledHere
                    } else {
                        SendAttempt::Disconnected(anyhow::anyhow!("se cortó la corriente del envío"), have)
                    };
                }
            },
        }
    }
}

/// Le avisa al receptor que este envío falló de verdad. Por el mismo lado
/// de la corriente van los bytes del archivo, así que un mensaje ahí se
/// escribiría como contenido: en vez de eso se resetea con
/// [`XFER_FAILED`] y el receptor lo lee como falla (con su propio motivo
/// genérico), no como un corte a reintentar. El motivo detallado queda de
/// este lado, en el `FilesFailed` del emisor. (Al revés sí va el mensaje
/// [`XferMsg::Failed`], con su texto: esa mitad no lleva archivos.)
async fn notify_peer_failed(send: &mut iroh::endpoint::SendStream, _reason: &str) {
    let _ = send.reset(XFER_FAILED.into());
}

/// Lo que es una cosa copiada (texto o imagen), para anotarla en el
/// historial: tipo, tamaño, vista previa y contenido guardable.
fn clip_parts(msg: &Msg) -> (ClipItemKind, u64, String, Option<ClipContent>) {
    match msg {
        Msg::ClipText { text } => (ClipItemKind::Text, text.len() as u64, text_preview(text), Some(ClipContent::Text(text.clone()))),
        Msg::ClipImage { png } => {
            let bytes = STANDARD.decode(png).unwrap_or_default();
            let content = (bytes.len() <= MAX_RECOPIABLE_PNG).then(|| ClipContent::Image(bytes.clone()));
            (ClipItemKind::Image, bytes.len() as u64, image_preview(&bytes), content)
        }
        _ => (ClipItemKind::Other, 0, String::new(), None),
    }
}

/// Anota una copia en el historial (a lo más 5) y avisa la lista completa.
/// Devuelve el `seq` con que quedó anotada (si ya había una igual, el suyo).
fn record_clip(shared: &Shared, from: Option<(EndpointId, String)>, kind: ClipItemKind, size: u64, preview: String, at: SystemTime, content: Option<ClipContent>, forced: Option<u64>) -> u64 {
    let (seq, entries) = {
        let mut history = lock(&shared.clip_history);
        // El `forced` (el número que trae el otro) solo vale si nadie más lo
        // tiene: si otra entrada ya usa ese `seq`, esta recibe uno local
        // nuevo, para que no queden dos con el mismo número (`recopy`
        // tomaría cualquiera).
        let local_seq = |history: &[ClipRecord]| loop {
            let candidate = shared.clip_seq.fetch_add(1, Ordering::Relaxed);
            if !history.iter().any(|r| r.entry.seq == candidate) {
                break candidate;
            }
        };
        let seq = match find_clip_seq(&history, &from, kind, &content) {
            Some(seq) => seq,
            None => match forced.filter(|f| !history.iter().any(|r| r.entry.seq == *f)) {
                Some(seq) => seq,
                None => local_seq(&history),
            },
        };
        push_clip_record(&mut history, clip_record(seq, from, kind, size, preview, at, content));
        (history[0].entry.seq, history.iter().map(|r| r.entry.clone()).collect::<Vec<_>>())
    };
    let _ = shared.events.send(Event::ClipHistory { entries });
    seq
}

/// Una copia ya anotada vuelve al principio del historial (al recopyar): su
/// entrega se reinicia y se avisa la lista completa.
fn touch_clip_record(shared: &Shared, seq: u64) {
    let entries = {
        let mut history = lock(&shared.clip_history);
        let Some(pos) = history.iter().position(|r| r.entry.seq == seq) else { return };
        let mut record = history.remove(pos);
        record.entry.at = SystemTime::now();
        record.entry.delivered_to.clear();
        history.insert(0, record);
        history.iter().map(|r| r.entry.clone()).collect::<Vec<_>>()
    };
    let _ = shared.events.send(Event::ClipHistory { entries });
}

/// Llegó un `ClipAck`: esa copia quedó en el portapapeles de `peer`. Solo
/// marca lo que ESTE equipo mandó (las entradas propias, `from: None`): un
/// `ack` por una copia que llegó de allá no marca nada aquí.
fn heard_clip_ack(shared: &Shared, peer: EndpointId, seq: u64) {
    let entries = {
        let mut history = lock(&shared.clip_history);
        let Some(record) = history.iter_mut().find(|r| r.entry.seq == seq) else {
            let _ = shared.events.send(Event::ClipDelivered { seq, id: peer });
            return;
        };
        if record.entry.from.is_some() {
            return;
        }
        if record.entry.delivered_to.contains(&peer) {
            let _ = shared.events.send(Event::ClipDelivered { seq, id: peer });
            return;
        }
        record.entry.delivered_to.push(peer);
        history.iter().map(|r| r.entry.clone()).collect::<Vec<_>>()
    };
    let _ = shared.events.send(Event::ClipDelivered { seq, id: peer });
    let _ = shared.events.send(Event::ClipHistory { entries });
}

/// Escribe lo que llegó del otro en este portapapeles (bloquea: decodifica la
/// imagen), lo anota en el historial y, si venía anunciado con su número,
/// contesta el `ClipAck`. Va en un hilo aparte (`spawn_blocking`).
fn finish_received_clip(shared: &Shared, peer: EndpointId, name: &str, msg: &Msg, pending: Option<PendingClip>, ack_tx: Option<&UnboundedSender<Msg>>) {
    if let Err(e) = shared.clip.apply(msg) {
        tracing::warn!("no se pudo escribir el portapapeles: {e:#}");
        return;
    }
    let (kind, size, preview, content) = clip_parts(msg);
    let size = pending.filter(|p| p.kind == kind).map_or(size, |p| p.size);
    let at = pending.filter(|p| p.ts > 0).map_or_else(SystemTime::now, |p| system_time_from_ms(p.ts));
    record_clip(shared, Some((peer, name.to_string())), kind, size, preview, at, content, pending.map(|p| p.seq));
    if let (Some(pending), Some(tx)) = (pending, ack_tx) {
        let _ = tx.send(Msg::ClipAck { seq: pending.seq });
    }
}

/// Lo que se copió aquí (texto o imagen) entra al historial y va a los
/// equipos conectados: a quien anunció `clip2`, primero su `ClipMeta`.
fn send_local_clip(shared: &Arc<Shared>, msg: &Msg) {
    let (kind, size, preview, content) = clip_parts(msg);
    let seq = record_clip(shared, None, kind, size, preview, SystemTime::now(), content, None);
    send_clip_to_links(shared, msg, seq, kind, size);
}

/// Manda una cosa copiada a todos los vínculos: `ClipMeta` primero a quien
/// anunció `clip2`; una imagen, por su propia corriente si el otro la
/// entiende (con el `ClipMeta` como primer frame); todo lo demás, por el
/// canal de mensajes.
fn send_clip_to_links(shared: &Shared, msg: &Msg, seq: u64, kind: ClipItemKind, size: u64) {
    let targets: Vec<(UnboundedSender<Msg>, Connection, bool, bool)> = lock(&shared.links)
        .iter()
        .filter(|(peer, l)| l.shares_clipboard && shares_clipboard_with(shared, peer))
        .map(|(_, l)| (l.tx.clone(), l.conn.clone(), l.clip_stream, l.clip2))
        .collect();
    let ts = now_ms();
    for (tx, conn, clip_stream, clip2) in targets {
        let meta = clip2.then(|| Msg::ClipMeta { seq, kind, size, ts });
        // Por la corriente propia el `ClipMeta` va como primer frame; por el
        // canal de mensajes va delante de la copia.
        if !clip_goes_by_stream(msg, clip_stream) {
            if let Some(meta) = &meta {
                let _ = tx.send(meta.clone());
            }
        }
        if clip_goes_by_stream(msg, clip_stream) {
            let msg = msg.clone();
            tokio::spawn(async move {
                if let Err(e) = send_clip_image(&conn, &msg, meta.as_ref()).await {
                    tracing::warn!("no se pudo mandar la imagen por su corriente: {e:#}");
                }
            });
        } else {
            let _ = tx.send(msg.clone());
        }
    }
}

/// Si un [`Msg::ClipImage`] va por su propia corriente: solo cuando es una
/// imagen y el otro anunció que la entiende.
fn clip_goes_by_stream(msg: &Msg, clip_stream: bool) -> bool {
    clip_stream && matches!(msg, Msg::ClipImage { .. })
}

/// Manda una imagen copiada por una corriente propia de un solo sentido, como
/// los archivos: la imagen (hasta 32 MB) no frena el mouse ni el teclado. A
/// quien anunció `clip2`, el primer frame es su `ClipMeta`.
async fn send_clip_image(conn: &Connection, msg: &Msg, meta: Option<&Msg>) -> Result<()> {
    let mut stream = conn.open_uni().await.context("no se pudo abrir la corriente")?;
    if let Some(meta) = meta {
        write_frame(&mut stream, meta).await?;
    }
    write_frame(&mut stream, msg).await?;
    stream.finish().context("no se pudo cerrar la corriente")?;
    let _ = stream.stopped().await;
    Ok(())
}

/// Los archivos copiados aquí entran al historial y van a los equipos
/// conectados. Pesar las rutas recorre el disco: va en `spawn_blocking` (y
/// con tope de entradas en [`paths_size`]), para no trabar el runtime
/// copiando una carpeta enorme.
async fn send_local_clip_files(shared: &Arc<Shared>, paths: &[PathBuf]) {
    let owned = paths.to_vec();
    let size = tokio::task::spawn_blocking(move || paths_size(&owned)).await.unwrap_or(u64::MAX);
    let seq = record_clip(shared, None, ClipItemKind::Files, size, files_preview(paths), SystemTime::now(), Some(ClipContent::Files(paths.to_vec())), None);
    send_clip_files_to_links(shared, paths, seq, size);
}

/// Manda unos archivos copiados (recién copiados o recopiados) a todos los
/// vínculos. El `seq` del portapapeles viaja dentro del `Offer` de cada
/// envío (no un `ClipMeta` aparte): así un archivo que no se manda por
/// pasar del tope no deja un aviso huérfano pegado al envío siguiente.
fn send_clip_files_to_links(shared: &Arc<Shared>, paths: &[PathBuf], seq: u64, _size: u64) {
    let targets: Vec<EndpointId> =
        lock(&shared.links).iter().filter(|(peer, l)| l.shares_clipboard && shares_clipboard_with(shared, peer)).map(|(peer, _)| *peer).collect();
    for peer in targets {
        tokio::spawn(send_files(shared.clone(), peer, paths.to_vec(), Purpose::Clipboard, Some(seq)));
    }
}

/// Junta los `Move` que llegan seguidos: sus deltas se suman en uno solo. Un
/// mensaje que no es `Move` corta la fusión y se pone después, para no
/// reordenar eventos. Todo queda en `batch`, en orden.
fn coalesce(first: Msg, rx: &mut mpsc::UnboundedReceiver<Msg>, batch: &mut Vec<Msg>) {
    let mut acc: Option<(i32, i32)> = match first {
        Msg::Move { dx, dy } => Some((dx, dy)),
        other => {
            batch.push(other);
            None
        }
    };
    while let Ok(next) = rx.try_recv() {
        match next {
            Msg::Move { dx, dy } => {
                let a = acc.get_or_insert((0, 0));
                a.0 += dx;
                a.1 += dy;
            }
            other => {
                if let Some((dx, dy)) = acc.take() {
                    batch.push(Msg::Move { dx, dy });
                }
                batch.push(other);
            }
        }
    }
    if let Some((dx, dy)) = acc.take() {
        batch.push(Msg::Move { dx, dy });
    }
}

/// Cuántos envíos (o imágenes del portapapeles) de un mismo equipo se reciben
/// a la vez: los que siguen esperan en la conexión a que termine alguno.
const MAX_INCOMING: usize = 16;

/// Atiende las corrientes de un solo sentido del otro mientras dura la sesión:
/// las imágenes del portapapeles (si el otro anunció [`CAP_CLIP_STREAM`]) y los
/// envíos de archivos de antes de `xfer2`.
async fn receive_streams(shared: Arc<Shared>, peer: EndpointId, name: String, conn: Connection) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_INCOMING));
    while let Ok(slot) = slots.clone().acquire_owned().await {
        let Ok(mut stream) = conn.accept_uni().await else { break };
        let shared = shared.clone();
        let name = name.clone();
        tokio::spawn(async move {
            let _slot = slot;
            // El primer frame dice qué es: una imagen del portapapeles o un envío de archivos.
            let value: serde_json::Value = match read_frame::<_, serde_json::Value>(&mut stream).await {
                Ok(Some(value)) => value,
                Ok(None) => return,
                Err(e) => return fail(&shared, None, format!("{e:#}")),
            };
            if value.get("t").and_then(|t| t.as_str()) == Some("clip_image") {
                let msg = match serde_json::from_value::<Msg>(value) {
                    Ok(msg) => msg,
                    Err(e) => return fail(&shared, None, format!("imagen ilegible: {e:#}")),
                };
                if shares_clipboard_with(&shared, &peer) {
                    let pending = lock(&shared.clip_pending).remove(&peer);
                    let _ = shared.events.send(Event::Clipboard { id: peer, name: name.clone(), image: true });
                    let ack_tx = lock(&shared.links).get(&peer).map(|l| l.tx.clone());
                    let shared2 = shared.clone();
                    let name2 = name.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        finish_received_clip(&shared2, peer, &name2, &msg, pending, ack_tx.as_ref());
                    })
                    .await;
                }
                return;
            }
            if value.get("t").and_then(|t| t.as_str()) == Some("clip_meta") {
                // `clip2`: primero el `ClipMeta`, después la imagen (su número
                // va de vuelta en el `ClipAck`).
                let pending = match serde_json::from_value::<Msg>(value) {
                    Ok(Msg::ClipMeta { seq, kind, size, ts }) => PendingClip { seq, kind, size, ts },
                    Ok(_) => return fail(&shared, None, "meta ilegible".into()),
                    Err(e) => return fail(&shared, None, format!("meta ilegible: {e:#}")),
                };
                let value: serde_json::Value = match read_frame::<_, serde_json::Value>(&mut stream).await {
                    Ok(Some(value)) => value,
                    Ok(None) => return,
                    Err(e) => return fail(&shared, None, format!("{e:#}")),
                };
                let msg = match serde_json::from_value::<Msg>(value) {
                    Ok(msg) => msg,
                    Err(e) => return fail(&shared, None, format!("imagen ilegible: {e:#}")),
                };
                if shares_clipboard_with(&shared, &peer) {
                    // El de esta corriente manda; lo que hubiera quedado esperando por mensajes ya no vale.
                    lock(&shared.clip_pending).remove(&peer);
                    let _ = shared.events.send(Event::Clipboard { id: peer, name: name.clone(), image: true });
                    let ack_tx = lock(&shared.links).get(&peer).map(|l| l.tx.clone());
                    let shared2 = shared.clone();
                    let name2 = name.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        finish_received_clip(&shared2, peer, &name2, &msg, Some(pending), ack_tx.as_ref());
                    })
                    .await;
                }
                return;
            }
            // Archivos (de un equipo sin `xfer2`): el `Offer` ya va leído y
            // no hay vuelta por la que confirmar ni reanudar.
            let offer = match serde_json::from_value::<files::Offer>(value) {
                Ok(offer) => offer,
                Err(e) => return fail(&shared, None, format!("{e:#}")),
            };
            receive_files_transfer(shared, peer, name, stream, offer, None).await;
        });
    }
}

/// Atiende las corrientes bidi del otro mientras dura la sesión: son los
/// envíos `xfer2`, que contestan en la misma corriente. La primera bidi de
/// la conexión es la sesión (la saludó [`crate::link::Node::accept_session`]
/// antes de que esta tarea partiera), así que todo lo que se acepta aquí es
/// un envío de archivos.
async fn receive_bi_streams(shared: Arc<Shared>, peer: EndpointId, name: String, conn: Connection) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_INCOMING));
    while let Ok(slot) = slots.clone().acquire_owned().await {
        let Ok((send, mut recv)) = conn.accept_bi().await else { break };
        let shared = shared.clone();
        let name = name.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let value: serde_json::Value = match read_frame::<_, serde_json::Value>(&mut recv).await {
                Ok(Some(value)) => value,
                Ok(None) => return,
                Err(e) => {
                    // Canceló antes de que leyéramos su `Offer`: ni siquiera
                    // alcanzó a aparecer una tarjeta aquí, pero el aviso va igual.
                    if is_cancel_read(&e) {
                        // De un traspaso cortado no salen avisos `Files*`.
                        if migrate::involved(&shared, peer) {
                            return;
                        }
                        let local = shared.next_xfer.fetch_add(1, Ordering::Relaxed);
                        let _ = shared.events.send(Event::FilesCancelled { xfer: local, outgoing: false, by_peer: true });
                    } else {
                        fail(&shared, None, format!("{e:#}"));
                    }
                    return;
                }
            };
            let offer = match serde_json::from_value::<files::Offer>(value) {
                Ok(offer) => offer,
                Err(e) => return fail(&shared, None, format!("{e:#}")),
            };
            receive_files_transfer(shared, peer, name, recv, offer, Some(send)).await;
        });
    }
}

/// Cómo terminó recibir un envío: lo que sigue (eventos, cuarentena, borrar
/// lo parcial o guardarlo para reanudar) se decide en un solo lugar.
enum RecvOutcome {
    Done,
    CancelledHere,
    CancelledByPeer,
    /// Se cortó el enlace a mitad, sin cancelación: con `xfer2` se guarda lo
    /// escrito y el emisor reanuda solo; sin él, es una falla.
    Disconnected,
    Failed(String),
}

/// Recibe un envío por una corriente ya abierta, con el [`files::Offer`] leído.
/// `send` es la otra mitad si el envío es `xfer2` (bidi): por ahí va primero
/// el `Resume`, después el `Progress` y al final el `Ack` (o el `Cancel`). Sin
/// `xfer2` solo hay lectura, como siempre.
async fn receive_files_transfer(shared: Arc<Shared>, peer: EndpointId, name: String, mut recv: iroh::endpoint::RecvStream, offer: files::Offer, mut send: Option<iroh::endpoint::SendStream>) {
    let xfer2 = send.is_some();
    // Lo de un traspaso de reuniones que no puede entrar se descarta más abajo.
    let admitted = if offer.purpose == Purpose::Migration { migrate::admit(&shared, peer, &offer, xfer2) } else { None };
    let (tag, door) = admitted.map_or((None, None), |(tag, dir)| (Some(tag), Some(dir)));
    let total = offer.total();
    let count = offer.entries.iter().filter(|e| !e.dir).count();
    let key: Option<(EndpointId, u64)> = (xfer2 && offer.id != 0).then_some((peer, offer.id));
    // Ya cancelado aquí (también pausado): al reintento se le contesta que se
    // canceló, sin avisar de nuevo ni escribir nada.
    if key.is_some_and(|k| cancelled_lookup(&shared, &k)) {
        if let Some(s) = send.as_mut() {
            let _ = write_frame(s, &XferMsg::Cancel).await;
            let _ = s.finish();
        }
        return;
    }
    // Ya completado aquí: si el `Ack` se perdió en un corte y el emisor
    // reintenta, se le contesta el total sin escribir ni avisar otra vez.
    if key.is_some_and(|k| done_lookup(&shared, &k, &offer.entries, offer.purpose)) {
        if let Some(s) = send.as_mut() {
            let _ = write_frame(s, &XferMsg::Resume { offset: total }).await;
            let _ = write_frame(s, &XferMsg::Ack { have: total }).await;
            let _ = s.finish();
        }
        return;
    }
    if offer.purpose == Purpose::Migration && tag.is_none() {
        return migrate::refuse(peer, &mut send).await;
    }
    if offer.entries.len() > files::MAX_ENTRIES || total > files::MAX_TOTAL {
        let local = shared.next_xfer.fetch_add(1, Ordering::Relaxed);
        if let Some(s) = send.as_mut() {
            notify_failed_frame(s, "envío demasiado grande").await;
        }
        return migrate::xfer_event(&shared, tag.as_ref(), Event::FilesFailed { xfer: Some(local), reason: "envío demasiado grande".into() });
    }
    // Carrera al reconectar: si la tarea anterior con este mismo (equipo,
    // id) todavía no notó el corte, se la interrumpe —guarda su parcial con
    // flush— y se espera a que salga de la lista antes de seguir desde ahí.
    let interrupt = CancelSignal::new();
    if let Some(k) = key {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let prev = lock(&shared.incoming_active).get(&k).cloned();
            let Some(prev) = prev else { break };
            prev.cancel();
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        lock(&shared.incoming_active).insert(k, interrupt.clone());
    }
    // ¿Es la continuación de un envío a medias de este equipo (mismo id del
    // cable y mismas entradas, dentro del plazo)? Entonces se sigue desde
    // donde quedó y se reusa su id local y su carpeta ya elegida.
    let mut resumed = if let Some(k) = key {
        // Los vencidos los saca `sweep_incoming`, que además borra y avisa.
        lock(&shared.incoming_partial).remove(&k)
    } else {
        None
    };
    // Lo contado tiene que seguir en disco de verdad: un hueco de ceros
    // calza igual en largo y es corrupción silenciosa. Si falta o no alcanza,
    // se parte de 0 limpio, borrando lo que escribió ese envío.
    let mut stale_base: Option<PathBuf> = None;
    if resumed.as_ref().is_some_and(|p| p.entries != offer.entries || p.purpose != offer.purpose || p.tag != tag || !partial_en_disco(p)) {
        let stale = resumed.take().unwrap();
        if stale.purpose == offer.purpose && tag.is_none() {
            stale_base = Some(stale.base.clone());
        }
        lock(&shared.xfers).remove(&stale.local_xfer);
        remove_roots(&stale.roots).await;
        if stale.tag.is_none() {
            let _ = shared.events.send(Event::FilesCancelled { xfer: stale.local_xfer, outgoing: false, by_peer: true });
        }
    }
    let local = resumed.as_ref().map_or_else(|| shared.next_xfer.fetch_add(1, Ordering::Relaxed), |p| p.local_xfer);
    let (base, mut renames, mut roots, have) = match resumed {
        Some(p) => (p.base, p.renames, p.roots, p.have),
        None => {
            let base = match stale_base {
                Some(base) => base,
                None => match offer.purpose {
                Purpose::Clipboard => shared.node.dir().join("clip").join(crate::files::stamp()),
                Purpose::Drop => match files::downloads_dir() {
                    Ok(dir) => dir,
                    Err(e) => {
                        deregister_active(&shared, key.as_ref(), &interrupt);
                        if let Some(s) = send.as_mut() {
                            notify_failed_frame(s, &format!("{e:#}")).await;
                        }
                        return fail(&shared, Some(local), format!("{e:#}"));
                    }
                },
                // Una carpeta nueva y propia de este intento, con un nombre
                // que no sale de nada de lo que dijo el otro.
                Purpose::Migration => match &door {
                    Some(dir) => dir.join(format!("{}-{local}", files::stamp())),
                    None => return,
                },
                },
            };
            if let Err(e) = std::fs::create_dir_all(&base) {
                deregister_active(&shared, key.as_ref(), &interrupt);
                if let Some(s) = send.as_mut() {
                    notify_failed_frame(s, &format!("{e}")).await;
                }
                return migrate::xfer_event(&shared, tag.as_ref(), Event::FilesFailed { xfer: Some(local), reason: format!("{e}") });
            }
            // La de un traspaso es entera de este envío: al cortarlo se borra completa.
            let roots = if tag.is_some() { vec![base.clone()] } else { Vec::new() };
            (base, Vec::new(), roots, 0)
        }
    };
    let cancel = CancelSignal::new();
    let before = lock(&shared.xfers).insert(local, XferHandle { cancel: cancel.clone(), peer, migrate: tag.as_ref().map(|t| (t.session, false)) });
    // Cancelado justo mientras se retomaba: la señal quedó en la de antes.
    if before.is_some_and(|h| h.cancel.is_cancelled()) {
        cancel.cancel();
    }
    // La puerta se vuelve a mirar ya anotado: si la cerraron entremedio, no la vio.
    if tag.as_ref().is_some_and(|t| !migrate::door_open(&shared, t)) {
        cancel.cancel();
    }
    migrate::xfer_event(&shared, tag.as_ref(), Event::FilesIncoming { xfer: local, id: peer, name: name.clone(), count, bytes: total, purpose: offer.purpose });
    // Primero el `Resume`: desde qué byte global seguimos (0 si es nuevo).
    let mut outcome = RecvOutcome::Done;
    if cancel.is_cancelled() {
        outcome = RecvOutcome::CancelledHere;
    } else if interrupt.is_cancelled() {
        outcome = RecvOutcome::Disconnected;
    } else if let Some(s) = send.as_mut() {
        if let Err(e) = write_frame(s, &XferMsg::Resume { offset: have }).await {
            let _ = e;
            outcome = RecvOutcome::Disconnected;
        }
    }
    let mut meter = ProgressMeter::new(have);
    let mut global = have;
    receiver_progress(&shared, local, tag.as_ref(), global, total, &mut meter, &mut send).await;
    // Cada raíz con un nombre libre en el destino («foto (2).png» si ya hay
    // una), reservada de forma exclusiva; en una reanudación los renombres
    // ya vienen elegidos.
    let mut buf = vec![0u8; files::CHUNK];
    // Byte global donde empieza cada archivo, para saber cuánto de él ya
    // venía escrito si esto es una reanudación.
    let mut file_start: u64 = 0;
    // Si el `Resume` no se pudo escribir (o ya cancelaron), ni se entra al bucle.
    let a_escribir: &[files::Entry] = if matches!(outcome, RecvOutcome::Done) { &offer.entries } else { &[] };
    'entries: for entry in a_escribir {
        let parts = match files::safe_parts(&entry.path) {
            Some(parts) => parts,
            None => {
                outcome = RecvOutcome::Failed(format!("ruta inválida: {}", entry.path));
                break;
            }
        };
        let first = &parts[0];
        let root_name = match renames.iter().find(|(from, _)| from == first) {
            Some((_, to)) => to.clone(),
            None => {
                match files::reserve_root(&base, first, entry.dir || parts.len() > 1) {
                    Ok((free, reserved)) => {
                        renames.push((first.clone(), free.clone()));
                        roots.push(reserved);
                        free
                    }
                    Err(e) => {
                        outcome = RecvOutcome::Failed(format!("no se pudo crear {}: {e}", base.join(first).display()));
                        break 'entries;
                    }
                }
            }
        };
        let mut path = base.join(root_name);
        for part in &parts[1..] {
            path.push(part);
        }
        if entry.dir {
            if let Err(e) = std::fs::create_dir_all(&path) {
                outcome = RecvOutcome::Failed(format!("{e}"));
                break;
            }
            continue;
        }
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                outcome = RecvOutcome::Failed(format!("{e}"));
                break;
            }
        }
        // Cuánto de este archivo ya venía escrito de una reanudación: lo que
        // el avance guardado haya pasado de su inicio, a lo más su tamaño.
        // `global` ya cuenta esos bytes desde el `have` inicial: solo cuenta
        // lo que se escriba ahora.
        let already = have.saturating_sub(file_start).min(entry.size);
        file_start = file_start.saturating_add(entry.size);
        if already >= entry.size && entry.size > 0 {
            continue;
        }
        let global_before_file = global;
        let mut file = if already > 0 {
            match tokio::fs::OpenOptions::new().write(true).create(true).open(&path).await {
                Ok(mut f) => {
                    // Lo que falta si el archivo ya no está es un hueco de ceros: `partial_en_disco` ya lo descartó.
                    let _ = f.seek(std::io::SeekFrom::Start(already)).await;
                    f
                }
                Err(e) => {
                    outcome = RecvOutcome::Failed(format!("{e}"));
                    break 'entries;
                }
            }
        } else {
            match tokio::fs::File::create(&path).await {
                Ok(f) => {
                    if tag.is_none() {
                        files::mark_downloaded(&path);
                    }
                    f
                }
                Err(e) => {
                    outcome = RecvOutcome::Failed(format!("no se pudo crear {}: {e}", path.display()));
                    break 'entries;
                }
            }
        };
        let mut left = entry.size - already;
        'leer: while left > 0 {
            let want = (left as usize).min(files::CHUNK);
            tokio::select! {
                _ = cancel.wait() => {
                    outcome = RecvOutcome::CancelledHere;
                    break 'leer;
                }
                _ = interrupt.wait() => {
                    outcome = RecvOutcome::Disconnected;
                    break 'leer;
                }
                r = recv.read_exact(&mut buf[..want]) => {
                    match r {
                        Ok(()) => {}
                        Err(e) => {
                            outcome = if read_was_failed(&e) {
                                RecvOutcome::Failed("el otro equipo no pudo seguir mandando el archivo".into())
                            } else if read_was_cancel(&e) {
                                RecvOutcome::CancelledByPeer
                            } else {
                                RecvOutcome::Disconnected
                            };
                            break 'leer;
                        }
                    }
                }
            }
            if let Err(e) = file.write_all(&buf[..want]).await {
                outcome = RecvOutcome::Failed(format!("{e}"));
                break 'leer;
            }
            left -= want as u64;
            global += want as u64;
            receiver_progress(&shared, local, tag.as_ref(), global, total, &mut meter, &mut send).await;
        }
        // Flush ANTES de dar por escrito lo de este archivo (y en especial
        // antes de guardar el parcial al cortarse): `File` escribe en
        // segundo plano y sin esto la última escritura puede perderse y el
        // reanudado queda corrupto. Si el flush falla a mitad de un corte,
        // `have` retrocede a lo que de verdad quedó en disco en este archivo.
        match file.flush().await {
            Ok(()) => {}
            Err(e) => {
                if matches!(outcome, RecvOutcome::Done) {
                    outcome = RecvOutcome::Failed(format!("{e}"));
                } else {
                    global = global_before_file;
                    let _ = file.set_len(already).await;
                    let _ = file.flush().await;
                }
            }
        }
        if !matches!(outcome, RecvOutcome::Done) {
            break 'entries;
        }
    }
    // En un traspaso, el corte que provocamos al cancelar puede ganarle a la señal.
    if tag.is_some() && cancel.is_cancelled() && matches!(outcome, RecvOutcome::Disconnected) {
        outcome = RecvOutcome::CancelledHere;
    }
    match outcome {
        RecvOutcome::Done => {
            // Todo escrito y con flush: recién ahora el `Ack`.
            receiver_progress(&shared, local, tag.as_ref(), global, total, &mut meter, &mut send).await;
            if let Some(s) = send.as_mut() {
                let _ = write_frame(s, &XferMsg::Ack { have: global }).await;
                let _ = s.finish();
            }
            // Lo de un traspaso son datos de Atic: sin marca ni cuarentena.
            if tag.is_none() {
                files::quarantine(&roots).await;
            }
            if let Some(k) = key {
                done_remember(&shared, k, DoneIncoming { entries: offer.entries.clone(), purpose: offer.purpose, expires: Instant::now() + XFER_KEEP_DONE });
            }
            if let Some(t) = &tag {
                lock(&shared.xfers).remove(&local);
                let _ = shared.events.send(Event::MigrateItemReceived { id: peer, session: t.session, item: t.item.clone(), dir: base });
                return deregister_active(&shared, key.as_ref(), &interrupt);
            }
            if offer.purpose == Purpose::Clipboard && shares_clipboard_with(&shared, &peer) {
                let clip = shared.clip.clone();
                let clip_roots = roots.clone();
                let _ = tokio::task::spawn_blocking(move || clip.set_files(&clip_roots)).await;
                // Llegaron: al historial y, si venía con su número adentro
                // del `Offer`, su `ClipAck`.
                let seq = offer.clip_seq;
                record_clip(
                    &shared,
                    Some((peer, name.clone())),
                    ClipItemKind::Files,
                    total,
                    files_preview(&roots),
                    SystemTime::now(),
                    Some(ClipContent::Files(roots.clone())),
                    seq,
                );
                if let Some(seq) = seq {
                    if let Some(link) = lock(&shared.links).get(&peer) {
                        let _ = link.tx.send(Msg::ClipAck { seq });
                    }
                }
            }
            end_xfer(&shared, local, None, Event::FilesReceived { xfer: local, id: peer, name, paths: roots, purpose: offer.purpose });
        }
        RecvOutcome::CancelledHere => {
            if let Some(s) = send.as_mut() {
                let _ = write_frame(s, &XferMsg::Cancel).await;
            }
            let _ = recv.stop(XFER_CANCELLED.into());
            if let Some(k) = key {
                cancelled_remember(&shared, k);
            }
            remove_roots(&roots).await;
            end_xfer(&shared, local, tag.as_ref(), Event::FilesCancelled { xfer: local, outgoing: false, by_peer: false });
        }
        RecvOutcome::CancelledByPeer => {
            if let Some(k) = key {
                cancelled_remember(&shared, k);
            }
            remove_roots(&roots).await;
            end_xfer(&shared, local, tag.as_ref(), Event::FilesCancelled { xfer: local, outgoing: false, by_peer: true });
        }
        RecvOutcome::Disconnected => {
            let current = key.is_some_and(|k| lock(&shared.incoming_active).get(&k).is_some_and(|s| Arc::ptr_eq(&s.flag, &interrupt.flag)));
            if key.is_some() && !current {
                // Otro intento ya siguió sin esperar a este: lo de aquí sobra, y
                // guardarlo pisaría lo suyo.
                remove_roots(&roots).await;
                // En un traspaso, la reunión sigue en el otro intento: sin aviso.
                end_xfer(&shared, local, tag.as_ref(), Event::FilesCancelled { xfer: local, outgoing: false, by_peer: tag.is_none() });
            } else if xfer2 && offer.id != 0 {
                // Primero se guarda y recién después va la cuarentena: con miles de
                // archivos tarda, y un reintento partiría de cero sin encontrarlo.
                let saved = if tag.is_none() { roots.clone() } else { Vec::new() };
                // A recordar hasta `XFER_KEEP_INCOMING`: si el emisor reintenta
                // este mismo envío, sigue desde `global` (ya con flush, arriba).
                // Se avisa la pausa y el envío sigue cancelable por su id local;
                // si vence sin reanudar, `sweep_incoming` lo borra solo.
                lock(&shared.incoming_partial).insert(
                    (peer, offer.id),
                    PartialIncoming { entries: offer.entries, purpose: offer.purpose, base, renames, roots, have: global, local_xfer: local, expires: Instant::now() + XFER_KEEP_INCOMING, tag: tag.clone() },
                );
                migrate::xfer_event(&shared, tag.as_ref(), Event::FilesPaused { xfer: local, outgoing: false });
                deregister_active(&shared, key.as_ref(), &interrupt);
                files::quarantine(&saved).await;
            } else {
                files::quarantine(&roots).await;
                end_xfer(&shared, local, tag.as_ref(), Event::FilesFailed { xfer: Some(local), reason: "el envío se cortó".into() });
            }
        }
        RecvOutcome::Failed(reason) => {
            if tag.is_none() {
                files::quarantine(&roots).await;
            }
            // El emisor se entera al tiro (no como un corte a reintentar) y
            // lo parcial se borra.
            if let Some(s) = send.as_mut() {
                notify_failed_frame(s, &reason).await;
            }
            let _ = recv.stop(XFER_FAILED.into());
            remove_roots(&roots).await;
            end_xfer(&shared, local, tag.as_ref(), Event::FilesFailed { xfer: Some(local), reason });
        }
    }
    deregister_active(&shared, key.as_ref(), &interrupt);
}

/// Si lo que un parcial dice tener (`have`) está de verdad en disco: cada
/// archivo ya contado existe, no es un enlace, y tiene al menos los bytes
/// esperados de este envío.
fn partial_en_disco(partial: &PartialIncoming) -> bool {
    let mut global: u64 = 0;
    for entry in &partial.entries {
        if entry.dir || entry.size == 0 {
            continue;
        }
        let start = global;
        global = global.saturating_add(entry.size);
        let expected = partial.have.saturating_sub(start).min(entry.size);
        if expected == 0 {
            continue;
        }
        let Some(parts) = files::safe_parts(&entry.path) else { return false };
        let Some((_, root_name)) = partial.renames.iter().find(|(from, _)| from == &parts[0]) else { return false };
        let mut path = partial.base.join(root_name);
        for part in &parts[1..] {
            path.push(part);
        }
        match std::fs::symlink_metadata(&path) {
            Err(_) => return false,
            Ok(meta) if meta.file_type().is_symlink() => return false,
            Ok(meta) if meta.len() < expected => return false,
            Ok(_) => {}
        }
    }
    true
}

/// Sale de la lista de entrantes activos (si el que está es este intento).
fn deregister_active(shared: &Shared, key: Option<&(EndpointId, u64)>, interrupt: &CancelSignal) {
    let Some(key) = key else { return };
    let mut active = lock(&shared.incoming_active);
    if active.get(key).is_some_and(|s| Arc::ptr_eq(&s.flag, &interrupt.flag)) {
        active.remove(key);
    }
}

/// Le manda `Failed` al emisor por la corriente y cierra su escritura.
async fn notify_failed_frame(send: &mut iroh::endpoint::SendStream, reason: &str) {
    let _ = write_frame(send, &XferMsg::Failed { reason: clean_text(reason, 200) }).await;
    let _ = send.finish();
}

/// Lo que venció sin reanudar se borra solo: parciales vencidos (con su
/// `FilesFailed`) y los registros de completados/cancelados vencidos. Corre
/// cada segundo desde `Service::run`, sin depender de que llegue otro envío.
async fn sweep_incoming(shared: &Arc<Shared>) {
    {
        let now = Instant::now();
        lock(&shared.incoming_done).retain(|(_, d)| d.expires > now);
        lock(&shared.incoming_cancelled).retain(|(_, expires)| *expires > now);
    }
    let expired: Vec<((EndpointId, u64), PartialIncoming)> = {
        let mut partials = lock(&shared.incoming_partial);
        let keys: Vec<_> = partials.iter().filter(|(_, p)| p.expires <= Instant::now()).map(|(k, _)| *k).collect();
        keys.iter().filter_map(|k| partials.remove(k).map(|p| (*k, p))).collect()
    };
    for (key, partial) in expired {
        cancelled_remember(shared, key);
        lock(&shared.xfers).remove(&partial.local_xfer);
        remove_roots(&partial.roots).await;
        migrate::xfer_event(shared, partial.tag.as_ref(), Event::FilesFailed { xfer: Some(partial.local_xfer), reason: "venció el plazo para reanudar y se borró lo que llegó a medias".into() });
    }
}

/// El avance de lo que llega: el evento (a lo más 4 por segundo) y, en
/// `xfer2`, el `Progress` por la misma corriente.
async fn receiver_progress(shared: &Shared, local: u64, tag: Option<&migrate::Tag>, have: u64, total: u64, meter: &mut ProgressMeter, send: &mut Option<iroh::endpoint::SendStream>) {
    let now = Instant::now();
    if meter.due(now, have, total) {
        let bps = meter.mark(now, have);
        migrate::xfer_event(shared, tag, Event::FilesProgress { xfer: local, outgoing: false, have, total, bps });
        if let Some(s) = send.as_mut() {
            let _ = write_frame(s, &XferMsg::Progress { have }).await;
        }
    }
}

/// Borra las raíces que un envío alcanzó escribió (al cancelarlo aquí o
/// allá ya no queda nada a medias ocupando lugar). Solo raíces que este
/// envío creó (las reservadas al llegar, o las de su parcial) y sin seguir
/// enlaces simbólicos: si una raíz resultó ser un enlace, se borra el
/// enlace, no su destino.
fn remove_roots_sync(roots: &[PathBuf]) {
    for root in roots {
        let Ok(meta) = std::fs::symlink_metadata(root) else { continue };
        if meta.file_type().is_symlink() {
            let _ = std::fs::remove_file(root);
        } else if meta.is_dir() {
            let _ = std::fs::remove_dir_all(root);
        } else {
            let _ = std::fs::remove_file(root);
        }
    }
}

async fn remove_roots(roots: &[PathBuf]) {
    if roots.is_empty() {
        return;
    }
    let roots = roots.to_vec();
    let _ = tokio::task::spawn_blocking(move || remove_roots_sync(&roots)).await;
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(super) async fn next(rx: &mut mpsc::UnboundedReceiver<Event>, what: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("no llegó a tiempo").unwrap();
            if what(&event) {
                return event;
            }
        }
    }

    /// Las pruebas de archivos comparten la variable de entorno de las
    /// Descargas (`ATIC_KVM_DOWNLOADS`): se toman de a una.
    pub(crate) static ARCHIVOS_LOCK: Mutex<()> = Mutex::new(());

    /// Un mensaje que llega a pedazos no se pierde aunque entremedio haya uso
    /// local (o cambie el control): la sesión sigue en su sitio.
    #[tokio::test]
    async fn un_mensaje_a_medias_sobrevive_al_uso_local() {
        let base = std::env::temp_dir().join(format!("atic-kvm-reader-{}", std::process::id()));
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        // La sesión a mano, para escribir en ella byte por byte.
        let mut session = pc.node().connect(mac.id(), hello(&pc.shared, mac.id())).await.unwrap();
        next(&mut mac_rx, |e| matches!(e, Event::Connected { .. })).await;

        let frame = encode_frame(&Msg::Ask { what: Access::Control }).unwrap();
        for cut in [2, 7] {
            session.send.write_all(&frame[..cut]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
            mac.shared.local_use.send_modify(|n| *n += 1);
            mac.shared.screen_control_watch.send_modify(|n| *n += 1);
            tokio::time::sleep(Duration::from_millis(150)).await;
            session.send.write_all(&frame[cut..]).await.unwrap();
            next(&mut mac_rx, |e| matches!(e, Event::AccessAsked { .. })).await;
        }

        session.conn.close(0u32.into(), b"");
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El PC se vincula con el Mac y comparte con él (a su derecha): los dos
    /// quedan conectados y el Mac se entera de que el PC está a su izquierda.
    #[tokio::test]
    async fn compartir_conecta_y_avisa_el_lado() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-service-{}", std::process::id()));
        let (pc_tx, mut pc_rx) = mpsc::unbounded_channel();
        let (mac_tx, mut mac_rx) = mpsc::unbounded_channel();
        let pc = Service::start(&base.join("pc"), "PC".into(), pc_tx).await.unwrap();
        let mac = Service::start(&base.join("mac"), "Mac".into(), mac_tx).await.unwrap();
        let mac_addr = mac.node().endpoint.addr();
        pc.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([mac_addr]));

        // Sin abrir el vínculo en el Mac, el pedido se rechaza y allá no aparece nada.
        let closed = pc.pair(mac.id(), std::future::pending()).await.unwrap_err();
        assert!(closed.to_string().contains("no está esperando"), "{closed:#}");
        assert!(mac.peers().is_empty());
        assert!(mac_rx.try_recv().is_err());

        // El código lo muestra el Mac; lo "escribe" el PC.
        mac.open_pairing(Duration::from_secs(60));
        let (code_tx, code_rx) = tokio::sync::oneshot::channel::<String>();
        let shown = tokio::spawn(async move {
            let Event::PairCode { code, .. } = next(&mut mac_rx, |e| matches!(e, Event::PairCode { .. })).await else { unreachable!() };
            code_tx.send(code).unwrap();
            mac_rx
        });
        let peer = pc.pair(mac.id(), async move { Ok(code_rx.await?) }).await.unwrap();
        assert_eq!(peer.name, "Mac");
        let mut mac_rx = shown.await.unwrap();
        next(&mut mac_rx, |e| matches!(e, Event::Paired { .. })).await;

        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        let Event::PeerLayout { id, side, .. } = next(&mut mac_rx, |e| matches!(e, Event::PeerLayout { .. })).await else { unreachable!() };
        assert_eq!((id, side), (pc.id(), Side::Left));
        assert_eq!(pc.connected(), vec![mac.id()]);

        // Una carpeta arrastrada al borde llega entera a las Descargas del otro.
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let folder = base.join("Fotos");
        std::fs::create_dir_all(folder.join("viaje")).unwrap();
        std::fs::write(folder.join("viaje/playa.jpg"), vec![7u8; 300_000]).unwrap();
        std::fs::write(folder.join("nota.txt"), "hola ñ").unwrap();
        pc.send_files(mac.id(), vec![folder]);
        next(&mut pc_rx, |e| matches!(e, Event::FilesSent { count: 2, .. })).await;
        let Event::FilesReceived { paths, purpose, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(purpose, Purpose::Drop);
        assert_eq!(paths, vec![downloads.join("Fotos")]);
        assert_eq!(std::fs::read(downloads.join("Fotos/viaje/playa.jpg")).unwrap(), vec![7u8; 300_000]);
        assert_eq!(std::fs::read_to_string(downloads.join("Fotos/nota.txt")).unwrap(), "hola ñ");
        // Vienen de afuera: quedan marcados como lo que baja el navegador.
        #[cfg(windows)]
        for file in ["Fotos/nota.txt", "Fotos/viaje/playa.jpg"] {
            let mut zone = downloads.join(file).into_os_string();
            zone.push(":Zone.Identifier");
            assert!(std::fs::read_to_string(zone).unwrap().contains("ZoneId=3"), "{file}");
        }

        // Dejar de compartir no corta la sesión (el portapapeles sigue); olvidar sí.
        pc.share(None).unwrap();
        assert_eq!(pc.sharing(), None);
        pc.forget(&mac.id()).unwrap();
        assert!(pc.peers().is_empty());
        next(&mut mac_rx, |e| matches!(e, Event::Disconnected { .. })).await;
        let _ = std::fs::remove_dir_all(base);
    }

    pub(super) type Rx = mpsc::UnboundedReceiver<Event>;

    /// Dos servicios en el mismo proceso, ya vinculados (el PC encuentra al
    /// Mac sin depender del mDNS de la red).
    pub(super) async fn vinculados(base: &Path) -> (Service, Rx, Service, Rx) {
        let (pc_tx, pc_rx) = mpsc::unbounded_channel();
        let (mac_tx, mut mac_rx) = mpsc::unbounded_channel();
        let pc = Service::start(&base.join("pc"), "PC".into(), pc_tx).await.unwrap();
        let mac = Service::start(&base.join("mac"), "Mac".into(), mac_tx).await.unwrap();
        pc.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([mac.node().endpoint.addr()]));
        mac.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([pc.node().endpoint.addr()]));
        mac.open_pairing(Duration::from_secs(60));
        let (code_tx, code_rx) = tokio::sync::oneshot::channel::<String>();
        let shown = tokio::spawn(async move {
            let Event::PairCode { code, .. } = next(&mut mac_rx, |e| matches!(e, Event::PairCode { .. })).await else { unreachable!() };
            code_tx.send(code).unwrap();
            next(&mut mac_rx, |e| matches!(e, Event::Paired { .. })).await;
            mac_rx
        });
        pc.pair(mac.id(), async move { Ok(code_rx.await?) }).await.unwrap();
        let mac_rx = shown.await.unwrap();
        (pc, pc_rx, mac, mac_rx)
    }

    /// Escribe un archivo de `blocks` bloques de 1 MB con un byte distinto
    /// por bloque (para que importe el contenido, no solo el largo).
    pub(super) fn archivo_grande(path: &Path, blocks: usize) {
        use std::io::Write;
        let mut f = std::fs::File::create(path).unwrap();
        for b in 0..blocks {
            f.write_all(&vec![(b % 251) as u8; 1 << 20]).unwrap();
        }
    }

    /// Compara dos archivos por bloques (sin cargarlos enteros a memoria).
    pub(super) fn archivos_iguales(a: &Path, b: &Path) -> bool {
        use std::io::Read;
        let (mut fa, mut fb) = (std::fs::File::open(a).unwrap(), std::fs::File::open(b).unwrap());
        let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
        loop {
            let (na, nb) = (fa.read(&mut ba).unwrap(), fb.read(&mut bb).unwrap());
            if na != nb || ba[..na] != bb[..nb] {
                return false;
            }
            if na == 0 {
                return true;
            }
        }
    }

    /// `xfer2` completo: en los dos lados hay avance y el envío solo se da
    /// por enviado cuando el receptor confirma (el `Ack`).
    #[tokio::test]
    async fn xfer2_completo_avisa_progreso_y_termina_con_el_ack() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let src = base.join("grande.bin");
        let content: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &content).unwrap();
        pc.send_files(mac.id(), vec![src.clone()]);

        let Event::FilesSending { xfer, bytes, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        assert_eq!(bytes, content.len() as u64);
        // El avance del emisor llega hasta el total, antes del `FilesSent`.
        next(&mut pc_rx, |e| matches!(e, Event::FilesProgress { xfer: x, outgoing: true, have, total, .. } if *x == xfer && *have == *total)).await;
        next(&mut pc_rx, |e| matches!(e, Event::FilesSent { xfer: x, count: 1, .. } if *x == xfer)).await;
        // Y el receptor avisó que llegaba, avanzó y terminó.
        let Event::FilesIncoming { bytes, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesIncoming { .. })).await else { unreachable!() };
        assert_eq!(bytes, content.len() as u64);
        next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have, total, .. } if *have == *total)).await;
        let Event::FilesReceived { paths, purpose, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(purpose, Purpose::Drop);
        assert_eq!(paths, vec![downloads.join("grande.bin")]);
        assert_eq!(std::fs::read(downloads.join("grande.bin")).unwrap(), content);

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Cancelar desde el emisor o desde el receptor: los dos lados ven
    /// `FilesCancelled` y lo que el receptor alcanzó a escribir se borra.
    #[tokio::test]
    async fn xfer2_cancelar_desde_el_emisor_y_desde_el_receptor() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-cancel-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();
        let big = base.join("grande.bin");
        archivo_grande(&big, 256);

        // Desde el emisor, con la transferencia ya en curso.
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have, .. } if *have > 0)).await;
        pc.cancel_files(xfer);
        next(&mut pc_rx, |e| matches!(e, Event::FilesCancelled { xfer: x, outgoing: true, by_peer: false } if *x == xfer)).await;
        next(&mut mac_rx, |e| matches!(e, Event::FilesCancelled { outgoing: false, by_peer: true, .. })).await;
        assert!(!downloads.join("grande.bin").exists(), "lo parcial se borró");

        // Desde el receptor.
        pc.send_files(mac.id(), vec![big.clone()]);
        next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await;
        let Event::FilesIncoming { xfer: rx_xfer, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesIncoming { .. })).await else { unreachable!() };
        mac.cancel_files(rx_xfer);
        next(&mut mac_rx, |e| matches!(e, Event::FilesCancelled { xfer: x, outgoing: false, by_peer: false } if *x == rx_xfer)).await;
        next(&mut pc_rx, |e| matches!(e, Event::FilesCancelled { outgoing: true, by_peer: true, .. })).await;
        assert!(!downloads.join("grande.bin").exists(), "lo parcial se borró");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Se corta el enlace a mitad de un envío `xfer2`: el emisor pausa, el
    /// receptor guarda lo escrito y, cuando vuelve el vínculo, el envío
    /// sigue hasta terminar (con el archivo completo en el otro lado).
    #[tokio::test]
    async fn xfer2_reanuda_tras_cortarse_el_enlace() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-resume-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        let big = base.join("grande.bin");
        archivo_grande(&big, 256);
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesIncoming { .. })).await;
        // Se corta el enlace (solo la sesión: el Mac sigue ahí, con lo que
        // alcanzó a escribir guardado para reanudar).
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        next(&mut pc_rx, |e| matches!(e, Event::FilesPaused { xfer: x, outgoing: true } if *x == xfer)).await;
        // El conector de `share` reabre la sesión solo y el envío sigue.
        next(&mut pc_rx, |e| matches!(e, Event::FilesSent { xfer: x, .. } if *x == xfer)).await;
        let Event::FilesReceived { paths, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(paths, vec![downloads.join("grande.bin")]);
        assert!(archivos_iguales(&big, &downloads.join("grande.bin")), "el archivo reanudado quedó completo");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El receptor con un envío a medias guardado (mismo id y mismas
    /// entradas): contesta `Resume` con lo que ya tiene, sigue escribiendo
    /// desde ahí y confirma con `Ack` al terminar.
    #[tokio::test]
    async fn xfer2_el_receptor_reanuda_desde_el_avance_guardado() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-seed-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let full: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let entries = vec![files::Entry { path: "doc.bin".into(), dir: false, size: full.len() as u64 }];
        // Lo que el Mac alcanzó a escribir de un envío anterior, ya en disco.
        let dir = downloads.join("previo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("doc.bin"), &full[..400]).unwrap();
        lock(&mac.shared.incoming_partial).insert(
            (pc.id(), 4242),
            PartialIncoming {
                entries: entries.clone(),
                purpose: Purpose::Drop,
                base: dir.clone(),
                renames: vec![("doc.bin".into(), "doc.bin".into())],
                roots: vec![dir.join("doc.bin")],
                have: 400,
                local_xfer: 77,
                expires: Instant::now() + Duration::from_secs(600),
                tag: None,
            },
        );
        // El emisor (a mano, por la conexión ya abierta) manda el mismo
        // `Offer` y espera el `Resume`.
        let conn = lock(&pc.shared.links).get(&mac.id()).unwrap().conn.clone();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(&mut send, &files::Offer { purpose: Purpose::Drop, entries, id: 4242, clip_seq: None, migrate: None }).await.unwrap();
        let msg: XferMsg = read_frame(&mut recv).await.unwrap().unwrap();
        assert_eq!(msg, XferMsg::Resume { offset: 400 });
        send.write_all(&full[400..]).await.unwrap();
        send.finish().unwrap();
        loop {
            match read_frame::<_, XferMsg>(&mut recv).await.unwrap().unwrap() {
                XferMsg::Ack { have } => {
                    assert_eq!(have, full.len() as u64);
                    break;
                }
                XferMsg::Progress { .. } => {}
                other => panic!("respuesta inesperada: {other:?}"),
            }
        }
        let Event::FilesReceived { xfer, paths, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(xfer, 77, "se reusa el id local del envío a medias");
        assert_eq!(paths, vec![dir.join("doc.bin")]);
        assert_eq!(std::fs::read(dir.join("doc.bin")).unwrap(), full);

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Un envío de antes de `xfer2` (corriente de un solo sentido, sin id):
    /// el receptor igual avisa que llega, el avance y la llegada.
    #[tokio::test]
    async fn antes_de_xfer2_llega_por_uni_y_avisa_igual() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-legacy-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let offer = files::Offer {
            purpose: Purpose::Drop,
            entries: vec![
                files::Entry { path: "viejo.txt".into(), dir: false, size: 5 },
                files::Entry { path: "vacio.txt".into(), dir: false, size: 0 },
            ],
            id: 0,
            clip_seq: None, migrate: None,
        };
        let conn = lock(&pc.shared.links).get(&mac.id()).unwrap().conn.clone();
        let mut stream = conn.open_uni().await.unwrap();
        write_frame(&mut stream, &offer).await.unwrap();
        stream.write_all(b"hola!").await.unwrap();
        stream.finish().unwrap();
        let _ = stream.stopped().await;

        let Event::FilesIncoming { bytes, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesIncoming { .. })).await else { unreachable!() };
        assert_eq!(bytes, 5);
        next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have: 5, .. })).await;
        let Event::FilesReceived { paths, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(paths, vec![downloads.join("viejo.txt"), downloads.join("vacio.txt")]);
        assert_eq!(std::fs::read(downloads.join("viejo.txt")).unwrap(), b"hola!");
        assert_eq!(std::fs::read(downloads.join("vacio.txt")).unwrap(), b"");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Sin enlace, `send_files` falla con `xfer: None` y un motivo claro.
    #[tokio::test]
    async fn sin_enlace_el_envio_falla_sin_id() {
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-nolink-{}", std::process::id()));
        let (pc, mut pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let src = base.join("nota.txt");
        std::fs::write(&src, b"hola").unwrap();
        pc.send_files(mac.id(), vec![src]);
        let Event::FilesFailed { xfer, reason } = next(&mut pc_rx, |e| matches!(e, Event::FilesFailed { .. })).await else { unreachable!() };
        assert_eq!(xfer, None);
        assert!(reason.contains("conexión"), "{reason}");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El reloj de la pausa: si un intento avanzó (más bytes confirmados),
    /// la cuenta parte de cero y la pausa se avisa de nuevo. Un segundo
    /// corte mucho después no debe fallar al tiro sin avisar.
    #[test]
    fn el_reloj_de_pausa_se_reinicia_cuando_el_intento_avanza() {
        let t0 = Instant::now();
        let mut pause = PauseTracker::new();
        assert!(pause.al_cortarse(100, true, t0), "el primer corte avisa");
        assert!(!pause.al_cortarse(100, false, t0 + Duration::from_secs(60)), "el mismo corte no reavisa");
        assert!(pause.al_cortarse(90, true, t0 + Duration::from_secs(70)), "retomó y se cortó antes de avanzar: avisa");
        assert!(pause.vencio(t0 + Duration::from_secs(121), XFER_RESUME_WAIT));
        // El intento reanudó y avanzó hasta 250: la pausa es nueva.
        let t1 = t0 + Duration::from_secs(130);
        assert!(pause.al_cortarse(250, true, t1), "al avanzar, el corte siguiente vuelve a avisar");
        assert!(!pause.vencio(t1 + Duration::from_secs(60), XFER_RESUME_WAIT), "no vence con la cuenta vieja");
        assert!(pause.vencio(t1 + XFER_RESUME_WAIT + Duration::from_secs(1), XFER_RESUME_WAIT));
    }

    /// Un `ts` ajeno enorme no entra en pánico ni queda en el futuro; uno
    /// normal calza exacto y el 0 es el origen.
    #[test]
    fn la_hora_desde_ms_ajeno_no_panica_ni_es_futura() {
        assert_eq!(system_time_from_ms(0), UNIX_EPOCH);
        assert_eq!(system_time_from_ms(1_763_000_000_000).duration_since(UNIX_EPOCH).unwrap().as_millis(), 1_763_000_000_000);
        let far = system_time_from_ms(u64::MAX);
        assert!(far <= SystemTime::now(), "nunca en el futuro");
    }

    /// `record_clip` con `forced` ocupado por OTRA entrada asigna un número
    /// local nuevo (no quedan dos con el mismo `seq`), y `heard_clip_ack`
    /// solo marca lo que este equipo mandó.
    #[tokio::test]
    async fn el_seq_forzado_no_colisiona_y_el_ack_solo_marca_lo_propio() {
        let base = std::env::temp_dir().join(format!("atic-kvm-clip-forced-{}", std::process::id()));
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let now = SystemTime::now();
        let local = record_clip(&pc.shared, None, ClipItemKind::Text, 5, "local".into(), now, Some(ClipContent::Text("local".into())), Some(42));
        assert_eq!(local, 42);
        let ajeno = record_clip(&pc.shared, Some((mac.id(), "Mac".into())), ClipItemKind::Text, 4, "otro".into(), now, Some(ClipContent::Text("otro".into())), Some(42));
        assert_ne!(ajeno, 42, "el 42 ya era de la copia local: esta recibe otro");
        let seqs: Vec<u64> = pc.clip_history().iter().map(|e| e.seq).collect();
        assert_eq!(seqs.iter().collect::<std::collections::HashSet<_>>().len(), seqs.len(), "sin seq duplicados: {seqs:?}");

        // Un ack por la copia que vino del otro no marca nada; por la propia, sí.
        heard_clip_ack(&pc.shared, mac.id(), ajeno);
        assert!(pc.clip_history().iter().find(|e| e.seq == ajeno).unwrap().delivered_to.is_empty());
        heard_clip_ack(&pc.shared, mac.id(), local);
        assert_eq!(pc.clip_history().iter().find(|e| e.seq == local).unwrap().delivered_to, vec![mac.id()]);

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// `remove_roots_sync` no sigue enlaces: una raíz que es enlace se borra
    /// como enlace (su destino queda intacto), y un enlace dentro de una
    /// raíz tampoco se sigue.
    #[test]
    fn borrar_raices_no_sigue_enlaces() {
        let base = std::env::temp_dir().join(format!("atic-kvm-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let target = base.join("destino");
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("intacto.txt"), b"no borrar").unwrap();
            let link = base.join("enlace");
            symlink(&target, &link).unwrap();
            remove_roots_sync(std::slice::from_ref(&link));
            assert!(target.join("intacto.txt").exists(), "el destino del enlace no se tocó");
            assert!(std::fs::symlink_metadata(&link).is_err(), "el enlace mismo sí se borró");

            let root = base.join("raiz");
            std::fs::create_dir_all(&root).unwrap();
            symlink(target.join("intacto.txt"), root.join("enlace-adentro")).unwrap();
            remove_roots_sync(std::slice::from_ref(&root));
            assert!(target.join("intacto.txt").exists());
            assert!(std::fs::symlink_metadata(&root).is_err());
        }
        let _ = std::fs::remove_dir_all(base);
    }

    /// Reanudar solo con `connect` (sin compartir el mouse, sin conector de
    /// `share`): el emisor reconecta solo y el archivo queda completo tras
    /// cortes repetidos, comparando el contenido entero.
    #[tokio::test]
    async fn xfer2_reanuda_solo_con_connect_y_cortes_repetidos() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-reconnect-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();
        assert!(pc.shares().is_empty(), "sin compartir: nadie reconecta por `share`");

        let big = base.join("grande.bin");
        archivo_grande(&big, 384);
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have, .. } if *have > 0)).await;

        // Primer corte: los dos lados pausan y el emisor reconecta solo.
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        next(&mut pc_rx, |e| matches!(e, Event::FilesPaused { xfer: x, outgoing: true } if *x == xfer)).await;
        next(&mut mac_rx, |e| matches!(e, Event::FilesPaused { outgoing: false, .. })).await;
        let Event::FilesProgress { have: have_1, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have, .. } if *have >= 32 * 1024 * 1024)).await else { unreachable!() };
        assert!(have_1 >= 32 * 1024 * 1024);

        // Segundo corte, ya avanzado el reanudado: la pausa se avisa de nuevo.
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"segundo corte");
        next(&mut pc_rx, |e| matches!(e, Event::FilesPaused { xfer: x, outgoing: true } if *x == xfer)).await;

        next(&mut pc_rx, |e| matches!(e, Event::FilesSent { xfer: x, .. } if *x == xfer)).await;
        next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await;
        assert!(archivos_iguales(&big, &downloads.join("grande.bin")), "el contenido completo calza tras dos cortes");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El receptor pausado avisa `FilesPaused`; si vence el plazo sin
    /// reanudar, lo parcial se borra solo y llega `FilesFailed`, sin que
    /// tenga que llegar otro envío. (El emisor es manual, para que no
    /// reconecte antes del barrido.)
    #[tokio::test]
    async fn xfer2_receptor_pausado_vence_y_borra_lo_parcial() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-expire-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let full: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let offer = files::Offer { purpose: Purpose::Drop, entries: vec![files::Entry { path: "doc.bin".into(), dir: false, size: full.len() as u64 }], id: 5150, clip_seq: None, migrate: None };
        let conn = lock(&pc.shared.links).get(&mac.id()).unwrap().conn.clone();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(&mut send, &offer).await.unwrap();
        let _: XferMsg = read_frame(&mut recv).await.unwrap().unwrap();
        send.write_all(&full[..600_000]).await.unwrap();
        let _ = send.reset(99u32.into());
        let Event::FilesPaused { xfer: local, outgoing: false } = next(&mut mac_rx, |e| matches!(e, Event::FilesPaused { outgoing: false, .. })).await else { unreachable!() };
        assert!(downloads.join("doc.bin").exists(), "lo parcial quedó guardado");

        // Vence el plazo (se acorta el reloj a mano; el barrido corre solo).
        {
            let mut partials = lock(&mac.shared.incoming_partial);
            let p = partials.get_mut(&(pc.id(), 5150)).expect("el parcial guardado");
            p.expires = Instant::now() - Duration::from_secs(1);
            assert_eq!(p.local_xfer, local);
        }
        let Event::FilesFailed { xfer, reason } = next(&mut mac_rx, |e| matches!(e, Event::FilesFailed { xfer: Some(x), .. } if *x == local)).await else { unreachable!() };
        assert_eq!(xfer, Some(local));
        assert!(reason.contains("venció"), "{reason}");
        assert!(!downloads.join("doc.bin").exists(), "lo parcial se borró");
        assert!(lock(&mac.shared.incoming_partial).is_empty());

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Cancelar un entrante pausado: borra lo parcial, avisa la cancelación
    /// aquí, y si el emisor reintenta se le contesta que se canceló.
    #[tokio::test]
    async fn xfer2_cancelar_un_pausado_borra_y_contesta_cancelado() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-cancelpaused-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let big = base.join("grande.bin");
        archivo_grande(&big, 256);
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesIncoming { .. })).await;
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        let Event::FilesPaused { xfer: rx_local, outgoing: false } = next(&mut mac_rx, |e| matches!(e, Event::FilesPaused { outgoing: false, .. })).await else { unreachable!() };
        mac.cancel_files(rx_local);
        next(&mut mac_rx, |e| matches!(e, Event::FilesCancelled { xfer: x, outgoing: false, by_peer: false } if *x == rx_local)).await;
        // Al reintentar, el emisor se entera de la cancelación (vuelva el
        // vínculo con el `pc.connect` de abajo o con el reintento propio).
        // Si ya volvió solo, este `connect` sobra y se cierra por repetido: da igual.
        let _ = mac.connect(pc.id()).await;
        let _ = pc.connect(mac.id()).await;
        next(&mut pc_rx, |e| matches!(e, Event::FilesCancelled { xfer: x, outgoing: true, by_peer: true } if *x == xfer)).await;
        assert!(!downloads.join("grande.bin").exists(), "nada parcial quedó");
        assert!(!downloads.join("grande (2).bin").exists(), "no se duplicó el archivo");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Cancelar aquí un envío en pausa le llega al otro cuando vuelve el vínculo: borra
    /// lo parcial sin esperar el plazo.
    #[tokio::test]
    async fn xfer2_cancelar_en_pausa_el_que_sale_avisa_al_volver() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-cancelout-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();
        let big = base.join("grande.bin");
        archivo_grande(&big, 256);
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have, .. } if *have > 0)).await;
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        next(&mut pc_rx, |e| matches!(e, Event::FilesPaused { xfer: x, outgoing: true } if *x == xfer)).await;
        pc.cancel_files(xfer);
        next(&mut pc_rx, |e| matches!(e, Event::FilesCancelled { xfer: x, outgoing: true, .. } if *x == xfer)).await;
        let _ = mac.connect(pc.id()).await;
        next(&mut mac_rx, |e| matches!(e, Event::FilesCancelled { outgoing: false, by_peer: true, .. })).await;
        assert!(!downloads.join("grande.bin").exists(), "lo parcial se borró");
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El archivo de origen cambió entre el comienzo y la reanudación: el
    /// emisor falla con motivo claro y el receptor se entera por `Failed`,
    /// borrando lo parcial (no mezcla versiones ni reintenta).
    #[tokio::test]
    async fn xfer2_fuente_cambiada_al_reanudar_falla_en_los_dos_lados() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-changed-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let big = base.join("grande.bin");
        archivo_grande(&big, 512);
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesProgress { outgoing: false, have, .. } if *have > 0)).await;
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        next(&mut pc_rx, |e| matches!(e, Event::FilesPaused { xfer: x, outgoing: true } if *x == xfer)).await;
        // Cambia de tamaño (y de hora) mientras el envío está pausado.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&big).unwrap();
            f.write_all("un byte más".as_bytes()).unwrap();
        }
        let Event::FilesFailed { reason, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesFailed { xfer: Some(x), .. } if *x == xfer)).await else { unreachable!() };
        assert!(reason.contains("cambió mientras se mandaba"), "{reason}");
        let Event::FilesFailed { reason: rx_reason, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesFailed { .. })).await else { unreachable!() };
        assert!(rx_reason.contains("no pudo seguir mandando"), "{rx_reason}");
        assert!(!downloads.join("grande.bin").exists(), "lo parcial se borró");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Si el receptor no puede escribir (aquí las Descargas son un archivo),
    /// el emisor lo sabe al tiro por `Failed`: no lo trata como un corte a
    /// reintentar por dos minutos.
    #[tokio::test]
    async fn xfer2_receptor_que_falla_avisa_al_emisor() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-recfail-{}", std::process::id()));
        let not_a_dir = base.join("descargas");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(&not_a_dir, b"soy un archivo, no una carpeta").unwrap();
        std::env::set_var("ATIC_KVM_DOWNLOADS", &not_a_dir);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let src = base.join("nota.txt");
        std::fs::write(&src, b"hola").unwrap();
        pc.send_files(mac.id(), vec![src]);
        let Event::FilesFailed { reason, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesFailed { .. })).await else { unreachable!() };
        assert!(!reason.is_empty(), "{reason}");
        next(&mut mac_rx, |e| matches!(e, Event::FilesFailed { .. })).await;

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// `forget(peer)` termina los envíos con ese equipo: el saliente pausado
    /// falla al tiro (sin esperar el plazo), y del lado que olvida se borra
    /// lo parcial entrante y el pendiente de portapapeles de ese equipo.
    #[tokio::test]
    async fn xfer2_olvidar_un_equipo_termina_sus_envios() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-forget-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let big = base.join("grande.bin");
        archivo_grande(&big, 128);
        pc.send_files(mac.id(), vec![big.clone()]);
        let Event::FilesSending { xfer, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesSending { .. })).await else { unreachable!() };
        next(&mut mac_rx, |e| matches!(e, Event::FilesIncoming { .. })).await;
        lock(&mac.shared.links).get(&pc.id()).unwrap().conn.close(0u32.into(), b"corte de prueba");
        next(&mut pc_rx, |e| matches!(e, Event::FilesPaused { xfer: x, outgoing: true } if *x == xfer)).await;
        next(&mut mac_rx, |e| matches!(e, Event::FilesPaused { outgoing: false, .. })).await;
        assert!(downloads.join("grande.bin").exists(), "hay parcial en el Mac");
        lock(&mac.shared.clip_pending).insert(pc.id(), PendingClip { seq: 9, kind: ClipItemKind::Text, size: 1, ts: 1 });

        mac.forget(&pc.id()).unwrap();
        assert!(lock(&mac.shared.clip_pending).get(&pc.id()).is_none(), "el pendiente se borró");
        assert!(lock(&mac.shared.incoming_partial).keys().all(|(peer, _)| *peer != pc.id()), "el parcial se olvidó");
        for _ in 0..100 {
            if !downloads.join("grande.bin").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!downloads.join("grande.bin").exists(), "el parcial se borró");

        pc.forget(&mac.id()).unwrap();
        let Event::FilesFailed { reason, .. } = next(&mut pc_rx, |e| matches!(e, Event::FilesFailed { xfer: Some(x), .. } if *x == xfer)).await else { unreachable!() };
        assert!(reason.contains("olvidó"), "{reason}");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Un parcial contado que ya no está en disco (o no alcanza los bytes)
    /// no se reanuda: se parte de 0 limpio y el contenido queda completo,
    /// con el mismo nombre de raíz.
    #[tokio::test]
    async fn xfer2_parcial_que_no_esta_en_disco_parte_de_cero() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-hole-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let full: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let entries = vec![files::Entry { path: "doc.bin".into(), dir: false, size: full.len() as u64 }];
        // Dice tener 400, pero en disco hay solo 100: reanudar ahí sería un
        // hueco de ceros silencioso.
        let dir = downloads.join("previo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("doc.bin"), &full[..100]).unwrap();
        lock(&mac.shared.incoming_partial).insert(
            (pc.id(), 4243),
            PartialIncoming {
                entries: entries.clone(),
                purpose: Purpose::Drop,
                base: dir.clone(),
                renames: vec![("doc.bin".into(), "doc.bin".into())],
                roots: vec![dir.join("doc.bin")],
                have: 400,
                local_xfer: 78,
                expires: Instant::now() + Duration::from_secs(600),
                tag: None,
            },
        );
        let conn = lock(&pc.shared.links).get(&mac.id()).unwrap().conn.clone();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(&mut send, &files::Offer { purpose: Purpose::Drop, entries, id: 4243, clip_seq: None, migrate: None }).await.unwrap();
        let msg: XferMsg = read_frame(&mut recv).await.unwrap().unwrap();
        assert_eq!(msg, XferMsg::Resume { offset: 0 }, "no está en disco: de cero");
        send.write_all(&full).await.unwrap();
        send.finish().unwrap();
        loop {
            match read_frame::<_, XferMsg>(&mut recv).await.unwrap().unwrap() {
                XferMsg::Ack { have } => {
                    assert_eq!(have, full.len() as u64);
                    break;
                }
                XferMsg::Progress { .. } => {}
                other => panic!("respuesta inesperada: {other:?}"),
            }
        }
        let Event::FilesReceived { paths, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(paths, vec![dir.join("doc.bin")]);
        assert_eq!(std::fs::read(dir.join("doc.bin")).unwrap(), full);

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El mismo `Offer` llega cuando la tarea anterior todavía no notó el
    /// corte: el intento nuevo la interrumpe, espera a que guarde su
    /// parcial y sigue desde ahí, sin duplicar el archivo.
    #[tokio::test]
    async fn xfer2_mismo_offer_interrumpe_al_anterior_y_sigue() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-race-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let full: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let offer = files::Offer { purpose: Purpose::Drop, entries: vec![files::Entry { path: "doc.bin".into(), dir: false, size: full.len() as u64 }], id: 7777, clip_seq: None, migrate: None };
        let conn = lock(&pc.shared.links).get(&mac.id()).unwrap().conn.clone();

        // Primer intento: escribe un tramo y queda esperando más (el corte
        // todavía no se nota en el receptor).
        let (mut send1, mut recv1) = conn.open_bi().await.unwrap();
        write_frame(&mut send1, &offer).await.unwrap();
        assert_eq!(read_frame::<_, XferMsg>(&mut recv1).await.unwrap().unwrap(), XferMsg::Resume { offset: 0 });
        send1.write_all(&full[..600_000]).await.unwrap();
        // Espera a que el primero de verdad haya escrito los dos tramos
        // completos; si no, la interrupción puede ganarle a la lectura.
        for _ in 0..250 {
            if std::fs::metadata(downloads.join("doc.bin")).map_or(0, |m| m.len()) >= 512 * 1024 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(std::fs::metadata(downloads.join("doc.bin")).map_or(0, |m| m.len()) >= 512 * 1024);

        // Segundo intento, mismo equipo e id: corta al primero y sigue
        // desde lo ya escrito (dos tramos de 256 KB completos).
        let (mut send2, mut recv2) = conn.open_bi().await.unwrap();
        write_frame(&mut send2, &offer).await.unwrap();
        let resumed_at = loop {
            match read_frame::<_, XferMsg>(&mut recv2).await.unwrap().unwrap() {
                XferMsg::Resume { offset } => break offset,
                XferMsg::Progress { .. } => continue,
                other => panic!("respuesta inesperada: {other:?}"),
            }
        };
        assert_eq!(resumed_at, 512 * 1024, "siguió desde lo que el primero alcanzó a guardar");
        send2.write_all(&full[resumed_at as usize..]).await.unwrap();
        send2.finish().unwrap();
        loop {
            match read_frame::<_, XferMsg>(&mut recv2).await.unwrap().unwrap() {
                XferMsg::Ack { have } => {
                    assert_eq!(have, full.len() as u64);
                    break;
                }
                XferMsg::Progress { .. } => {}
                other => panic!("respuesta inesperada: {other:?}"),
            }
        }
        next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await;
        assert_eq!(std::fs::read(downloads.join("doc.bin")).unwrap(), full);
        assert!(!downloads.join("doc (2).bin").exists(), "no se duplicó el archivo");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El `Ack` se perdió porque la conexión cayó al terminar: el receptor
    /// recuerda el id completado y contesta `Resume`/`Ack` con el total sin
    /// escribir el archivo de nuevo ni avisar de nuevo.
    #[tokio::test]
    async fn xfer2_ack_perdido_se_contesta_sin_duplicar() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-xfer2-acklost-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let full: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let entries = vec![files::Entry { path: "doc.bin".into(), dir: false, size: full.len() as u64 }];
        let dir = downloads.join("previo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("doc.bin"), &full).unwrap();
        lock(&mac.shared.incoming_done).push((
            (pc.id(), 9999),
            DoneIncoming { entries: entries.clone(), purpose: Purpose::Drop, expires: Instant::now() + Duration::from_secs(600) },
        ));
        // Vacía lo que hubiera en el buzón de eventos hasta aquí.
        while mac_rx.try_recv().is_ok() {}

        let conn = lock(&pc.shared.links).get(&mac.id()).unwrap().conn.clone();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(&mut send, &files::Offer { purpose: Purpose::Drop, entries, id: 9999, clip_seq: None, migrate: None }).await.unwrap();
        assert_eq!(read_frame::<_, XferMsg>(&mut recv).await.unwrap().unwrap(), XferMsg::Resume { offset: 1000 });
        assert_eq!(read_frame::<_, XferMsg>(&mut recv).await.unwrap().unwrap(), XferMsg::Ack { have: 1000 });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(std::fs::read(dir.join("doc.bin")).unwrap(), full);
        assert!(!dir.join("doc (2).bin").exists(), "no se escribió de nuevo");
        let mut avisos = Vec::new();
        while let Ok(e) = mac_rx.try_recv() {
            avisos.push(e);
        }
        assert!(!avisos.iter().any(|e| matches!(e, Event::FilesReceived { .. })), "ni avisa de nuevo: {avisos:?}");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Si se suelta muy rápido, `Dropped` llega antes de que la recolección
    /// termine: se espera su resultado y se manda igual. `Disarmed` (el
    /// cursor se alejó) sigue sin mandar nada.
    #[tokio::test]
    async fn arrastre_soltado_rapido_espera_la_recoleccion() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-drag-quick-{}", std::process::id()));
        let downloads = base.join("descargas");
        std::env::set_var("ATIC_KVM_DOWNLOADS", &downloads);
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let src = base.join("soltado.txt");
        std::fs::write(&src, "llegué aunque solté rápido".as_bytes()).unwrap();
        let epoch = pc.shared.drag_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel::<Vec<PathBuf>>();
        *lock(&pc.shared.drag_collecting) = Some((epoch, mac.id(), rx));
        manejar_drag_edge(pc.shared.clone(), tokio::runtime::Handle::current(), DragEdge::Dropped(Some(mac.id())));
        tx.send(vec![src.clone()]).unwrap();
        let Event::FilesReceived { paths, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(paths, vec![downloads.join("soltado.txt")]);
        assert_eq!(std::fs::read_to_string(downloads.join("soltado.txt")).unwrap(), "llegué aunque solté rápido");

        // Desarmado a mitad de recolección: no se manda nada de esto otro.
        let src2 = base.join("descartado.txt");
        std::fs::write(&src2, "no debía llegar".as_bytes()).unwrap();
        let epoch2 = pc.shared.drag_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx2, rx2) = oneshot::channel::<Vec<PathBuf>>();
        *lock(&pc.shared.drag_collecting) = Some((epoch2, mac.id(), rx2));
        manejar_drag_edge(pc.shared.clone(), tokio::runtime::Handle::current(), DragEdge::Disarmed);
        let _ = tx2.send(vec![src2]);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!downloads.join("descartado.txt").exists(), "desarmado no manda nada");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Los archivos copiados llegan con su `seq` dentro del `Offer`: el otro
    /// anota la MISMA entrada (mismo `seq`, de este equipo) y contesta el
    /// `ClipAck` con ese número. OJO: esta prueba deja archivos en el
    /// portapapeles real de este equipo (el receptor llama a
    /// `clip.set_files`): no correrla hasta que el portapapeles de prueba
    /// sea en memoria (otra rama). Queda escrita y compilando.
    #[tokio::test]
    async fn archivos_copiados_llegan_con_su_seq_en_el_offer() {
        let _guard = lock(&ARCHIVOS_LOCK);
        let base = std::env::temp_dir().join(format!("atic-kvm-clip-files-{}", std::process::id()));
        std::env::set_var("ATIC_KVM_DOWNLOADS", base.join("descargas"));
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        let src = base.join("copiado.txt");
        std::fs::write(&src, b"copiado").unwrap();
        send_local_clip_files(&pc.shared, std::slice::from_ref(&src)).await;
        let seq = pc.clip_history()[0].seq;
        let Event::FilesReceived { paths, .. } = next(&mut mac_rx, |e| matches!(e, Event::FilesReceived { .. })).await else { unreachable!() };
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"copiado");
        let history = mac.clip_history();
        let entry = history.iter().find(|e| e.kind == ClipItemKind::Files).expect("quedó en el historial del Mac");
        assert_eq!(entry.seq, seq, "el mismo seq que anotó el PC");
        assert_eq!(entry.from.as_ref().map(|(id, _)| *id), Some(pc.id()));

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Con el portapapeles compartido apagado, `recopy` solo copia aquí: al
    /// otro no le llega nada nuevo. OJO: `recopy` escribe el portapapeles
    /// real de este equipo: no correrla hasta que el portapapeles de prueba
    /// sea en memoria. Queda escrita y compilando.
    #[tokio::test]
    async fn recopyar_con_el_portapapeles_apagado_solo_copia_aqui() {
        let base = std::env::temp_dir().join(format!("atic-kvm-recopy-off-{}", std::process::id()));
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();
        send_local_clip(&pc.shared, &Msg::ClipText { text: "solo aquí".into() });
        let seq = pc.clip_history()[0].seq;
        // Vacía el historial del Mac (le llegó la copia de arriba).
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = mac.clip_history().len();

        pc.set_clipboard(false);
        pc.recopy(seq).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(mac.clip_history().len(), before, "con el portapapeles apagado no va a los equipos");
        assert!(!pc.clip_history()[0].delivered_to.contains(&mac.id()));

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El portapapeles se puede permitir con un solo equipo, pidiéndolo: lo copiado pasa
    /// recién cuando los dos lo comparten, y deja de pasar al quitarlo.
    #[tokio::test]
    async fn el_portapapeles_se_pide_y_se_da_por_equipo() {
        let base = std::env::temp_dir().join(format!("atic-kvm-clip-ask-{}", std::process::id()));
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        mac.set_clipboard(false);
        pc.connect(mac.id()).await.unwrap();
        let until = |pc: &Service, id: EndpointId, want: (bool, bool)| {
            let pc = pc.shared.clone();
            async move {
                for _ in 0..100 {
                    let now = (shares_clipboard_with(&pc, &id), lock(&pc.links).get(&id).is_some_and(|l| l.shares_clipboard));
                    if now == want {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                panic!("no llegó a {want:?}");
            }
        };
        until(&pc, mac.id(), (true, false)).await;
        send_local_clip(&pc.shared, &Msg::ClipText { text: "no pasa".into() });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(mac.clip_history().is_empty());

        assert!(pc.ask_access(&mac.id(), Access::Clipboard));
        let Event::AccessAsked { id, what, .. } = next(&mut mac_rx, |e| matches!(e, Event::AccessAsked { .. })).await else { unreachable!() };
        assert_eq!((id, what), (pc.id(), Access::Clipboard));
        mac.set_clipboard_with(pc.id(), Some(true));
        until(&pc, mac.id(), (true, true)).await;
        send_local_clip(&pc.shared, &Msg::ClipText { text: "pasa".into() });
        next(&mut mac_rx, |e| matches!(e, Event::Clipboard { .. })).await;

        mac.set_clipboard_with(pc.id(), None);
        until(&pc, mac.id(), (true, false)).await;

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Lo guardado se restaura sin subir su `rev` (si otro lo cambió mientras
    /// este estaba apagado, gana el del otro), y un lado elegido después de
    /// guardarlo se pega encima.
    #[tokio::test]
    async fn restaurar_el_orden_no_sube_su_rev_y_respeta_un_lado_mas_nuevo() {
        use crate::layout::{DeviceRect, Layout3};
        let base = std::env::temp_dir().join(format!("atic-kvm-restaurar-{}", std::process::id()));
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let (me, other) = (pc.id().to_string(), mac.id().to_string());
        let rect = |id: &str, x: f64| DeviceRect { id: id.into(), x, y: 0., w: 1920., h: 1080., rot: 0 };
        let saved = Layout3 { rev: 100, devices: vec![rect(&me, 0.), rect(&other, 1920.)] };

        pc.restore_layout3(saved.clone());
        assert_eq!(pc.layout3(), saved, "sin lados más nuevos queda tal cual, con su rev");

        // Después de guardarlo, el otro (viejo) dijo que está a la izquierda.
        pc.set_placements([(mac.id(), Placement { side: Side::Left, rev: 200 })]);
        pc.restore_layout3(saved);
        let doc = pc.layout3();
        assert_eq!(doc.rev, 200);
        assert_eq!(crate::layout::to_side(&doc, &me, &other), Some(Side::Left));

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Con el cursor en el otro equipo, una sesión nueva con él reemplaza a la vieja (un corte
    /// rápido de red, el otro que despertó): el cursor vuelve a este equipo y puede volver a
    /// cruzar. Antes seguía tragándose el mouse y el teclado hacia un equipo que ya no los
    /// inyectaba, y el latido no lo notaba porque el otro sí contesta.
    #[tokio::test]
    async fn una_sesion_nueva_devuelve_el_cursor_que_estaba_en_el_otro() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-reemplazo-{}", std::process::id()));
        let (pc, mut pc_rx, mac, _mac_rx) = vinculados(&base).await;
        // El gancho de prueba, con una pantalla (en los tests no hay gancho real), y la sesión
        // con el Mac arriba sin que se abra el conector que reintenta.
        let (grab_tx, _grab_rx) = mpsc::unbounded_channel();
        let grab = Arc::new(Grab::new(Some(Side::Right), Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]), grab_tx));
        assert!(pc.shared.grab.set(grab.clone()).is_ok());
        *lock(&pc.shared.share) = Some(Share { peer: mac.id(), side: Side::Right });
        pc.connect(mac.id()).await.unwrap();
        update_connected(&pc.shared);
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó");
        assert!(grab.is_remote());

        session_replaced(&pc.shared, mac.id());
        assert!(!grab.is_remote(), "el cursor quedó en el otro equipo");
        next(&mut pc_rx, |e| matches!(e, Event::Home)).await;
        // La sesión sigue arriba, así que puede volver a cruzar.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Volver a llamar a `share` aborta el conector. La sesión que ese conector había abierto
    /// no se queda a medias: si el otro la corta después, se limpia y avisa. Antes quedaba
    /// en `links` sin nadie que la leyera: «arriba» para siempre, sin reconectar, con el cursor
    /// pegado en el otro equipo si se había cruzado.
    #[tokio::test]
    async fn volver_a_compartir_no_deja_una_sesion_zombi() {
        let base = std::env::temp_dir().join(format!("atic-kvm-zombi-{}", std::process::id()));
        let (pc, mut pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let share = Share { peer: mac.id(), side: Side::Right };
        pc.share(Some(share)).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        pc.share(Some(share)).unwrap();
        mac.stop();
        next(&mut pc_rx, |e| matches!(e, Event::Disconnected { .. })).await;
        assert!(pc.connected().is_empty());
        pc.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El otro acepta ver esta pantalla: llegan las pantallas y los cuadros, y al
    /// cortar (`stop_screen`) el otro lo sabe por `on_end`.
    #[tokio::test]
    async fn se_ve_la_pantalla_del_otro_si_acepta() {
        use atic_sync::video::{flags, ScreenInfo, ScreenRequest, ScreenSource, VideoControl, VideoFormat, VideoFrame};

        let base = std::env::temp_dir().join(format!("atic-kvm-pantalla-{}", std::process::id()));
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        // Un handler falso en el Mac: los cuadros van por `frames_tx` y el canal de
        // control se drena para mantenerlo vivo mientras dura la vista.
        let (frames_tx, frames_rx) = mpsc::channel(4);
        let frames = Mutex::new(Some(frames_rx));
        mac.set_screen_handler(Some(Arc::new(move |_request: ScreenRequest| -> std::result::Result<ScreenSource, String> {
            let (control, mut control_rx) = mpsc::unbounded_channel::<VideoControl>();
            tokio::spawn(async move {
                while control_rx.recv().await.is_some() {}
            });
            Ok(ScreenSource {
                frames: frames.lock().unwrap().take().expect("un solo pedido"),
                control,
                max_bitrate: 4_000_000,
                monitors: vec![
                    ScreenInfo { index: 0, width: 1920, height: 1080, primary: true },
                    ScreenInfo { index: 1, width: 2560, height: 1440, primary: false },
                ],
                monitor: 0,
            })
        })));
        pc.connect(mac.id()).await.unwrap();
        assert!(pc.screen_capable(&mac.id()));

        let (got_tx, mut got) = mpsc::unbounded_channel::<VideoFrame>();
        let (ready_tx, mut ready) = mpsc::unbounded_channel::<(Vec<ScreenInfo>, u32)>();
        let (end_tx, mut ended) = mpsc::unbounded_channel::<Option<String>>();
        let view = pc
            .watch_screen(
                mac.id(),
                1280,
                None,
                Box::new(move |monitors, current| {
                    let _ = ready_tx.send((monitors, current));
                }),
                Box::new(move |frame| {
                    let _ = got_tx.send(frame);
                }),
                Box::new(move |reason| {
                    let _ = end_tx.send(reason);
                }),
            )
            .expect("el otro está vinculado");

        let Event::ScreenAsked { ask, id, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenAsked { .. })).await else { unreachable!() };
        assert_eq!(id, pc.id());
        mac.answer_screen(ask, true);

        let (monitors, current) = tokio::time::timeout(Duration::from_secs(20), ready.recv()).await.expect("no llegó a tiempo").unwrap();
        assert_eq!((monitors.len(), current), (2, 0));

        frames_tx
            .send(VideoFrame { flags: flags::FORMAT, pts_us: 0, data: serde_json::to_vec(&VideoFormat { width: 1280, height: 720, rotation: 0 }).unwrap() })
            .await
            .unwrap();
        frames_tx.send(VideoFrame { flags: flags::KEY | flags::CONFIG, pts_us: 0, data: vec![0, 0, 0, 1, 0x67] }).await.unwrap();
        let format = tokio::time::timeout(Duration::from_secs(20), got.recv()).await.expect("no llegó a tiempo").unwrap();
        assert_eq!(format.format().map(|f| (f.width, f.height)), Some((1280, 720)));
        let key = tokio::time::timeout(Duration::from_secs(20), got.recv()).await.expect("no llegó a tiempo").unwrap();
        assert_eq!(key.data, vec![0, 0, 0, 1, 0x67]);
        assert_ne!(key.flags & flags::KEY, 0);

        let Event::ScreenWatched { ask: asked_on, on: true, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenWatched { on: true, .. })).await else { unreachable!() };
        assert_eq!(asked_on, ask);

        mac.stop_screen(None);
        let Event::ScreenWatched { ask: asked_off, on: false, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenWatched { on: false, .. })).await else { unreachable!() };
        assert_eq!(asked_off, ask);
        let reason = tokio::time::timeout(Duration::from_secs(20), ended.recv()).await.expect("no llegó a tiempo").unwrap();
        assert_eq!(reason, None);

        drop(view);
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Si el otro rechaza el pedido, el motivo le llega a quien mira por `on_end`.
    #[tokio::test]
    async fn si_rechaza_llega_el_motivo() {
        let base = std::env::temp_dir().join(format!("atic-kvm-pantalla-rechazo-{}", std::process::id()));
        let (pc, _pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        let (end_tx, mut ended) = mpsc::unbounded_channel::<Option<String>>();
        let view = pc
            .watch_screen(
                mac.id(),
                1280,
                None,
                Box::new(|_, _| {}),
                Box::new(|_| {}),
                Box::new(move |reason| {
                    let _ = end_tx.send(reason);
                }),
            )
            .expect("el otro está vinculado");
        let Event::ScreenAsked { ask, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenAsked { .. })).await else { unreachable!() };
        mac.answer_screen(ask, false);
        let reason = tokio::time::timeout(Duration::from_secs(20), ended.recv()).await.expect("no llegó a tiempo").unwrap();
        assert!(reason.as_deref().is_some_and(|r| r.contains("No aceptaron")), "{reason:?}");
        drop(view);
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Quien mira puede controlar si el que comparte le da permiso y un
    /// monitor: al aceptar la vista y poner ambos, el que mira recibe
    /// `ScreenControl{On}` (y el que comparte, `ScreenControlledBy{On}`);
    /// al quitar el permiso, `Off` otra vez. Sin vínculo capaz no hay envío.
    #[tokio::test]
    async fn quien_mira_puede_controlar_si_el_otro_le_da_permiso_y_area() {
        use crate::layout::Rect;
        use atic_sync::video::{ScreenInfo, ScreenRequest, ScreenSource, VideoControl, VideoFrame};

        let base = std::env::temp_dir().join(format!("atic-kvm-pantalla-control-{}", std::process::id()));
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        let (_frames_tx, frames_rx) = mpsc::channel(4);
        let frames = Mutex::new(Some(frames_rx));
        mac.set_screen_handler(Some(Arc::new(move |_request: ScreenRequest| -> std::result::Result<ScreenSource, String> {
            let (control, mut control_rx) = mpsc::unbounded_channel::<VideoControl>();
            tokio::spawn(async move {
                while control_rx.recv().await.is_some() {}
            });
            Ok(ScreenSource {
                frames: frames.lock().unwrap().take().expect("un solo pedido"),
                control,
                max_bitrate: 4_000_000,
                monitors: vec![ScreenInfo { index: 0, width: 1920, height: 1080, primary: true }],
                monitor: 0,
            })
        })));
        pc.connect(mac.id()).await.unwrap();
        assert!(pc.screen_control_capable(&mac.id()));
        // Un equipo sin vínculo no tiene la capacidad ni recibe entradas.
        let unknown = EndpointId::from_bytes(&{
            let mut bytes = [0x66u8; 32];
            bytes[0] = 0x58;
            bytes
        })
        .unwrap();
        assert!(!pc.screen_control_capable(&unknown));
        assert!(!pc.screen_input(&unknown, ScreenInput::PointerAt { x: 0.5, y: 0.5 }));

        let view = pc
            .watch_screen(
                mac.id(),
                1280,
                None,
                Box::new(|_, _| {}),
                Box::new(|_frame: VideoFrame| {}),
                Box::new(|_| {}),
            )
            .expect("el otro está vinculado");
        let Event::ScreenAsked { ask, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenAsked { .. })).await else { unreachable!() };
        mac.answer_screen(ask, true);
        next(&mut mac_rx, |e| matches!(e, Event::ScreenWatched { on: true, .. })).await;

        // Vista activa, pero sin permiso ni área todavía: no controla (sin
        // evento, porque nunca pasó de `Off`). Al dar ambos, el Mac avisa
        // `ScreenControlledBy{On}` y el PC, que mira, `ScreenControl{On}`.
        mac.set_screen_control(pc.id(), true);
        mac.set_screen_area(pc.id(), Some(Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 }));
        let Event::ScreenControlledBy { id, state, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenControlledBy { state: ControlState::On, .. })).await else { unreachable!() };
        assert_eq!((id, state), (pc.id(), ControlState::On));
        let Event::ScreenControl { id, state } = next(&mut pc_rx, |e| matches!(e, Event::ScreenControl { state: ControlState::On, .. })).await else { unreachable!() };
        assert_eq!((id, state), (mac.id(), ControlState::On));

        // Con el control en `On`, la entrada de quien mira sí va por el vínculo.
        assert!(pc.screen_input(&mac.id(), ScreenInput::PointerAt { x: 0.5, y: 0.5 }));
        assert!(pc.screen_input(&mac.id(), ScreenInput::Button { button: crate::proto::Button::Left, down: true }));
        assert!(pc.screen_input(&mac.id(), ScreenInput::Button { button: crate::proto::Button::Left, down: false }));

        // Al quitar el permiso vuelve a `Off` en los dos lados.
        mac.set_screen_control(pc.id(), false);
        let Event::ScreenControlledBy { id, state, .. } = next(&mut mac_rx, |e| matches!(e, Event::ScreenControlledBy { state: ControlState::Off, .. })).await else { unreachable!() };
        assert_eq!((id, state), (pc.id(), ControlState::Off));
        let Event::ScreenControl { id, state } = next(&mut pc_rx, |e| matches!(e, Event::ScreenControl { state: ControlState::Off, .. })).await else { unreachable!() };
        assert_eq!((id, state), (mac.id(), ControlState::Off));

        drop(view);
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    fn cross_at(link: u64, since: Instant, held: Option<Instant>) -> Cross {
        Cross { peer: EndpointId::from_bytes(&[1u8; 32]).unwrap(), link, since, held, side: Side::Right }
    }

    #[test]
    fn el_vigilante_juzga_si_el_cursor_en_el_otro_sigue_bien() {
        let t0 = Instant::now();
        let later = |s: u64| t0 + Duration::from_secs(s);
        // Todo en orden: la misma sesión, confirmando.
        assert_eq!(cross_lost(&cross_at(7, t0, Some(later(2))), Some((7, true)), later(4)), None);
        // La sesión se cortó o cambió.
        assert_eq!(cross_lost(&cross_at(7, t0, None), None, later(1)), Some("la sesión se cortó"));
        assert_eq!(cross_lost(&cross_at(7, t0, None), Some((8, true)), later(1)), Some("la sesión cambió"));
        // Sin confirmar desde que salió (o desde la última): pasados los 3 s, vuelve.
        assert_eq!(cross_lost(&cross_at(7, t0, None), Some((7, true)), later(2)), None);
        assert!(cross_lost(&cross_at(7, t0, None), Some((7, true)), later(4)).is_some());
        assert!(cross_lost(&cross_at(7, t0, Some(later(3))), Some((7, true)), later(5)).is_none());
        assert!(cross_lost(&cross_at(7, t0, Some(later(3))), Some((7, true)), later(7)).is_some());
        // Un equipo de una versión sin `Held` no confirma nunca: no se le exige.
        assert_eq!(cross_lost(&cross_at(7, t0, None), Some((7, false)), later(60)), None);
    }

    /// Tras un corte largo, QUIC dejó una sesión «conectada» sin ninguna ruta: nadie la
    /// cerraba, no se reabría y el envío en pausa se perdía.
    #[test]
    fn una_sesion_callada_se_da_por_muerta_sin_el_cursor_alla() {
        let t0 = Instant::now();
        let ask = |probe: &mut IdleProbe, heard| {
            for _ in 1..IDLE_PING_ROUNDS {
                assert_eq!(probe.round(heard), Probe::Wait);
            }
            probe.round(heard)
        };
        let mut probe = IdleProbe::default();
        // La primera pregunta nunca la da por muerta, aunque lo último que se oyó sea viejo.
        for _ in 0..IDLE_PING_MISSED {
            assert_eq!(ask(&mut probe, t0), Probe::Ask);
        }
        assert_eq!(ask(&mut probe, t0), Probe::Dead);
        // Si contesta a tiempo, la cuenta parte de cero.
        let mut probe = IdleProbe::default();
        for n in 0..10 {
            assert_eq!(ask(&mut probe, t0 + Duration::from_secs(n)), Probe::Ask);
        }
    }

    /// Los dos con el cursor cruzado de verdad: el otro confirma con `Held` y el vigilante no
    /// lo trae de vuelta (más de `PING_LOST` después). Si el vigilante fallara aquí, el mouse
    /// volvería solo a cada rato.
    #[tokio::test]
    async fn con_la_confirmacion_del_otro_el_cursor_se_queda_y_si_cambia_la_sesion_vuelve() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-vigilante-{}", std::process::id()));
        let (pc, mut pc_rx, mac, _mac_rx) = vinculados(&base).await;
        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        let grab = pc.shared.grab.get().unwrap().clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        for _ in 0..250 {
            if grab.drop_edge().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó");

        // Pasan más de 3 s con el otro confirmando: sigue allá.
        tokio::time::sleep(PING_LOST + Duration::from_millis(2500)).await;
        assert!(grab.is_remote(), "el vigilante trajo de vuelta un cursor que el otro sí controlaba");
        assert!(lock(&pc.shared.cross).as_ref().is_some_and(|c| c.held.is_some()), "el otro no confirmó");

        // Una sesión nueva con el otro: sea cual sea el orden en que se cierran las dos, el cursor vuelve.
        let session = pc.shared.node.connect(mac.id(), hello(&pc.shared, mac.id())).await.unwrap();
        tokio::spawn(run_session(pc.shared.clone(), mac.id(), session, true));
        for _ in 0..200 {
            if !grab.is_remote() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!grab.is_remote(), "el cursor quedó en el otro equipo");
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El lado que eligió cada uno, visto desde el otro, es el contrario.
    fn agree(pc: &Service, mac: &Service) -> (Side, Side) {
        let from_pc = pc.placement(&mac.id()).unwrap();
        let from_mac = mac.placement(&pc.id()).unwrap();
        assert_eq!(from_pc.side, from_mac.side.opposite(), "no quedaron de acuerdo");
        assert_eq!(from_pc.rev, from_mac.rev);
        (from_pc.side, from_mac.side)
    }

    /// Los dos eligieron lados que no calzan (los dos dicen que el otro está a
    /// su derecha) en el mismo momento: al conectarse gana el de id mayor y el
    /// otro lo adopta. Después, un cambio en uno llega al otro sin compartir.
    #[tokio::test]
    async fn los_lados_se_acuerdan_y_el_empate_lo_gana_el_id_mayor() {
        let base = std::env::temp_dir().join(format!("atic-kvm-lados-{}", std::process::id()));
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        let same = Placement { side: Side::Right, rev: 100 };
        pc.set_placements([(mac.id(), same)]);
        mac.set_placements([(pc.id(), same)]);
        let pc_wins = pc.id() > mac.id();

        pc.connect(mac.id()).await.unwrap();
        let loser = if pc_wins { &mut mac_rx } else { &mut pc_rx };
        let Event::PeerLayout { side, rev, .. } = next(loser, |e| matches!(e, Event::PeerLayout { .. })).await else { unreachable!() };
        assert_eq!((side, rev), (Side::Left, 100));
        let (from_pc, from_mac) = agree(&pc, &mac);
        if pc_wins {
            assert_eq!(from_pc, Side::Right);
        } else {
            assert_eq!(from_mac, Side::Right);
        }
        // Nadie empezó a compartir por elegir un lado.
        assert_eq!((pc.sharing(), mac.sharing()), (None, None));

        // Con la sesión arriba también en el Mac, el Mac pone al PC arriba: el PC queda abajo del Mac.
        for _ in 0..250 {
            if mac.connected().contains(&pc.id()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let chosen = mac.set_side(pc.id(), Side::Top);
        assert!(chosen.rev > 100);
        let Event::PeerLayout { id, side, rev } = next(&mut pc_rx, |e| matches!(e, Event::PeerLayout { .. })).await else { unreachable!() };
        assert_eq!((id, side, rev), (mac.id(), Side::Bottom, chosen.rev));
        assert_eq!(agree(&pc, &mac), (Side::Bottom, Side::Top));
        assert_eq!(pc.claim(&mac.id()), None);

        // Lo guardado más viejo que lo acordado no lo pisa.
        pc.set_placements([(mac.id(), same)]);
        assert_eq!(pc.placement(&mac.id()).unwrap().side, Side::Bottom);
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn gana_el_cambio_mas_nuevo_y_con_empate_el_id_mayor() {
        let low = EndpointId::from_bytes(&{
            let mut one = [0u8; 32];
            one[0] = 1;
            one
        })
        .unwrap();
        let high = EndpointId::from_bytes(&{
            let mut base = [0x66u8; 32];
            base[0] = 0x58;
            base
        })
        .unwrap();
        let (own, peer) = if low < high { (low, high) } else { (high, low) };
        let at = |side, rev| Placement { side, rev };
        // Sin nada aquí, lo del otro.
        assert!(theirs_wins(None, at(Side::Left, 0), own, peer));
        // Lo mismo no cambia nada.
        assert!(!theirs_wins(Some(at(Side::Left, 5)), at(Side::Left, 5), own, peer));
        // El más nuevo.
        assert!(theirs_wins(Some(at(Side::Left, 5)), at(Side::Top, 6), own, peer));
        assert!(!theirs_wins(Some(at(Side::Left, 6)), at(Side::Top, 5), own, peer));
        // Empate: el id mayor, y los dos lados llegan a lo mismo.
        assert!(theirs_wins(Some(at(Side::Left, 5)), at(Side::Top, 5), own, peer));
        assert!(!theirs_wins(Some(at(Side::Top, 5)), at(Side::Left, 5), peer, own));
    }

    #[test]
    fn la_sesion_que_queda_es_la_que_abrio_el_id_mayor() {
        let (a, b) = {
            let mut one = [0u8; 32];
            one[0] = 1;
            let mut base = [0x66u8; 32];
            base[0] = 0x58;
            let (x, y) = (EndpointId::from_bytes(&one).unwrap(), EndpointId::from_bytes(&base).unwrap());
            if x > y { (x, y) } else { (y, x) }
        };
        // `a` es el mayor: en `a` gana la que abrió (saliente); en `b`, la que recibió.
        assert!(replaces(true, false, a, b));
        assert!(!replaces(false, true, a, b));
        assert!(replaces(false, true, b, a));
        assert!(!replaces(true, false, b, a));
        // Dos abiertas por el mismo: la nueva.
        assert!(replaces(true, true, a, b) && replaces(false, false, b, a));
    }

    /// `share.json` de antes guardaba solo el lado.
    #[test]
    fn el_lado_guardado_antes_se_lee_con_rev_cero() {
        let old: Placement = serde_json::from_str(r#""top""#).unwrap();
        assert_eq!(old, Placement { side: Side::Top, rev: 0 });
        let new: Placement = serde_json::from_str(r#"{"side":"left","rev":42}"#).unwrap();
        assert_eq!(new, Placement { side: Side::Left, rev: 42 });
        assert_eq!(serde_json::to_string(&new).unwrap(), r#"{"side":"left","rev":42}"#);
    }

    /// Pantallas de alturas distintas (un PC y un Mac más bajo): la fracción
    /// del borde se reparte proporcional al lado de cada una. Salir a la mitad
    /// entra a la mitad, y los extremos caen exactos en los dos.
    #[test]
    fn el_cruce_mapea_bien_con_pantallas_de_alturas_distintas() {
        use crate::layout::{Rect, Screens};
        let pc = Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]);
        let mac = Screens(vec![Rect { x: 0., y: 0., w: 1512., h: 982. }]);
        // Arriba del todo y abajo del todo, en los dos, dan la fracción exacta.
        assert_eq!(pc.at_edge(Side::Right, 1919., 0.).unwrap(), 0.0);
        assert_eq!(pc.at_edge(Side::Right, 1919., 1079.).unwrap(), 1.0);
        assert_eq!(mac.at_edge(Side::Right, 1511., 0.).unwrap(), 0.0);
        assert_eq!(mac.at_edge(Side::Right, 1511., 981.).unwrap(), 1.0);
        // A la mitad del PC entra a la mitad del Mac, aunque midan distinto.
        let along = pc.at_edge(Side::Right, 1919., 540.).unwrap();
        let (_, y) = mac.entry(Side::Left, along).unwrap();
        let along_mac = mac.at_edge(Side::Left, 0., y).unwrap();
        assert!((along_mac - along).abs() < 0.01, "{along} vs {along_mac}");
        // Y volver cae unos píxeles adentro del borde izquierdo.
        let (x, _) = mac.inward(Side::Left, along, 2.0).unwrap();
        assert_eq!(x, 2.0);
    }

    /// Los `Move` seguidos se juntan sumando sus deltas; un `Key` corta la
    /// fusión y el `Move` pendiente se manda antes (no se reordena nada).
    #[test]
    fn los_move_seguidos_se_juntan_y_un_evento_los_corta() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        for m in [
            Msg::Move { dx: 1, dy: 2 },
            Msg::Move { dx: 3, dy: 4 },
            Msg::Key { hid: 0x04, down: true },
            Msg::Move { dx: 5, dy: 0 },
        ] {
            tx.send(m).unwrap();
        }
        drop(tx);
        let first = rx.try_recv().unwrap();
        let mut batch = Vec::new();
        coalesce(first, &mut rx, &mut batch);
        assert_eq!(
            batch,
            vec![
                Msg::Move { dx: 4, dy: 6 },
                Msg::Key { hid: 0x04, down: true },
                Msg::Move { dx: 5, dy: 0 },
            ]
        );
        assert!(rx.try_recv().is_err());

        // Un solo `Move` queda igual.
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(Msg::Move { dx: 7, dy: -1 }).unwrap();
        drop(tx);
        let first = rx.try_recv().unwrap();
        let mut batch = Vec::new();
        coalesce(first, &mut rx, &mut batch);
        assert_eq!(batch, vec![Msg::Move { dx: 7, dy: -1 }]);
    }

    /// La imagen copiada va por su propia corriente solo si es una imagen y el
    /// otro la entiende; así no bloquea el canal por el que van los `Move`.
    #[test]
    fn la_imagen_va_por_su_corriente_solo_si_el_otro_la_entiende() {
        assert!(clip_goes_by_stream(&Msg::ClipImage { png: "x".into() }, true));
        assert!(!clip_goes_by_stream(&Msg::ClipImage { png: "x".into() }, false));
        assert!(!clip_goes_by_stream(&Msg::ClipText { text: "x".into() }, true));
        assert!(!clip_goes_by_stream(&Msg::Move { dx: 1, dy: 0 }, true));
    }

    /// Copia en un equipo → `ClipMeta` + texto al otro → `ClipAck` de vuelta:
    /// el que copió marca la entrega en su historial. El texto se manda de
    /// verdad (el otro intenta escribir su portapapeles, que en un test puede
    /// no estar), pero el ack que se espera es el que se inyecta a mano, así
    /// la prueba no depende del portapapeles del sistema.
    #[tokio::test]
    async fn una_copia_llega_al_historial_y_el_ack_marca_la_entrega() {
        let base = std::env::temp_dir().join(format!("atic-kvm-clip2-{}", std::process::id()));
        let (pc, mut pc_rx, mac, _mac_rx) = vinculados(&base).await;
        pc.connect(mac.id()).await.unwrap();

        send_local_clip(&pc.shared, &Msg::ClipText { text: "hola clip2".into() });
        let history = pc.clip_history();
        assert_eq!(history.len(), 1, "{history:?}");
        let entry = &history[0];
        assert_eq!(entry.from, None);
        assert_eq!(entry.kind, ClipItemKind::Text);
        assert_eq!(entry.preview, "hola clip2");
        assert!(entry.can_recopy);
        let seq = entry.seq;

        // El `ClipAck` del Mac llega por su vínculo, como si ya hubiera pegado.
        let tx = lock(&mac.shared.links).get(&pc.id()).expect("el vínculo").tx.clone();
        tx.send(Msg::ClipAck { seq }).unwrap();
        let Event::ClipDelivered { seq: acked, id } = next(&mut pc_rx, |e| matches!(e, Event::ClipDelivered { .. })).await else { unreachable!() };
        assert_eq!((acked, id), (seq, mac.id()));
        // Y el historial completo avisa la entrega.
        let Event::ClipHistory { entries } = next(&mut pc_rx, |e| matches!(e, Event::ClipHistory { .. })).await else { unreachable!() };
        assert_eq!(entries[0].delivered_to, vec![mac.id()]);
        assert_eq!(pc.clip_history()[0].delivered_to, vec![mac.id()]);
        // Recopyar un número que no existe falla sin tocar nada.
        assert!(pc.recopy(seq + 999_999).is_err());

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El estado de control: `On` solo con vista, permiso, área y capacidad;
    /// `Paused` con uso local hace menos de 1,5 s (y reanuda pasado eso);
    /// cualquier cosa que falte es `Off`, incluso con uso local reciente.
    #[test]
    fn el_estado_de_control_segun_vista_permiso_area_capacidad_y_uso_local() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // Todo sí, sin uso local: controla.
        assert_eq!(control_state(true, true, true, true, None, t0), ControlState::On);
        // Uso local recién: en pausa, no apagado.
        assert_eq!(control_state(true, true, true, true, Some(t0), at(500)), ControlState::Paused);
        assert_eq!(control_state(true, true, true, true, Some(t0), at(1499)), ControlState::Paused);
        // Pasados los 1,5 s reanuda solo.
        assert_eq!(control_state(true, true, true, true, Some(t0), at(1500)), ControlState::On);
        assert_eq!(control_state(true, true, true, true, Some(t0), at(5000)), ControlState::On);
        // Falta algo: apagado, aunque haya uso local reciente.
        assert_eq!(control_state(false, true, true, true, None, t0), ControlState::Off, "sin vista");
        assert_eq!(control_state(true, false, true, true, None, t0), ControlState::Off, "sin permiso");
        assert_eq!(control_state(true, true, false, true, None, t0), ControlState::Off, "sin área");
        assert_eq!(control_state(true, true, true, false, None, t0), ControlState::Off, "sin capacidad");
        assert_eq!(control_state(false, true, true, true, Some(t0), t0), ControlState::Off, "sin vista manda Off, no Paused");
        assert_eq!(control_state(true, false, true, true, Some(t0), t0), ControlState::Off);
    }

    #[test]
    fn el_bloqueo_del_otro_devuelve_el_cursor_solo_a_los_2_s() {
        let t0 = Instant::now();
        assert!(!blocked_too_long(None, t0 + Duration::from_secs(60)));
        assert!(!blocked_too_long(Some(t0), t0 + Duration::from_millis(1900)), "antes de 2 s no vuelve");
        assert!(blocked_too_long(Some(t0), t0 + Duration::from_millis(2100)), "pasados 2 s sí vuelve");
    }

    #[test]
    fn el_motivo_del_yield_se_mapea_a_motivo_de_vuelta() {
        assert_eq!(returned_reason(YieldReason::LocalUse), ReturnReason::LocalUse);
        assert_eq!(returned_reason(YieldReason::Busy), ReturnReason::Busy);
        assert_eq!(returned_reason(YieldReason::Blocked), ReturnReason::Blocked);
        assert_eq!(returned_reason(YieldReason::Other), ReturnReason::LocalUse);
    }

    /// C10: mientras otro equipo controla este, su cursor no cruza hacia
    /// afuera (lo inyectado no lo mueve el dueño, y el borde no lo atendería
    /// dos veces). Sin control ajeno, cruza como siempre.
    #[tokio::test]
    async fn un_equipo_controlado_no_cruza_su_cursor() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-c10-{}", std::process::id()));
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let (grab_tx, _grab_rx) = mpsc::unbounded_channel();
        let grab = Arc::new(Grab::new(Some(Side::Right), Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]), grab_tx));
        assert!(pc.shared.grab.set(grab.clone()).is_ok());
        *lock(&pc.shared.share) = Some(Share { peer: mac.id(), side: Side::Right });
        pc.connect(mac.id()).await.unwrap();

        pc.shared.controlled_by_peer.store(true, Ordering::Relaxed);
        update_connected(&pc.shared);
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Pass, "controlado no debe cruzar su cursor");
        assert!(!grab.is_remote());

        pc.shared.controlled_by_peer.store(false, Ordering::Relaxed);
        update_connected(&pc.shared);
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert!(grab.is_remote());
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Punta a punta del caso que motivó todo esto: el PC comparte, su cursor
    /// pasa al Mac, y el dueño del Mac toca su mouse. El Mac cede al tiro
    /// (`Yield`): el cursor vuelve al PC con motivo de uso local, y el Mac
    /// avisa que recuperó su equipo.
    #[tokio::test]
    async fn el_uso_local_del_dueno_del_otro_equipo_devuelve_el_cursor() {
        use crate::layout::{Rect, Screens};
        use crate::proto::Button;
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-uso-local-{}", std::process::id()));
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        let grab = pc.shared.grab.get().expect("el gancho del PC").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        for _ in 0..250 {
            if grab.drop_edge().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó");
        next(&mut mac_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;

        // El Mac, aunque no comparte, instaló su gancho para vigilar; el
        // dueño aprieta un botón de su mouse físico.
        let mac_grab = mac.shared.grab.get().expect("el gancho del Mac debió instalarse al quedar controlado").clone();
        assert_eq!(mac_grab.on_button(Button::Left, true), Verdict::Pass);
        mac_grab.on_button(Button::Left, false);

        // El Mac deja de estar controlado y avisa la recuperación.
        next(&mut mac_rx, |e| matches!(e, Event::Controlled { on: false, .. })).await;
        next(&mut mac_rx, |e| matches!(e, Event::Reclaimed { .. })).await;
        // El PC recibe el `Yield`: su cursor vuelve con motivo de uso local.
        let Event::Returned { id, reason, .. } = next(&mut pc_rx, |e| matches!(e, Event::Returned { .. })).await else { unreachable!() };
        assert_eq!((id, reason), (mac.id(), ReturnReason::LocalUse));
        for _ in 0..200 {
            if !grab.is_remote() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!grab.is_remote(), "el cursor del PC no volvió");
        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El cursor del PC se acerca a su borde derecho: el Mac recibe el aviso
    /// con su lado (izquierdo) y la cercanía; al alejarse llega un `near` 0,
    /// y al cruzar el `Enter` apaga el aviso aunque el PC no mande ese cero.
    /// De paso, con la sesión arriba hay calidad de enlace que leer.
    #[tokio::test]
    async fn la_cercania_al_borde_llega_al_otro_y_al_cruzar_se_apaga() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-approach-{}", std::process::id()));
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        // Sin vínculo todavía no hay calidad que mostrar.
        assert_eq!(pc.link_quality(&mac.id()), None);

        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        let quality = pc.link_quality(&mac.id()).expect("con la sesión arriba hay calidad");
        assert!(quality.route.is_some(), "{quality:?}");
        assert!(quality.rtt_ms.is_some(), "{quality:?}");

        let grab = pc.shared.grab.get().expect("el gancho del PC").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        for _ in 0..250 {
            if grab.drop_edge().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Si el vínculo no anunció la capacidad (un equipo viejo), el aviso no
        // cruza: el cursor se acerca y se aleja, y al Mac no le llega nada.
        lock(&pc.shared.links).get_mut(&mac.id()).expect("el vínculo").approach = false;
        assert_eq!(grab.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        assert_eq!(grab.on_move(1000., 540., -5., 0., true), Verdict::Pass);
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(event) = mac_rx.try_recv() {
            assert!(!matches!(event, Event::Approach { .. }), "sin la capacidad no debe llegar: {event:?}");
        }
        lock(&pc.shared.links).get_mut(&mac.id()).expect("el vínculo").approach = true;

        // A 69 px del borde: el Mac se entera por su lado izquierdo.
        assert_eq!(grab.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        let Event::Approach { id, side, along, near } = next(&mut mac_rx, |e| matches!(e, Event::Approach { .. })).await else { unreachable!() };
        assert_eq!(id, pc.id());
        assert_eq!(side, Side::Left);
        assert!((along - 540.0 / 1079.0).abs() < 1e-9, "{along}");
        assert!(near > 0.1 && near < 0.2, "{near}");

        // Al alejarse, el aviso se apaga una vez.
        assert_eq!(grab.on_move(1000., 540., -5., 0., true), Verdict::Pass);
        let Event::Approach { near, .. } = next(&mut mac_rx, |e| matches!(e, Event::Approach { near: 0.0, .. })).await else { unreachable!() };
        assert_eq!(near, 0.0);

        // Acercarse de nuevo y cruzar: el `Enter` apaga el aviso que estaba encendido.
        assert_eq!(grab.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        let Event::Approach { near, .. } = next(&mut mac_rx, |e| matches!(e, Event::Approach { near, .. } if *near > 0.0)).await else { unreachable!() };
        assert!(near > 0.0);
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó");
        let Event::Approach { id, side, near, .. } = next(&mut mac_rx, |e| matches!(e, Event::Approach { near: 0.0, .. })).await else { unreachable!() };
        assert_eq!((id, side, near), (pc.id(), Side::Left, 0.0));
        next(&mut mac_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Vincula `a` con `b` (b abre el vínculo), como hace `vinculados`.
    async fn vincular(a: &Service, b: &Service, mut b_rx: Rx) -> Rx {
        b.open_pairing(Duration::from_secs(60));
        let (code_tx, code_rx) = tokio::sync::oneshot::channel::<String>();
        let shown = tokio::spawn(async move {
            let Event::PairCode { code, .. } = next(&mut b_rx, |e| matches!(e, Event::PairCode { .. })).await else { unreachable!() };
            code_tx.send(code).unwrap();
            next(&mut b_rx, |e| matches!(e, Event::Paired { .. })).await;
            b_rx
        });
        a.pair(b.id(), async move { Ok(code_rx.await?) }).await.unwrap();
        shown.await.unwrap()
    }

    fn conocer(a: &Service, b: &Service) {
        a.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([b.node().endpoint.addr()]));
        b.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([a.node().endpoint.addr()]));
    }

    /// Manda un `Exit` crudo desde `desde` hacia `hacia`, como haría su
    /// `Target` al empujar el borde (eso ya se prueba en `target.rs`): aquí se
    /// prueba lo que hace el controlador con ese aviso.
    fn mandar_exit(desde: &Service, hacia: &EndpointId, side: Side, along: f64) {
        let tx = lock(&desde.shared.links).get(hacia).expect("el vínculo debe estar arriba").tx.clone();
        tx.send(Msg::Exit { side, along }).unwrap();
    }

    /// Cadena A–B–C: A comparte con B y con C; el cursor cruza a B, B avisa
    /// `Exit` hacia C y el cursor termina en C (B recibe `Leave`, C recibe
    /// `Enter`); desde C vuelve a B y de B a A. Y con «Volver» desde C vuelve
    /// directo al equipo físico, no a un intermedio.
    #[tokio::test]
    async fn la_cadena_a_b_c_pasa_el_cursor_y_vuelve_al_equipo_fisico() {
        use crate::layout::{DeviceRect, Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-cadena-{}", std::process::id()));
        let (a_tx, mut a_rx) = mpsc::unbounded_channel();
        let (b_tx, b_rx) = mpsc::unbounded_channel();
        let (c_tx, c_rx) = mpsc::unbounded_channel();
        let a = Service::start(&base.join("a"), "A".into(), a_tx).await.unwrap();
        let b = Service::start(&base.join("b"), "B".into(), b_tx).await.unwrap();
        let c = Service::start(&base.join("c"), "C".into(), c_tx).await.unwrap();
        conocer(&a, &b);
        conocer(&a, &c);
        let mut b_rx = vincular(&a, &b, b_rx).await;
        let mut c_rx = vincular(&a, &c, c_rx).await;

        let dev = |id: &EndpointId, x: f64, y: f64| DeviceRect { id: id.to_string(), x, y, w: 100., h: 100., rot: 0 };
        a.set_layout3(Layout3 {
            rev: 0,
            devices: vec![dev(&a.id(), 0., 0.), dev(&b.id(), 100., 0.), dev(&c.id(), 200., 0.)],
        });
        a.set_share(b.id(), true).unwrap();
        a.set_share(c.id(), true).unwrap();
        assert_eq!(a.shares(), vec![b.id(), c.id()]);
        assert_eq!(a.sharing().map(|s| s.peer), Some(b.id()), "el primero sigue siendo el de `sharing()`");

        for _ in 0..250 {
            if a.connected().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(a.connected().len(), 2, "deben estar arriba los dos vínculos");

        let grab = a.shared.grab.get().expect("el gancho de A").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        for _ in 0..250 {
            if grab.drop_edge().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // A → B por el borde derecho de A.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó a B");
        assert_eq!(grab.remote_peer(), Some(b.id()));
        next(&mut b_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;

        // B → C: B avisa `Exit` por su lado derecho y A pasa el cursor a C.
        mandar_exit(&b, &a.id(), Side::Right, 0.5);
        next(&mut b_rx, |e| matches!(e, Event::Controlled { on: false, .. })).await;
        next(&mut c_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        assert!(grab.is_remote(), "el cursor debe seguir afuera, en C");
        assert_eq!(grab.remote_peer(), Some(c.id()));
        assert_eq!(lock(&a.shared.cross).as_ref().map(|x| x.peer), Some(c.id()));

        // C → B: C avisa `Exit` por su lado izquierdo y el cursor entra a B.
        mandar_exit(&c, &a.id(), Side::Left, 0.5);
        next(&mut c_rx, |e| matches!(e, Event::Controlled { on: false, .. })).await;
        next(&mut b_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        assert_eq!(grab.remote_peer(), Some(b.id()));

        // B → A: el cursor vuelve al equipo físico.
        mandar_exit(&b, &a.id(), Side::Left, 0.5);
        next(&mut a_rx, |e| matches!(e, Event::Home)).await;
        assert!(!grab.is_remote());

        // Otra vez hasta C, y «Volver» desde ahí: directo a A, no a B.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        next(&mut b_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        mandar_exit(&b, &a.id(), Side::Right, 0.5);
        next(&mut c_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        assert_eq!(grab.remote_peer(), Some(c.id()));
        a.come_back();
        next(&mut a_rx, |e| matches!(e, Event::Home)).await;
        let Event::Returned { id, reason, .. } = next(&mut a_rx, |e| matches!(e, Event::Returned { .. })).await else { unreachable!() };
        assert_eq!((id, reason), (c.id(), ReturnReason::Button));
        next(&mut c_rx, |e| matches!(e, Event::Controlled { on: false, .. })).await;
        assert!(!grab.is_remote());

        a.stop();
        b.stop();
        c.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Empate de `rev` entre dos documentos: gana el del id mayor, los dos
    /// lados quedan con esas posiciones, cada uno conserva su equipo extra y
    /// el documento deja de cambiar (sin bucle de reenvío).
    #[tokio::test]
    async fn el_empate_de_rev_lo_gana_el_id_mayor_y_se_conserva_lo_propio() {
        use crate::layout::DeviceRect;

        let base = std::env::temp_dir().join(format!("atic-kvm-empate-{}", std::process::id()));
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let dev = |id: &EndpointId, x: f64, y: f64| DeviceRect { id: id.to_string(), x, y, w: 100., h: 100., rot: 0 };
        let extra = |id: &str, y: f64| DeviceRect { id: id.into(), x: 0., y, w: 10., h: 10., rot: 0 };
        let doc_pc = Layout3 { rev: 50, devices: vec![dev(&pc.id(), 0., 0.), dev(&mac.id(), 100., 0.), extra("extra-pc", 500.)] };
        let doc_mac = Layout3 { rev: 50, devices: vec![dev(&mac.id(), 0., 0.), dev(&pc.id(), -100., 0.), extra("extra-mac", 600.)] };
        pc.set_layout3(doc_pc.clone());
        mac.set_layout3(doc_mac.clone());

        let (winner_doc, loser_extra) = if pc.id() > mac.id() { (doc_pc, "extra-mac") } else { (doc_mac, "extra-pc") };
        let pos = |doc: &Layout3, id: &EndpointId| doc.devices.iter().find(|d| d.id == id.to_string()).map(|d| (d.x, d.y));
        pc.connect(mac.id()).await.unwrap();

        for _ in 0..250 {
            let (a, b) = (pc.layout3(), mac.layout3());
            if pos(&a, &pc.id()) == pos(&winner_doc, &pc.id()) && pos(&a, &mac.id()) == pos(&winner_doc, &mac.id()) && pos(&b, &pc.id()) == pos(&winner_doc, &pc.id()) && pos(&b, &mac.id()) == pos(&winner_doc, &mac.id()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (a, b) = (pc.layout3(), mac.layout3());
        assert_eq!(pos(&a, &pc.id()), pos(&winner_doc, &pc.id()), "el PC quedó con lo del ganador: {a:?}");
        assert_eq!(pos(&b, &mac.id()), pos(&winner_doc, &mac.id()), "el Mac quedó con lo del ganador: {b:?}");
        assert_eq!((a.rev, b.rev), (50, 50));
        // Lo propio se conserva en el perdedor; el ganador no gana lo del otro.
        let (ganador, perdedor) = if pc.id() > mac.id() { (&a, &b) } else { (&b, &a) };
        assert!(perdedor.devices.iter().any(|d| d.id == loser_extra), "el perdedor conserva su equipo: {perdedor:?}");
        assert!(!ganador.devices.iter().any(|d| d.id == loser_extra), "el ganador no adopta el equipo del perdedor: {ganador:?}");

        // Sin bucle: pasado un rato, los documentos no cambian más.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pc.layout3(), a);
        assert_eq!(mac.layout3(), b);

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Con un equipo viejo (sin `layout3` en el vínculo), el cursor cruza y
    /// vuelve con `Back` como hoy.
    #[tokio::test]
    async fn con_un_equipo_viejo_el_cursor_vuelve_con_back_como_hoy() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-viejo-{}", std::process::id()));
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        pc.share(Some(Share { peer: mac.id(), side: Side::Right })).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Connected { .. })).await;
        // Se simula el viejo en las dos puntas: nadie anuncia `layout3` aquí.
        lock(&pc.shared.links).get_mut(&mac.id()).expect("el vínculo").layout3 = false;
        lock(&mac.shared.links).get_mut(&pc.id()).expect("el vínculo").layout3 = false;

        let grab = pc.shared.grab.get().expect("el gancho del PC").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        for _ in 0..250 {
            if grab.drop_edge().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó");
        next(&mut mac_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;

        // El viejo devuelve con `Back`, como siempre.
        let tx = lock(&mac.shared.links).get(&pc.id()).expect("el vínculo").tx.clone();
        tx.send(Msg::Back { along: 0.5 }).unwrap();
        next(&mut pc_rx, |e| matches!(e, Event::Home)).await;
        assert!(!grab.is_remote());

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    // -----------------------------------------------------------------------
    // Equipos virtuales (solo locales): un rectángulo más en el lienzo al que
    // el cursor sale como a un equipo, pero sin vínculo ni documento.
    // -----------------------------------------------------------------------

    type SinkLog = Arc<Mutex<Vec<VirtualInput>>>;

    fn sink_log() -> (SinkLog, Arc<dyn Fn(VirtualInput) + Send + Sync>) {
        let log: SinkLog = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        (log, Arc::new(move |input| seen.lock().unwrap().push(input)))
    }

    async fn esperar_sink(log: &SinkLog, what: impl Fn(&[VirtualInput]) -> bool) -> Vec<VirtualInput> {
        for _ in 0..400 {
            let seen = log.lock().unwrap().clone();
            if what(&seen) {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no llegó lo esperado al sink: {:?}", log.lock().unwrap());
    }

    fn leaves(seen: &[VirtualInput]) -> usize {
        seen.iter().filter(|input| matches!(input, VirtualInput::Leave)).count()
    }

    fn indice(seen: &[VirtualInput], what: impl Fn(&VirtualInput) -> bool) -> Option<usize> {
        seen.iter().position(what)
    }

    /// Un servicio solo, con el documento de este equipo (1920×1080 en el
    /// origen) y un virtual puesto a la derecha o a la izquierda según el
    /// rectángulo dado. El gancho es el real del servicio (con la bomba): a
    /// `Grab` se lo alimenta a mano, sin mouse ni captura reales.
    async fn servicio_con_virtual(suffix: &str, rect: (f64, f64, f64, f64), size: (f64, f64)) -> (Service, Rx, EndpointId, SinkLog, Arc<Grab>) {
        use crate::layout::{Rect, Screens};
        let base = std::env::temp_dir().join(format!("atic-kvm-virtual-{suffix}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (tx, rx) = mpsc::unbounded_channel();
        let svc = Service::start(&base.join("svc"), "Anfitrión".into(), tx).await.unwrap();
        svc.set_layout3(Layout3 { rev: 0, devices: vec![DeviceRect { id: svc.id().to_string(), x: 0., y: 0., w: 1920., h: 1080., rot: 0 }] });
        let vid = iroh::SecretKey::generate().public();
        let (log, sink) = sink_log();
        svc.set_virtual(
            vid,
            Some(VirtualDevice { name: "Celular".into(), rect: DeviceRect { id: vid.to_string(), x: rect.0, y: rect.1, w: rect.2, h: rect.3, rot: 0 }, size }),
            Some(sink),
        )
        .unwrap();
        let grab = svc.shared.grab.get().expect("el gancho del servicio").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        (svc, rx, vid, log, grab)
    }

    #[test]
    fn el_factor_escala_con_el_lado_corto_y_se_acota() {
        assert!((virtual_factor((1080., 2400.)) - 2.16).abs() < 1e-9);
        assert!((virtual_factor((1440., 900.)) - 1.8).abs() < 1e-9);
        assert_eq!(virtual_factor((100., 100.)), 0.5);
        assert_eq!(virtual_factor((10000., 9000.)), 4.0);
    }

    /// Cruce por el solape y no fuera de él, posición/factor, pegado a los
    /// otros bordes y vuelta por el borde de entrada a la altura que
    /// corresponde, con rectángulos de distinto tamaño.
    #[tokio::test]
    async fn un_virtual_cruza_por_el_solape_se_mueve_y_vuelve_por_el_borde() {
        use crate::source::Verdict;

        // Virtual a la derecha, corrido hacia abajo: el solape con este
        // equipo es la franja 0,25..0,75 de este lado.
        let (svc, mut rx, vid, log, grab) = servicio_con_virtual("cruce", (1920., 270., 540., 540.), (1080., 2400.)).await;
        assert_eq!(svc.virtuals().len(), 1);
        assert_eq!(svc.virtuals()[0].0, vid);

        // Fuera del solape (arriba): no cruza.
        assert_eq!(grab.on_move(1919., 100., 5., 0., true), Verdict::Pass);
        assert!(!grab.is_remote());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(log.lock().unwrap().is_empty(), "fuera del solape no llegó nada: {:?}", log.lock().unwrap());

        // Dentro del solape: cruza y entra a la mitad de su pantalla.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "el cursor no cruzó al virtual");
        assert_eq!(grab.remote_peer(), Some(vid));
        let seen = esperar_sink(&log, |v| matches!(v.first(), Some(VirtualInput::Enter { .. }))).await;
        let Some(VirtualInput::Enter { x, y }) = seen.first() else { unreachable!() };
        assert!((*x - 0.0).abs() < 0.01 && (*y - 0.5).abs() < 0.01, "Enter({x}, {y})");
        let Event::Away { id, name } = next(&mut rx, |e| matches!(e, Event::Away { .. })).await else { unreachable!() };
        assert_eq!((id, name.as_str()), (vid, "Celular"));
        let Event::Crossed { arrival, side, along } = next(&mut rx, |e| matches!(e, Event::Crossed { arrival: false, .. })).await else { unreachable!() };
        assert_eq!((arrival, side), (false, Side::Right));
        assert!((along - 0.5).abs() < 0.01, "{along}");

        // Un movimiento de 10 del anfitrión: factor 2,16 → 21,6 px de 1080.
        assert_eq!(grab.on_move(1919., 540., 10., 0., true), Verdict::Swallow);
        let seen = esperar_sink(&log, |v| v.iter().any(|i| matches!(i, VirtualInput::PointerTo { x, .. } if *x > 0.015))).await;
        let Some(VirtualInput::PointerTo { x, y }) = seen.iter().find(|i| matches!(i, VirtualInput::PointerTo { .. })) else { unreachable!() };
        assert!((*x - 0.02).abs() < 0.005 && (*y - 0.5).abs() < 0.01, "PointerTo({x}, {y})");

        // Empujar más allá de otros bordes: se queda pegado, sin volver.
        assert_eq!(grab.on_move(1919., 540., 1000., 1000., true), Verdict::Swallow);
        let seen = esperar_sink(&log, |v| v.iter().any(|i| matches!(i, VirtualInput::PointerTo { x, y } if *x > 0.99 && *y > 0.99))).await;
        let _ = seen;
        assert!(grab.is_remote(), "pegado a la esquina no debió volver");
        assert_eq!(leaves(&log.lock().unwrap()), 0);

        // De vuelta hacia adentro y después empujando por el borde de
        // entrada (izquierdo del virtual), dentro del solape: vuelve a este
        // equipo a la altura que corresponde (0,525 de este lado).
        assert_eq!(grab.on_move(1919., 540., -10., -500., true), Verdict::Swallow);
        esperar_sink(&log, |v| v.iter().any(|i| matches!(i, VirtualInput::PointerTo { x, y } if *x < 0.99 && *y > 0.54 && *y < 0.56))).await;
        assert_eq!(grab.on_move(1919., 540., -1000., 0., true), Verdict::Swallow);
        let seen = esperar_sink(&log, |v| leaves(v) == 1).await;
        assert!(!grab.is_remote(), "empujando por el borde de entrada debió volver");
        let leave_at = indice(&seen, |i| matches!(i, VirtualInput::Leave)).unwrap();
        assert!(matches!(seen[leave_at - 1], VirtualInput::PointerTo { x, .. } if x == 0.0), "antes del Leave va la posición en el borde: {seen:?}");
        let Event::Crossed { arrival, side, along } = next(&mut rx, |e| matches!(e, Event::Crossed { arrival: true, .. })).await else { unreachable!() };
        assert_eq!((arrival, side), (true, Side::Right));
        assert!((along - 0.525).abs() < 0.01, "volvió a {along}, se esperaba ~0,525");
        next(&mut rx, |e| matches!(e, Event::Home)).await;

        svc.stop();
    }

    /// Los movimientos rápidos se juntan en un solo `PointerTo`, pero lo
    /// pendiente va siempre antes que un botón; y con un botón apretado el
    /// cursor no vuelve por el borde (un arrastre no se parte).
    #[tokio::test]
    async fn los_movimientos_se_juntan_antes_de_un_boton_y_apretado_no_vuelve() {
        use crate::proto::Button as Btn;
        use crate::source::Verdict;

        let (svc, _rx, _vid, log, grab) = servicio_con_virtual("junta", (1920., 0., 540., 1080.), (1000., 1000.)).await;
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        esperar_sink(&log, |v| matches!(v.first(), Some(VirtualInput::Enter { .. }))).await;

        // Ráfaga de 5 movimientos: un solo `PointerTo` con la última posición
        // (factor 2: 5×5×2 = 50 px de 1000).
        for _ in 0..5 {
            assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        let seen = log.lock().unwrap().clone();
        let pointers: Vec<_> = seen.iter().filter(|i| matches!(i, VirtualInput::PointerTo { .. })).collect();
        assert_eq!(pointers.len(), 1, "la ráfaga debió juntarse en uno: {seen:?}");
        let Some(VirtualInput::PointerTo { x, .. }) = Some(*pointers[0]) else { unreachable!() };
        assert!((x - 0.05).abs() < 0.005, "{x}");

        // Un movimiento y enseguida el botón: la posición va antes que él.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert_eq!(grab.on_button(Btn::Left, true), Verdict::Swallow);
        let seen = esperar_sink(&log, |v| v.iter().any(|i| matches!(i, VirtualInput::Button { down: true, .. }))).await;
        let button_at = indice(&seen, |i| matches!(i, VirtualInput::Button { button: Btn::Left, down: true })).unwrap();
        assert!(
            matches!(seen[button_at - 1], VirtualInput::PointerTo { x, .. } if (x - 0.06).abs() < 0.005),
            "antes del botón va la posición pendiente: {seen:?}"
        );

        // Con el botón apretado, empujar por el borde de entrada no vuelve.
        assert_eq!(grab.on_move(1919., 540., -100., 0., true), Verdict::Swallow);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(grab.is_remote(), "arrastrando no debió volver");
        assert_eq!(leaves(&log.lock().unwrap()), 0);

        // Al soltar y volver a empujar, sí vuelve, con un solo `Leave`.
        assert_eq!(grab.on_button(Btn::Left, false), Verdict::Swallow);
        assert_eq!(grab.on_move(1919., 540., -100., 0., true), Verdict::Swallow);
        let seen = esperar_sink(&log, |v| leaves(v) == 1).await;
        assert!(!grab.is_remote());
        assert!(indice(&seen, |i| matches!(i, VirtualInput::Button { button: Btn::Left, down: false })).unwrap() < indice(&seen, |i| matches!(i, VirtualInput::Leave)).unwrap());

        svc.stop();
    }

    /// Cada forma de volver sin borde (virtual_left, «Volver», atajo,
    /// sacudida, gancho perdido) suelta lo apretado y manda un solo `Leave`,
    /// con `Home` y `Returned` con el nombre del virtual y su motivo.
    #[tokio::test]
    async fn cada_vuelta_del_virtual_suelta_todo_y_manda_un_solo_leave() {
        use crate::keys;
        use crate::proto::Button as Btn;
        use crate::source::Verdict;

        #[allow(clippy::type_complexity)]
        let formas: Vec<(&str, ReturnReason, Box<dyn Fn(&Service, EndpointId, &Grab)>)> = vec![
            ("virtual_left", ReturnReason::LocalUse, Box::new(|svc: &Service, vid, _| svc.virtual_left(vid, ReturnReason::LocalUse))),
            ("volver", ReturnReason::Button, Box::new(|svc: &Service, _, _| svc.come_back())),
            (
                "atajo",
                ReturnReason::Shortcut,
                Box::new(|_: &Service, _, grab: &Grab| {
                    grab.on_key(keys::LEFT_CTRL, true);
                    grab.on_key(keys::LEFT_ALT, true);
                    grab.on_key(keys::ESCAPE, true);
                }),
            ),
            (
                "sacudida",
                ReturnReason::Shake,
                Box::new(|_: &Service, _, grab: &Grab| {
                    for dx in [40.0, -40.0, 40.0, -40.0] {
                        grab.on_move(1919., 540., dx, 0., true);
                    }
                }),
            ),
            ("gancho", ReturnReason::ConnectionLost, Box::new(|_: &Service, _, grab: &Grab| grab.recall())),
        ];

        for (i, (nombre, motivo, volver)) in formas.iter().enumerate() {
            let (svc, mut rx, vid, log, grab) = servicio_con_virtual(&format!("vuelta-{i}-{nombre}"), (1920., 0., 540., 1080.), (1000., 1000.)).await;
            assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "{nombre}: no cruzó");
            esperar_sink(&log, |v| matches!(v.first(), Some(VirtualInput::Enter { .. }))).await;
            // Botón y tecla apretados allá, y un movimiento pendiente.
            grab.on_button(Btn::Left, true);
            grab.on_key(0x04, true);
            grab.on_move(1919., 540., 5., 0., true);

            volver(&svc, vid, &grab);

            let seen = esperar_sink(&log, |v| leaves(v) == 1).await;
            let leave_at = indice(&seen, |i| matches!(i, VirtualInput::Leave)).unwrap();
            for (etiqueta, soltado) in [
                ("botón", VirtualInput::Button { button: Btn::Left, down: false }),
                ("tecla", VirtualInput::Key { hid: 0x04, down: false }),
            ] {
                let at = indice(&seen, |input| *input == soltado).unwrap_or_else(|| panic!("{nombre}: no se soltó el {etiqueta}: {seen:?}"));
                assert!(at < leave_at, "{nombre}: el {etiqueta} se suelta antes del Leave: {seen:?}");
            }
            assert!(!grab.is_remote(), "{nombre}");
            next(&mut rx, |e| matches!(e, Event::Home)).await;
            let Event::Returned { id, name, reason } = next(&mut rx, |e| matches!(e, Event::Returned { .. })).await else { unreachable!() };
            assert_eq!((id, name.as_str(), reason), (vid, "Celular", *motivo), "{nombre}");

            // Una segunda vuelta no repite el `Leave`.
            svc.virtual_left(vid, ReturnReason::LocalUse);
            svc.come_back();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(leaves(&log.lock().unwrap()), 1, "{nombre}: el Leave se repitió");

            svc.stop();
        }
    }

    /// Quitar el virtual con el cursor allá: vuelve, con suelta y un solo
    /// `Leave`, y las salidas se recalculan (ya no cruza por ahí).
    #[tokio::test]
    async fn quitar_el_virtual_con_el_cursor_alla_lo_devuelve() {
        use crate::proto::Button as Btn;
        use crate::source::Verdict;

        let (svc, mut rx, vid, log, grab) = servicio_con_virtual("quitar", (1920., 0., 540., 1080.), (1000., 1000.)).await;
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        esperar_sink(&log, |v| matches!(v.first(), Some(VirtualInput::Enter { .. }))).await;
        grab.on_button(Btn::Right, true);
        grab.on_move(1919., 540., 5., 0., true);

        svc.set_virtual(vid, None, None).unwrap();

        let seen = esperar_sink(&log, |v| leaves(v) == 1).await;
        assert!(indice(&seen, |i| matches!(i, VirtualInput::Button { button: Btn::Right, down: false })).unwrap() < indice(&seen, |i| matches!(i, VirtualInput::Leave)).unwrap(), "{seen:?}");
        assert!(!grab.is_remote(), "el cursor quedó allá");
        next(&mut rx, |e| matches!(e, Event::Home)).await;
        assert!(svc.virtuals().is_empty(), "el virtual siguió puesto tras el Home");
        let Event::Returned { id, name, reason } = next(&mut rx, |e| matches!(e, Event::Returned { .. })).await else { unreachable!() };
        assert_eq!((id, name.as_str(), reason), (vid, "Celular", ReturnReason::ConnectionLost));

        // Las salidas se recalculan: el borde ya no cruza a ninguna parte.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Pass);

        svc.stop();
    }

    /// El virtual no entra al documento ni al saludo que ve otro equipo, y un
    /// id que ya está en el documento o es un equipo vinculado se rechaza.
    #[tokio::test]
    async fn el_virtual_queda_fuera_del_documento_y_del_saludo() {
        let base = std::env::temp_dir().join(format!("atic-kvm-virtual-doc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let extra = iroh::SecretKey::generate().public();
        let dev = |id: &EndpointId, x: f64, y: f64, w: f64, h: f64| DeviceRect { id: id.to_string(), x, y, w, h, rot: 0 };
        pc.set_layout3(Layout3 {
            rev: 0,
            devices: vec![dev(&pc.id(), 0., 0., 1920., 1080.), dev(&mac.id(), 1920., 0., 1920., 1080.), dev(&extra, 0., 1080., 1920., 540.)],
        });

        let vid = iroh::SecretKey::generate().public();
        let virtual_de = |id: &EndpointId| {
            Some(VirtualDevice { name: "Celular".into(), rect: dev(id, 0., 1620., 1920., 540.), size: (1080., 2400.) })
        };
        // Un id del documento y uno de un equipo kvm vinculado: error.
        assert!(pc.set_virtual(extra, virtual_de(&extra), None).is_err(), "id del documento aceptado");
        assert!(pc.set_virtual(mac.id(), virtual_de(&mac.id()), None).is_err(), "equipo vinculado aceptado");
        assert!(pc.set_virtual(pc.id(), virtual_de(&pc.id()), None).is_err(), "este mismo equipo aceptado");

        let (log, sink) = sink_log();
        pc.set_virtual(vid, virtual_de(&vid), Some(sink)).unwrap();
        assert_eq!(pc.virtuals().len(), 1);
        assert!(!pc.layout3().devices.iter().any(|d| d.id == vid.to_string()), "el virtual entró al documento de aquí");
        let _ = log;

        // Al conectarse, el Mac ve el documento (con el equipo extra) sin el virtual.
        pc.connect(mac.id()).await.unwrap();
        for _ in 0..250 {
            if mac.layout3().devices.iter().any(|d| d.id == extra.to_string()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let doc_mac = mac.layout3();
        assert!(doc_mac.devices.iter().any(|d| d.id == extra.to_string()), "el documento sin el extra llegó: {doc_mac:?}");
        assert!(!doc_mac.devices.iter().any(|d| d.id == vid.to_string()), "el virtual llegó al otro equipo: {doc_mac:?}");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Un equipo kvm a un lado y un virtual al otro, en el mismo lienzo: los
    /// dos cruces funcionan, cada uno por su borde.
    #[tokio::test]
    async fn un_kvm_y_un_virtual_conviven_en_bordes_distintos() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-virtual-mixto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (pc, mut pc_rx, mac, mut mac_rx) = vinculados(&base).await;
        let dev = |id: &EndpointId, x: f64, y: f64, w: f64, h: f64| DeviceRect { id: id.to_string(), x, y, w, h, rot: 0 };
        pc.set_layout3(Layout3 { rev: 0, devices: vec![dev(&pc.id(), 0., 0., 1920., 1080.), dev(&mac.id(), 1920., 0., 1920., 1080.)] });
        pc.set_share(mac.id(), true).unwrap();
        for _ in 0..250 {
            if pc.connected().contains(&mac.id()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(pc.connected().contains(&mac.id()), "el vínculo con el Mac no subió");

        let vid = iroh::SecretKey::generate().public();
        let (log, sink) = sink_log();
        pc.set_virtual(vid, Some(VirtualDevice { name: "Celular".into(), rect: dev(&vid, -540., 0., 540., 1080.), size: (1080., 2400.) }), Some(sink)).unwrap();
        let grab = pc.shared.grab.get().expect("el gancho del PC").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        for _ in 0..250 {
            if grab.drop_edge().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // A la derecha, al Mac real.
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "no cruzó al Mac");
        next(&mut mac_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        pc.come_back();
        next(&mut mac_rx, |e| matches!(e, Event::Controlled { on: false, .. })).await;
        next(&mut pc_rx, |e| matches!(e, Event::Home)).await;
        assert!(!grab.is_remote());

        // A la izquierda, al virtual (entra por su borde derecho).
        assert_eq!(grab.on_move(0., 540., -5., 0., true), Verdict::Swallow, "no cruzó al virtual");
        assert_eq!(grab.remote_peer(), Some(vid));
        let seen = esperar_sink(&log, |v| matches!(v.first(), Some(VirtualInput::Enter { .. }))).await;
        let Some(VirtualInput::Enter { x, y }) = seen.first() else { unreachable!() };
        assert!((*x - 1.0).abs() < 0.01 && (*y - 0.5).abs() < 0.01, "Enter({x}, {y})");
        let Event::Away { id, .. } = next(&mut pc_rx, |e| matches!(e, Event::Away { .. })).await else { unreachable!() };
        assert_eq!(id, vid);

        pc.virtual_left(vid, ReturnReason::LocalUse);
        esperar_sink(&log, |v| leaves(v) == 1).await;
        assert!(!grab.is_remote());

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Dos cambios seguidos con el cursor adentro (dos giros del celular) antes
    /// de que la bomba procese la vuelta: queda el último, y quitarlo lo quita.
    #[tokio::test]
    async fn dos_cambios_seguidos_del_virtual_dejan_el_ultimo() {
        use crate::layout::{Rect, Screens};
        use crate::source::Verdict;

        let base = std::env::temp_dir().join(format!("atic-kvm-virtual-canje-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (pc, _pc_rx, mac, _mac_rx) = vinculados(&base).await;
        let vid = iroh::SecretKey::generate().public();
        let con = |w: f64| {
            let rect = DeviceRect { id: vid.to_string(), x: -w, y: 0., w, h: 1080., rot: 0 };
            Some(VirtualDevice { name: "Celular".into(), rect, size: (w, 1080.) })
        };
        pc.set_layout3(Layout3 { rev: 0, devices: vec![DeviceRect { id: pc.id().to_string(), x: 0., y: 0., w: 1920., h: 1080., rot: 0 }] });
        let (log, sink) = sink_log();
        pc.set_virtual(vid, con(500.), Some(sink.clone())).unwrap();
        let grab = pc.shared.grab.get().expect("el gancho del PC").clone();
        grab.set_screens(Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]));
        assert_eq!(grab.on_move(0., 540., -5., 0., true), Verdict::Swallow, "no cruzó");
        esperar_sink(&log, |v| matches!(v.first(), Some(VirtualInput::Enter { .. }))).await;

        // Sin ceder el hilo entre medio: la bomba todavía no ve el `Leave`.
        pc.set_virtual(vid, con(600.), Some(sink.clone())).unwrap();
        pc.set_virtual(vid, con(700.), Some(sink.clone())).unwrap();
        esperar_sink(&log, |v| leaves(v) == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let puestos = pc.virtuals();
        assert_eq!(puestos.len(), 1);
        assert_eq!(puestos[0].1.size.0, 700.);

        assert_eq!(grab.on_move(0., 540., -5., 0., true), Verdict::Swallow, "no volvió a cruzar");
        esperar_sink(&log, |v| v.iter().filter(|i| matches!(i, VirtualInput::Enter { .. })).count() == 2).await;
        pc.set_virtual(vid, con(800.), Some(sink)).unwrap();
        pc.set_virtual(vid, None, None).unwrap();
        esperar_sink(&log, |v| leaves(v) == 2).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(pc.virtuals().is_empty(), "el reemplazo entró después de quitarlo");

        pc.stop();
        mac.stop();
        let _ = std::fs::remove_dir_all(base);
    }

    /// Arrastrar contra el borde hacia un virtual no arma el arrastre de
    /// archivos en el servicio (sin `DragArmed`, sin cruzar).
    #[tokio::test]
    async fn el_arrastre_hacia_un_virtual_no_se_arma_en_el_servicio() {
        use crate::proto::Button as Btn;
        use crate::source::Verdict;

        let (svc, mut rx, _vid, log, grab) = servicio_con_virtual("arrastre", (1920., 0., 540., 1080.), (1000., 1000.)).await;
        assert_eq!(grab.on_button(Btn::Left, true), Verdict::Pass);
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Pass, "arrastrando no cruza");
        assert_eq!(grab.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!grab.is_remote());
        assert!(log.lock().unwrap().is_empty(), "al virtual no le llegó nada: {:?}", log.lock().unwrap());
        while let Ok(event) = rx.try_recv() {
            assert!(!matches!(event, Event::DragArmed { .. }), "se armó un arrastre hacia el virtual: {event:?}");
        }
        grab.on_button(Btn::Left, false);

        svc.stop();
    }
}
