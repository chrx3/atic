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

use anyhow::{Context, Result};
use iroh::endpoint::Connection;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::watch;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::clip::{Clip, ClipKind, Copied, Noticed};
use crate::files::{self, Purpose};
use crate::layout::{Rect, Side};
use crate::link::{Node, PairingState, Peer, Session, PAIR_ALPN};
use crate::proto::{caps, clean_name, encode_frame, read_frame, read_msg, write_frame, Blocked, Button, ControlState, Incoming, Msg, Os, YieldReason, CAP_APPROACH, CAP_BLOCKED, CAP_CLIP_STREAM, CAP_HELD, CAP_LAYOUT2, CAP_PING, CAP_SCREEN, CAP_SCREEN_CONTROL, CAP_YIELD};
use crate::source::Grab;
use crate::sys;
use crate::target::{Target, LOCAL_USE_BUSY};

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
    FilesSending { id: EndpointId, name: String, count: usize, bytes: u64, purpose: Purpose },
    /// Llegaron archivos del otro: `paths` son las raíces ya escritas aquí
    /// (en Descargas, o listas para pegar si se copiaron).
    FilesReceived { id: EndpointId, name: String, paths: Vec<PathBuf>, purpose: Purpose },
    /// Terminaron de irse.
    FilesSent { id: EndpointId, name: String, count: usize },
    FilesFailed { reason: String },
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
    /// Lado que mira: lo que `id` dice de si puedo controlar su pantalla.
    ScreenControl { id: EndpointId, state: ControlState },
    /// Lado que comparte: cambió lo que `id` puede hacer con esta pantalla (On: la controla; Paused: en pausa por uso local; Off: ya no).
    ScreenControlledBy { id: EndpointId, name: String, state: ControlState },
    /// El cursor de `id` se acerca (o se alejó, `near` = 0) al borde `side` de este equipo.
    Approach { id: EndpointId, side: Side, along: f64, near: f32 },
}

/// Por dónde va el vínculo con otro equipo ahora.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route { Direct, Relay }

/// La ruta y la latencia del vínculo con otro equipo (`None` en cada campo
/// si todavía no se conocen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkQuality { pub route: Option<Route>, pub rtt_ms: Option<u32> }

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

/// Cuánto espera un pedido de ver esta pantalla sin que nadie lo conteste
/// (ver [`Event::ScreenAsked`]).
pub const SCREEN_ASK_TIMEOUT: Duration = Duration::from_secs(30);

/// Cada cuánto se reintenta la conexión con el equipo con que se comparte.
const RETRY: Duration = Duration::from_secs(3);
/// Con el cursor en el otro, cada cuánto se le pregunta si sigue ahí, y
/// cuánto sin oír nada antes de devolverle el mouse y el teclado a este.
const PING_EVERY: Duration = Duration::from_secs(1);
const PING_LOST: Duration = Duration::from_secs(3);
/// Cada cuánto el vigilante mira si el cursor que está en el otro sigue bien allá.
const WATCH_EVERY: Duration = Duration::from_secs(1);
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
    connector: Mutex<Option<JoinHandle<()>>>,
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
    /// El otro manda y entiende [`Msg::Held`]: confirma cuando tiene el cursor.
    held: bool,
    /// El otro manda y entiende las imágenes del portapapeles por su propia corriente.
    clip_stream: bool,
    /// El otro sirve su pantalla por `atic/video/2`.
    screen: bool,
    /// El otro mira y controla pantallas ajenas ([`Msg::PointerAt`], [`Msg::Control`]).
    screen_control: bool,
    /// El otro entiende [`Msg::Approach`]: se le avisa cuando este cursor se acerca a su borde.
    approach: bool,
}

/// Por qué sesión salió el cursor hacia el otro equipo y qué se ha oído de allá desde entonces.
struct Cross {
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
            connector: Mutex::new(None),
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
            screen_areas: Mutex::new(HashMap::new()),
            control_sent: Mutex::new(HashMap::new()),
            control_received: Mutex::new(HashMap::new()),
            screen_control_watch: watch::channel(0).0,
            watch_local_on: AtomicBool::new(false),
            control_resume: Mutex::new(HashSet::new()),
        });
        // Lo que llegó para pegar en una sesión anterior ya no hace falta.
        let _ = std::fs::remove_dir_all(shared.node.dir().join("clip"));
        tokio::spawn(accept_loop(shared.clone()));
        // Lo que se copia aquí va a todos los equipos conectados.
        let (clip_tx, mut clip_rx) = mpsc::unbounded_channel();
        shared.clip.watch(clip_tx);
        {
            let shared = shared.clone();
            tokio::spawn(async move {
                while let Some(noticed) = clip_rx.recv().await {
                    if !shared.clipboard.load(Ordering::Relaxed) {
                        continue;
                    }
                    match noticed {
                        Noticed::Copied(copied) => match copied {
                            Copied::Msg(msg) => {
                                for link in lock(&shared.links).values() {
                                    send_copied(link, &msg);
                                }
                            }
                            Copied::Files(paths) => {
                                let peers: Vec<EndpointId> = lock(&shared.links).keys().copied().collect();
                                for peer in peers {
                                    tokio::spawn(send_files(shared.clone(), peer, paths.clone(), Purpose::Clipboard));
                                }
                            }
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
        if lock(&self.shared.share).is_some_and(|s| s.peer == *id) {
            self.share(None)?;
        }
        self.stop_screen(Some(*id));
        // El control de su pantalla termina en `Off` (lo mandó `stop_screen`
        // por el cambio de vista) y el de la suya para este equipo también:
        // sin esto, lo anotado quedaría para un equipo que ya no existe.
        let received = lock(&self.shared.control_received).remove(id).unwrap_or(ControlState::Off);
        if matches!(received, ControlState::On | ControlState::Paused) {
            let _ = self.shared.events.send(Event::ScreenControl { id: *id, state: ControlState::Off });
        }
        lock(&self.shared.screen_control_allowed).remove(id);
        lock(&self.shared.screen_areas).remove(id);
        lock(&self.shared.control_sent).remove(id);
        self.shared.node.forget(id)?;
        lock(&self.shared.layouts).remove(id);
        lock(&self.shared.claims).remove(id);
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
        tokio::spawn(send_files(self.shared.clone(), peer, paths, Purpose::Drop));
    }

    /// Compartir el portapapeles con los equipos conectados (prendido por defecto).
    pub fn set_clipboard(&self, on: bool) {
        self.shared.clipboard.store(on, Ordering::Relaxed);
    }

    pub fn sharing(&self) -> Option<Share> {
        *lock(&self.shared.share)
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
                send_layout(&self.shared, peer, placement);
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
        send_layout(shared, peer, placement);
        placement
    }

    /// Comparte este mouse y teclado con un equipo vinculado (o deja de
    /// compartir). La primera vez instala el gancho del sistema: falla sin
    /// el permiso para escuchar el teclado y el mouse.
    pub fn share(&self, share: Option<Share>) -> Result<()> {
        let shared = &self.shared;
        if let Some(task) = lock(&shared.connector).take() {
            task.abort();
        }
        let previous = std::mem::replace(&mut *lock(&shared.share), share);
        // Pausar o cambiar de equipo con el cursor afuera: primero vuelve,
        // avisándole al otro por su sesión (directo por `links`, porque el
        // `pump` descarta lo que llega sin `share`). Así el otro no queda con
        // botones o teclas apretadas esperando un cursor que ya no viene.
        if previous != share {
            if let Some(grab) = shared.grab.get() {
                if grab.is_remote() {
                    if let Some(prev) = previous {
                        if let Some(tx) = lock(&shared.links).get(&prev.peer).map(|l| l.tx.clone()) {
                            let _ = tx.send(Msg::Leave);
                        }
                    }
                    grab.set_connected(false);
                    let _ = grab.take_return_reason();
                    *lock(&shared.cross) = None;
                    let _ = shared.events.send(Event::Home);
                }
            }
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
            return Ok(());
        };
        let grab = ensure_grab(shared)?;
        grab.set_side(Some(share.side));
        update_connected(shared);
        *lock(&shared.connector) = Some(tokio::spawn(connect_loop(shared.clone(), share.peer)));
        Ok(())
    }

    /// El botón «Volver»: trae el cursor de vuelta como Ctrl+Alt+Esc (llega
    /// [`Event::Returned`] con [`ReturnReason::Button`]). Sin el cursor
    /// afuera, no hace nada.
    pub fn come_back(&self) {
        if let Some(grab) = self.shared.grab.get() {
            grab.recall_with(ReturnReason::Button);
        }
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
        for (_, link) in lock(&self.shared.links).drain() {
            link.conn.close(0u32.into(), b"");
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
    // Un arrastre de archivos que llega al borde: los archivos van a Descargas del otro.
    {
        let weak = Arc::downgrade(shared);
        let runtime = tokio::runtime::Handle::current();
        grab.on_drag_edge(move || {
            let Some(shared) = weak.upgrade() else { return };
            runtime.spawn(async move {
                let Some(share) = *lock(&shared.share) else { return };
                let paths = tokio::task::spawn_blocking(sys::dragged_files).await.unwrap_or_default();
                if !paths.is_empty() {
                    send_files(shared, share.peer, paths, Purpose::Drop).await;
                }
            });
        });
    }
    tokio::spawn(watchdog(shared.clone()));
    let pump = shared.clone();
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let Some(share) = *lock(&pump.share) else { continue };
            match &msg {
                Msg::Enter { side, along } => {
                    let link = lock(&pump.links).get(&share.peer).map(|l| l.id);
                    *lock(&pump.cross) = link.map(|link| Cross { link, since: Instant::now(), held: None, side: side.opposite() });
                    let name = pump.node.peer(&share.peer).map(|p| p.name).unwrap_or_default();
                    let _ = pump.events.send(Event::Away { id: share.peer, name });
                    // `side` es el lado del otro por donde entra: por aquí salió por el opuesto.
                    tracing::info!(exit = ?side.opposite(), along, "kvm: el cursor sale de este equipo");
                    let _ = pump.events.send(Event::Crossed { arrival: false, side: side.opposite(), along: *along });
                }
                Msg::Leave => {
                    *lock(&pump.cross) = None;
                    let _ = pump.events.send(Event::Home);
                    // La vuelta sin borde (atajo, sacudida, botón, gancho
                    // perdido) deja su motivo anotado en el `Grab`.
                    if let Some(reason) = pump.grab.get().and_then(|g| g.take_return_reason()) {
                        let name = pump.node.peer(&share.peer).map(|p| p.name).unwrap_or_default();
                        let _ = pump.events.send(Event::Returned { id: share.peer, name, reason });
                    }
                }
                _ => {}
            }
            if let Some(link) = lock(&pump.links).get(&share.peer) {
                // El aviso de cercanía solo va a quien lo entiende: a uno viejo no se le manda nada nuevo.
                if link.approach || !matches!(msg, Msg::Approach { .. }) {
                    let _ = link.tx.send(msg);
                }
            }
        }
    });
    Ok(grab)
}

/// El cursor solo cruza si hay sesión con el equipo con que se comparte.
fn update_connected(shared: &Shared) {
    let Some(grab) = shared.grab.get() else { return };
    let up = lock(&shared.share).is_some_and(|s| lock(&shared.links).contains_key(&s.peer))
        && !shared.controlled_by_peer.load(Ordering::Relaxed);
    if up {
        grab.set_connected(true);
    } else {
        disconnect_grab(shared, grab);
    }
}

/// Sin sesión el cursor no cruza; si estaba en el otro, vuelve (y se avisa).
fn disconnect_grab(shared: &Shared, grab: &Grab) {
    let was_away = grab.is_remote();
    grab.set_connected(false);
    let _ = grab.take_return_reason();
    *lock(&shared.cross) = None;
    if was_away {
        let _ = shared.events.send(Event::Home);
        if let Some(peer) = lock(&shared.share).map(|s| s.peer) {
            let name = shared.node.peer(&peer).map(|p| p.name).unwrap_or_default();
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
    if lock(&shared.share).is_some_and(|s| s.peer == peer) {
        if let Some(grab) = shared.grab.get() {
            disconnect_grab(shared, grab);
        }
    }
    update_connected(shared);
}

fn hello(shared: &Shared, peer: EndpointId) -> Msg {
    // De qué lado del otro está este equipo, si comparte con él (las versiones
    // anteriores lo leen como «comparte conmigo»: solo entonces).
    let layout = lock(&shared.share).filter(|s| s.peer == peer).map(|s| s.side.opposite());
    // Y siempre que haya un lado elegido, con cuándo se eligió.
    let place = lock(&shared.layouts).get(&peer).copied();
    Msg::Hello {
        name: shared.node.name.clone(),
        os: Os::current(),
        screens: sys::screens().0,
        layout,
        caps: caps(),
        place: place.map(|p| p.side.opposite()),
        layout_rev: place.map_or(0, |p| p.rev),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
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

/// Le dice a `peer` de qué lado de él está este equipo, si lo entiende.
fn send_layout(shared: &Shared, peer: EndpointId, placement: Placement) {
    if let Some(link) = lock(&shared.links).get(&peer).filter(|l| l.layout2) {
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
        let _ = shared.events.send(Event::PeerLayout { id: peer, side: theirs.side, rev: theirs.rev });
        return;
    };
    let Some(ours) = ours.filter(|ours| ours.side != theirs.side) else {
        lock(&shared.claims).remove(&peer);
        return;
    };
    if answers {
        // Gana el de aquí: se le repite, por si no lo tenía.
        send_layout(shared, peer, ours);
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
    let Msg::Hello { name, os, layout, caps, place, layout_rev, .. } = hello else { return };
    let name = clean_name(&name);
    let layout2 = caps.iter().any(|c| c == CAP_LAYOUT2);
    let ping = caps.iter().any(|c| c == CAP_PING);
    let held = caps.iter().any(|c| c == CAP_HELD);
    let clip_stream = caps.iter().any(|c| c == CAP_CLIP_STREAM);
    let screen = caps.iter().any(|c| c == CAP_SCREEN);
    let screen_control = caps.iter().any(|c| c == CAP_SCREEN_CONTROL);
    let blocked_cap = caps.iter().any(|c| c == CAP_BLOCKED);
    let yield_cap = caps.iter().any(|c| c == CAP_YIELD);
    let approach_cap = caps.iter().any(|c| c == CAP_APPROACH);
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let link_id = shared.next_link.fetch_add(1, Ordering::Relaxed);
    let link = Link { id: link_id, tx: tx.clone(), conn: conn.clone(), outgoing, layout2, held, clip_stream, screen, screen_control, approach: approach_cap };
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
    // Con el vínculo arriba, el control de pantalla de `peer` se recalca
    // (quizá el permiso y el área ya estaban puestos).
    refresh_control(&shared, peer);
    // De qué lado dice estar. Una versión anterior solo lo dice si comparte.
    let claim = if layout2 { place.map(|side| Placement { side, rev: layout_rev }) } else { layout.map(|side| Placement { side, rev: 0 }) };
    if let Some(theirs) = claim {
        heard_layout(&shared, peer, theirs, layout2);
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
    let mut target = Target::new(os);
    target.set_yield_capable(yield_cap);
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
            got = read_msg(&mut recv) => match got {
                Ok(Some(incoming)) => Step::Incoming(incoming),
                Ok(None) => Step::End,
                Err(e) => {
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
            Msg::Control { state } => {
                // Lado que mira: el otro dice si puedo controlar su pantalla.
                lock(&shared.control_received).insert(peer, state);
                let _ = shared.events.send(Event::ScreenControl { id: peer, state });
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
                // Solo vale el `Back` de la sesión por la que salió el cursor: uno que llega por
                // una sesión vieja o repetida no devuelve un cursor que está en otra.
                let ours = lock(&shared.cross).as_ref().is_none_or(|c| c.link == link_id);
                if let Some(grab) = shared.grab.get().filter(|_| ours) {
                    if grab.is_remote() {
                        let exit = lock(&shared.cross).as_ref().map(|c| c.side);
                        tracing::info!(along, ?exit, "kvm: el otro equipo devuelve el cursor");
                        grab.back(along);
                        *lock(&shared.cross) = None;
                        // Se lo confirma al otro: si devolvió el cursor con un arrastre de archivos en
                        // curso (botón apretado, esperando en el borde), solo así suelta el botón y
                        // termina el arrastre; si ya había soltado todo, no hace nada.
                        let _ = tx.send(Msg::Leave);
                        // Vuelve por el mismo lado por el que salió; antes de `Home`, para que
                        // el aviso todavía sepa de qué equipo vuelve.
                        if let Some(side) = exit {
                            let _ = shared.events.send(Event::Crossed { arrival: true, side, along });
                        }
                        let _ = shared.events.send(Event::Home);
                    }
                }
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
            Msg::ClipText { .. } | Msg::ClipImage { .. } => {
                if shared.clipboard.load(Ordering::Relaxed) {
                    let image = matches!(msg, Msg::ClipImage { .. });
                    let _ = shared.events.send(Event::Clipboard { id: peer, name: name.clone(), image });
                    let clip = shared.clip.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = clip.apply(&msg) {
                            tracing::warn!("no se pudo escribir el portapapeles: {e:#}");
                        }
                    });
                }
            }
            Msg::Hello { .. } => {}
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
                if let Some(along) = target.take_edge_drag() {
                    let (shared, tx) = (shared.clone(), tx.clone());
                    tokio::spawn(async move {
                        let paths = tokio::task::spawn_blocking(sys::dragged_files).await.unwrap_or_default();
                        if !paths.is_empty() {
                            tracing::info!(n = paths.len(), "kvm: archivos arrastrados hacia el equipo que controla");
                            send_files(shared, peer, paths, Purpose::Drop).await;
                        }
                        let _ = tx.send(Msg::Back { along });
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
    receiver.abort();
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
        let Some(peer) = lock(&shared.share).map(|s| s.peer) else {
            tracing::warn!("el cursor estaba en el otro equipo sin compartir: vuelve");
            disconnect_grab(&shared, grab);
            continue;
        };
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

/// Con el cursor de este equipo en `peer`, le pregunta cada segundo si sigue
/// ahí. Si deja de contestar (se colgó, se durmió o se cortó la red), se
/// cierra la sesión: el mouse y el teclado vuelven a este equipo enseguida en
/// vez de quedar tragados hasta que QUIC note el corte, y `connect_loop`
/// vuelve a conectar.
async fn keep_alive(shared: Arc<Shared>, peer: EndpointId, link_id: u64, tx: UnboundedSender<Msg>, heard: Arc<Mutex<Instant>>, conn: Connection) {
    let mut asking = false;
    loop {
        tokio::time::sleep(PING_EVERY).await;
        let away = shared.grab.get().is_some_and(|g| g.is_remote())
            && lock(&shared.share).is_some_and(|s| s.peer == peer)
            && lock(&shared.links).get(&peer).is_some_and(|l| l.id == link_id);
        if !away {
            asking = false;
            continue;
        }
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

/// Manda archivos a `peer` por su sesión. Los copiados que pasan de
/// [`MAX_CLIP_FILES`] no se mandan (se avisa).
async fn send_files(shared: Arc<Shared>, peer: EndpointId, paths: Vec<PathBuf>, purpose: Purpose) {
    let Some(conn) = lock(&shared.links).get(&peer).map(|l| l.conn.clone()) else {
        return fail(&shared, "no hay una conexión con ese equipo".into());
    };
    let name = shared.node.peer(&peer).map(|p| p.name).unwrap_or_default();
    let listed = tokio::task::spawn_blocking(move || files::collect(&paths, purpose)).await;
    let (offer, sources) = match listed {
        Ok(Ok(listed)) => listed,
        Ok(Err(e)) => return fail(&shared, format!("{e:#}")),
        Err(e) => return fail(&shared, e.to_string()),
    };
    let bytes = offer.total();
    if purpose == Purpose::Clipboard && bytes > MAX_CLIP_FILES {
        tracing::info!("lo copiado pesa {bytes} bytes: no se manda solo");
        return;
    }
    let count = offer.entries.iter().filter(|e| !e.dir).count();
    let _ = shared.events.send(Event::FilesSending { id: peer, name: name.clone(), count, bytes, purpose });
    match files::send(&conn, &offer, &sources).await {
        Ok(()) => {
            let _ = shared.events.send(Event::FilesSent { id: peer, name, count });
        }
        Err(e) => fail(&shared, format!("{e:#}")),
    }
}

fn fail(shared: &Shared, reason: String) {
    tracing::warn!("archivos: {reason}");
    let _ = shared.events.send(Event::FilesFailed { reason });
}

/// Manda lo copiado a un vínculo: una imagen va por su propia corriente si el
/// otro la entiende (así no frena el mouse ni el teclado); si no, y todo lo
/// demás, por el canal de mensajes.
fn send_copied(link: &Link, msg: &Msg) {
    if clip_goes_by_stream(msg, link.clip_stream) {
        let conn = link.conn.clone();
        let msg = msg.clone();
        tokio::spawn(async move {
            if let Err(e) = send_clip_image(&conn, &msg).await {
                tracing::warn!("no se pudo mandar la imagen por su corriente: {e:#}");
            }
        });
    } else {
        let _ = link.tx.send(msg.clone());
    }
}

/// Si un [`Msg::ClipImage`] va por su propia corriente: solo cuando es una
/// imagen y el otro anunció que la entiende.
fn clip_goes_by_stream(msg: &Msg, clip_stream: bool) -> bool {
    clip_stream && matches!(msg, Msg::ClipImage { .. })
}

/// Manda una imagen copiada por una corriente propia de un solo sentido, como
/// los archivos: la imagen (hasta 32 MB) no frena el mouse ni el teclado.
async fn send_clip_image(conn: &Connection, msg: &Msg) -> Result<()> {
    let mut stream = conn.open_uni().await.context("no se pudo abrir la corriente")?;
    write_frame(&mut stream, msg).await?;
    stream.finish().context("no se pudo cerrar la corriente")?;
    let _ = stream.stopped().await;
    Ok(())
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

/// Atiende las corrientes de un solo sentido del otro mientras dura la sesión:
/// las imágenes del portapapeles (si el otro anunció [`CAP_CLIP_STREAM`]) y los
/// envíos de archivos.
async fn receive_streams(shared: Arc<Shared>, peer: EndpointId, name: String, conn: Connection) {
    while let Ok(mut stream) = conn.accept_uni().await {
        let shared = shared.clone();
        let name = name.clone();
        tokio::spawn(async move {
            // El primer frame dice qué es: una imagen del portapapeles o un envío de archivos.
            let value: serde_json::Value = match read_frame::<_, serde_json::Value>(&mut stream).await {
                Ok(Some(value)) => value,
                Ok(None) => return,
                Err(e) => return fail(&shared, format!("{e:#}")),
            };
            if value.get("t").and_then(|t| t.as_str()) == Some("clip_image") {
                let msg = match serde_json::from_value::<Msg>(value) {
                    Ok(msg) => msg,
                    Err(e) => return fail(&shared, format!("imagen ilegible: {e:#}")),
                };
                if shared.clipboard.load(Ordering::Relaxed) {
                    let _ = shared.events.send(Event::Clipboard { id: peer, name: name.clone(), image: true });
                    let clip = shared.clip.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = clip.apply(&msg) {
                            tracing::warn!("no se pudo escribir el portapapeles: {e:#}");
                        }
                    });
                }
                return;
            }
            // Archivos: el `Offer` ya va leído.
            let offer = match serde_json::from_value::<files::Offer>(value) {
                Ok(offer) => offer,
                Err(e) => return fail(&shared, format!("{e:#}")),
            };
            let clip_dir = shared.node.dir().join("clip").join(crate::files::stamp());
            let dest = move |purpose: Purpose| match purpose {
                Purpose::Clipboard => Ok(clip_dir),
                Purpose::Drop => files::downloads_dir(),
            };
            match files::receive_offer(stream, offer, dest).await {
                Ok((purpose, paths)) => {
                    if purpose == Purpose::Clipboard && shared.clipboard.load(Ordering::Relaxed) {
                        let clip = shared.clip.clone();
                        let roots = paths.clone();
                        let _ = tokio::task::spawn_blocking(move || clip.set_files(&roots)).await;
                    }
                    let _ = shared.events.send(Event::FilesReceived { id: peer, name, paths, purpose });
                }
                Err(e) => fail(&shared, format!("{e:#}")),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn next(rx: &mut mpsc::UnboundedReceiver<Event>, what: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("no llegó a tiempo").unwrap();
            if what(&event) {
                return event;
            }
        }
    }

    /// El PC se vincula con el Mac y comparte con él (a su derecha): los dos
    /// quedan conectados y el Mac se entera de que el PC está a su izquierda.
    #[tokio::test]
    async fn compartir_conecta_y_avisa_el_lado() {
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

    type Rx = mpsc::UnboundedReceiver<Event>;

    /// Dos servicios en el mismo proceso, ya vinculados (el PC encuentra al
    /// Mac sin depender del mDNS de la red).
    async fn vinculados(base: &Path) -> (Service, Rx, Service, Rx) {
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
        Cross { link, since, held, side: Side::Right }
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
}
