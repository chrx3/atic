//! El mouse y el teclado de este computador en otro, como Universal Control
//! (`atic-kvm`): el cursor sale por un borde de la pantalla y sigue en el otro
//! equipo, con el teclado detrás. También el portapapeles compartido.
//!
//! El servicio corre en su propio runtime de tokio, como el canal del celular
//! (`phone.rs`), y siempre recibe: el mouse de un equipo vinculado puede pasar
//! a este. Apagado por defecto: arranca al abrir la pill solo si ya hay
//! equipos vinculados (o si se prendió en Ajustes → Computadores). La pill de
//! desarrollo no lo prende sola: usa la misma identidad que la instalada.
//!
//! Usa la carpeta `kvm` de los datos de Atic, la misma del ejecutable de
//! prueba (`atic-kvm`): la identidad y los equipos vinculados se conservan.
//! Lo propio de la pill (con quién se comparte, de qué lado está cada uno y
//! el portapapeles) va en `kvm/share.json`.
//!
//! Ajustes y el panel del notch (`computers_notch.rs`) miran el estado con
//! [`status`]; cuando otro equipo pide vincularse, la pill abre el notch en
//! Computadores para mostrar el código ([`take_pair_code`]).
//!
//! El tab de la pill dice dónde anda el cursor («En Mac de Chris», «Desde
//! LENOVO…») y avisa corto lo que pasa (conectado, sin conexión, lo copiado
//! en el otro) en el lugar del reloj de grabar: [`tab_status`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use atic_core::{AppDirs, MutexExt};
use atic_kvm::files::Purpose;
use atic_kvm::invite::InviteCode;
use atic_kvm::layout::{to_side, DeviceRect, Layout3};
use atic_kvm::{Access, ControlState, EndpointId, Event, MigrateMsg, Os, PairingState, Placement, Rect, ReturnReason, ScreenInput, Service, Side};
use atic_sync::video::{ScreenInfo, VideoControl, VideoFrame};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::i18n::{english, t, tf};
use crate::file_fly::{self, FlyEvent};
use crate::received_files::{self, ReceivedFile};

/// Cómo llega la conexión con un equipo (directo o por relay): lo muestra la
/// UI junto a la latencia. Lo define el crate (`atic-kvm`).
pub use atic_kvm::Route;

/// Cuánto se escucha la red al buscar computadores.
const SEARCH: Duration = Duration::from_secs(4);
/// Lo que vale el código para vincular (lo dice Ajustes: «valen por un minuto»).
const CODE_VALID: Duration = atic_kvm::link::CODE_TIMEOUT;
/// Lo que este equipo acepta pedidos de vínculo después de que el usuario
/// toca «Permitir vincular», prende la sección o busca computadores: fuera de
/// eso, el servicio los rechaza sin mostrar nada.
const PAIR_OPEN: Duration = Duration::from_secs(5 * 60);
/// Lo que dura un aviso corto en el tab.
const NOTE_FOR: Duration = Duration::from_secs(4);
/// Un mismo aviso (del mismo equipo y del mismo tipo) no se repite antes de
/// esto: una conexión que se corta y vuelve, o copiar seguido, no llena el tab.
const NOTE_QUIET: Duration = Duration::from_secs(30);
/// Lo más largo de un nombre en el tab (el tab crece con el texto).
const TAB_NAME: usize = 15;
/// El punto del tab: dónde anda el cursor, en azul; lo que llega, en verde;
/// lo que se cortó, en gris.
pub(crate) const TAB_BLUE: u32 = 0x86b6ff;
pub(crate) const TAB_GREEN: u32 = 0x6cc48a;
pub(crate) const TAB_GRAY: u32 = 0x9a9a90;
const TAB_RED: u32 = 0xe8826a;

/// Si un equipo vinculado puede ver esta pantalla.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenAccess {
    Never,
    #[default]
    Ask,
    Always,
}

/// Lo propio de la pill, en `kvm/share.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "PrefsSaved", into = "PrefsSaved")]
struct Prefs {
    /// `None`: nunca se tocó el interruptor (arranca sola si hay equipos vinculados).
    enabled: Option<bool>,
    /// Los equipos (por su id) con los que se comparte este mouse y teclado:
    /// varios a la vez. Antes era uno solo (`share`): el `share.json` viejo
    /// se lee igual y queda como una lista de uno (ver `PrefsSaved`).
    shares: Vec<String>,
    /// El efecto al cruzar (borde que respira y anillo): prendido salvo que
    /// se apague en Ajustes. `true` también para los `share.json` de antes.
    cross_fx: bool,
    /// De qué lado de este está cada equipo vinculado (por su id) y cuándo
    /// se eligió, aquí o allá. Antes se guardaba solo el lado: se lee igual.
    /// Se conserva para equipos viejos: el orden libre vive en `layout3`.
    sides: BTreeMap<String, Placement>,
    clipboard: bool,
    /// Si cada equipo vinculado (por su id) puede ver esta pantalla;
    /// el que falta se pregunta cada vez (`Ask`).
    screen: BTreeMap<String, ScreenAccess>,
    /// Los equipos (por su id) que pueden controlar esta pantalla mientras
    /// la miran. Apagado por defecto y nunca heredado de `screen`.
    screen_control: BTreeSet<String>,
    /// Con quién se comparte el portapapeles (por su id), si es distinto de `clipboard`.
    clipboard_with: BTreeMap<String, bool>,
    /// La última vez que cada equipo (por su id) estuvo conectado, en ms
    /// desde 1970. Los `share.json` de antes no lo traen: se lee vacío.
    last_seen: BTreeMap<String, u64>,
    /// El orden libre de las pantallas (`layout3`): dónde está cada equipo.
    /// Los `share.json` de antes no lo traen: se lee vacío y el servicio lo
    /// deriva de los lados guardados al arrancar.
    layout3: Layout3,
    /// Dónde va cada celular en el lienzo, por su id: SOLO local (jamás en
    /// el documento compartido `layout3`, que es de los equipos kvm). Los
    /// `share.json` de antes no lo traen: se lee vacío.
    phone_rects: BTreeMap<String, DeviceRect>,
    /// El id de este equipo la última vez que el servicio arrancó: sirve
    /// para dibujar el lienzo con este equipo presente aunque ahora el
    /// servicio esté apagado.
    own_id: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: None,
            shares: Vec::new(),
            sides: BTreeMap::new(),
            clipboard: true,
            cross_fx: true,
            screen: BTreeMap::new(),
            screen_control: BTreeSet::new(),
            clipboard_with: BTreeMap::new(),
            last_seen: BTreeMap::new(),
            layout3: Layout3::default(),
            phone_rects: BTreeMap::new(),
            own_id: None,
        }
    }
}

/// El `share.json` tal cual está en disco, con el `share` viejo (un solo
/// equipo) y el `shares` nuevo (varios). Al leerlo, `shares` manda; si no
/// viene, el `share` viejo queda como lista de uno. Al guardar se escribe
/// también `share` (el primero de la lista): una versión anterior de la pill
/// que lea este archivo sigue compartiendo con ese equipo.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct PrefsSaved {
    enabled: Option<bool>,
    #[serde(default)]
    share: Option<String>,
    #[serde(default)]
    shares: Vec<String>,
    #[serde(default = "cross_fx_default")]
    cross_fx: bool,
    sides: BTreeMap<String, Placement>,
    clipboard: bool,
    screen: BTreeMap<String, ScreenAccess>,
    #[serde(default)]
    screen_control: BTreeSet<String>,
    #[serde(default)]
    clipboard_with: BTreeMap<String, bool>,
    #[serde(default)]
    last_seen: BTreeMap<String, u64>,
    #[serde(default)]
    layout3: Layout3,
    #[serde(default)]
    phone_rects: BTreeMap<String, DeviceRect>,
    #[serde(default)]
    own_id: Option<String>,
}

impl Default for PrefsSaved {
    fn default() -> Self {
        Self {
            enabled: None,
            share: None,
            shares: Vec::new(),
            cross_fx: true,
            sides: BTreeMap::new(),
            clipboard: true,
            screen: BTreeMap::new(),
            screen_control: BTreeSet::new(),
            clipboard_with: BTreeMap::new(),
            last_seen: BTreeMap::new(),
            layout3: Layout3::default(),
            phone_rects: BTreeMap::new(),
            own_id: None,
        }
    }
}

impl From<Prefs> for PrefsSaved {
    fn from(prefs: Prefs) -> Self {
        Self {
            enabled: prefs.enabled,
            share: prefs.shares.first().cloned(),
            shares: prefs.shares,
            cross_fx: prefs.cross_fx,
            sides: prefs.sides,
            clipboard: prefs.clipboard,
            screen: prefs.screen,
            screen_control: prefs.screen_control,
            clipboard_with: prefs.clipboard_with,
            last_seen: prefs.last_seen,
            layout3: prefs.layout3,
            phone_rects: prefs.phone_rects,
            own_id: prefs.own_id,
        }
    }
}

impl From<PrefsSaved> for Prefs {
    fn from(saved: PrefsSaved) -> Self {
        let shares = if saved.shares.is_empty() {
            saved.share.into_iter().collect()
        } else {
            saved.shares
        };
        Self {
            enabled: saved.enabled,
            shares,
            cross_fx: saved.cross_fx,
            sides: saved.sides,
            clipboard: saved.clipboard,
            screen: saved.screen,
            screen_control: saved.screen_control,
            clipboard_with: saved.clipboard_with,
            last_seen: saved.last_seen,
            layout3: saved.layout3,
            phone_rects: saved.phone_rects,
            own_id: saved.own_id,
        }
    }
}

/// El documento `layout3` con `peer` presente: si falta, va pegado al
/// `side` del propio, con el tamaño del propio (es lo que se sabe de él) y
/// centrado en ese borde. Si el propio no está (documento vacío), se parte
/// de un rectángulo nominal en el origen: el servicio siempre lo trae
/// derivado de las pantallas reales, así que esto es solo el respaldo.
fn doc_with_peer_side(doc: &Layout3, this: &str, peer: &str, side: Side) -> Layout3 {
    if doc.devices.iter().any(|d| d.id == peer) {
        return doc.clone();
    }
    let mut doc = doc.clone();
    let own = match doc.devices.iter().find(|d| d.id == this) {
        Some(own) => own.clone(),
        None => {
            let own = DeviceRect { id: this.to_string(), x: 0., y: 0., w: 1920., h: 1080., rot: 0 };
            doc.devices.push(own.clone());
            own
        }
    };
    let (x, y) = match side {
        Side::Right => (own.x + own.w, own.y + (own.h - own.h) / 2.0),
        Side::Left => (own.x - own.w, own.y + (own.h - own.h) / 2.0),
        Side::Bottom => (own.x + (own.w - own.w) / 2.0, own.y + own.h),
        Side::Top => (own.x + (own.w - own.w) / 2.0, own.y - own.h),
    };
    doc.devices.push(DeviceRect { id: peer.to_string(), x, y, w: own.w, h: own.h, rot: 0 });
    doc
}

/// Pone a `peer` a la derecha del propio si no está en el documento: el
/// lugar por defecto al compartir con quien nunca se ubicó en el lienzo.
/// Si ya hay otro en ese lugar, prueba la izquierda, abajo y arriba; con
/// los cuatro ocupados, queda debajo del más bajo de la columna derecha.
/// Nunca dos equipos encimados (uno taparía al otro y no se cruzaría a él).
fn doc_with_peer(doc: &Layout3, this: &str, peer: &str) -> Layout3 {
    if doc.devices.iter().any(|d| d.id == peer) {
        return doc.clone();
    }
    let overlaps = |doc: &Layout3| {
        let Some(new) = doc.devices.iter().find(|d| d.id == peer) else { return false };
        doc.devices.iter().filter(|d| d.id != peer).any(|d| {
            new.x < d.x + d.w - 0.5 && d.x < new.x + new.w - 0.5 && new.y < d.y + d.h - 0.5 && d.y < new.y + new.h - 0.5
        })
    };
    for side in [Side::Right, Side::Left, Side::Bottom, Side::Top] {
        let next = doc_with_peer_side(doc, this, peer, side);
        if !overlaps(&next) {
            return next;
        }
    }
    let mut next = doc_with_peer_side(doc, this, peer, Side::Right);
    let lowest = next
        .devices
        .iter()
        .filter(|d| d.id != peer)
        .map(|d| d.y + d.h)
        .fold(f64::MIN, f64::max);
    if let Some(new) = next.devices.iter_mut().find(|d| d.id == peer) {
        new.y = lowest;
    }
    next
}

/// Prendido salvo que se haya apagado a mano (los `share.json` de antes no
/// traen la clave).
fn cross_fx_default() -> bool {
    true
}

impl Prefs {
    /// De qué lado está `id`, si alguien lo eligió.
    fn side(&self, id: &str) -> Option<Side> {
        self.sides.get(id).map(|p| p.side)
    }

    /// Si `id` puede ver esta pantalla; lo que nunca se eligió se pregunta.
    fn screen_access(&self, id: &str) -> ScreenAccess {
        self.screen.get(id).copied().unwrap_or_default()
    }

    /// Borra todo lo elegido para `id`, también sus permisos de ver y controlar esta
    /// pantalla: si se vuelve a vincular, parte de cero.
    fn forget(&mut self, id: &str) {
        self.sides.remove(id);
        self.clipboard_with.remove(id);
        self.shares.retain(|s| s != id);
        self.layout3.devices.retain(|d| d.id != id);
        self.phone_rects.remove(id);
        self.screen.remove(id);
        self.screen_control.remove(id);
    }

    /// Elige si `id` puede ver esta pantalla. Con `Never` también se le
    /// apaga el control: sin ver, no puede controlar.
    fn set_screen_access(&mut self, id: &str, access: ScreenAccess) {
        self.screen.insert(id.to_string(), access);
        if access == ScreenAccess::Never {
            self.screen_control.remove(id);
        }
    }

    /// En pausa: lo que antes era el interruptor global apagado (el valor
    /// guardado `enabled: Some(false)` se reutiliza tal cual).
    fn paused(&self) -> bool {
        self.enabled == Some(false)
    }

    /// Cuándo estuvo conectado `id` por última vez, si se sabe.
    fn last_seen_at(&self, id: &str) -> Option<SystemTime> {
        self.last_seen.get(id).map(|ms| SystemTime::UNIX_EPOCH + Duration::from_millis(*ms))
    }

    /// Anota que `id` estuvo conectado ahora.
    fn touch_seen(&mut self, id: &str) {
        let ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        self.last_seen.insert(id.to_string(), ms);
    }
}

/// Un aviso para la sección de Ajustes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Info(String),
    Error(String),
    /// Compartir necesita el permiso de Accesibilidad o de Monitoreo de entrada.
    Permission,
}

/// Un equipo vinculado, como lo muestra Ajustes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerRow {
    pub id: String,
    pub name: String,
    pub mac: bool,
    pub connected: bool,
    /// De qué lado de este está; `None` si nadie lo eligió.
    pub side: Option<Side>,
    /// Lo que dice el otro (con una versión anterior, que no se pone de
    /// acuerdo sola) cuando no coincide: de qué lado de este dice estar.
    pub claim: Option<Side>,
    /// Este mouse y teclado se usan en él.
    pub sharing: bool,
    /// El otro anuncia que puede mostrar su pantalla: se le puede pedir verla.
    pub screen: bool,
    /// Si este equipo puede ver la pantalla de este.
    pub screen_access: ScreenAccess,
    /// Si este equipo tiene permiso de controlar la pantalla de este.
    pub screen_control: bool,
    /// El otro entiende «controlar» (con una versión anterior, no).
    pub can_control: bool,
    /// Por dónde va la conexión ahora; `None` sin conexión o si no se sabe.
    pub route: Option<Route>,
    /// La latencia de la conexión (ms), si se midió.
    pub rtt_ms: Option<u32>,
    /// La última vez que estuvo conectado (guardado); `None` si nunca.
    pub last_seen: Option<SystemTime>,
    /// Se está intentando conectar ahora: el punto de estado pulsa.
    pub connecting: bool,
    /// Conectado y con un Atic que sabe recibir reuniones.
    pub migrate: bool,
}

/// Qué pasó hace poco entre este equipo y otro (solo en memoria).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    /// Llegó texto copiado en el otro.
    ClipText,
    /// Llegó una imagen copiada en el otro.
    ClipImage,
    /// Llegaron archivos del otro.
    FilesIn,
    /// Se mandaron archivos al otro.
    FilesOut,
    /// El otro está usando el mouse y el teclado de este.
    ControlledBy,
    /// El otro está viendo esta pantalla.
    WatchedBy,
}

/// Lo que pasó hace poco entre equipos (del más nuevo al más viejo, máximo 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub kind: ActivityKind,
    pub id: String,
    pub name: String,
    /// Extracto de lo copiado (≤ 24 caracteres) o el primer archivo («+N» si
    /// hay más), cuando se sabe.
    pub detail: Option<String>,
    pub at: SystemTime,
}

/// En qué va un envío de archivos (tarjeta del notch, arriba de la actividad).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferState {
    /// Va en curso.
    Running,
    /// Se cortó y se reintenta solo: la barra queda quieta.
    Reconnecting,
    /// Terminó bien: la tarjeta se queda un rato en «listo».
    Done,
    /// Lo canceló alguien.
    Cancelled,
    /// Falló, con su motivo.
    Failed,
}

/// Un envío de archivos en curso o recién terminado, como lo muestra el notch.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    /// El id del envío (`atic_kvm::Event`), para cancelarlo.
    pub xfer: u64,
    /// El otro equipo (su id y su nombre).
    pub id: String,
    pub name: String,
    /// `true`: va hacia el otro; `false`: viene de allá.
    pub outgoing: bool,
    /// Cuántos archivos son.
    pub count: usize,
    /// Bytes totales y ya pasados.
    pub total: u64,
    pub have: u64,
    /// Velocidad de ahora (bytes por segundo); 0 hasta que se mide.
    pub bps: u64,
    pub state: TransferState,
    /// El motivo de la cancelación o la falla, cuando se sabe.
    pub reason: Option<String>,
    /// Cuándo cambió por última vez (al terminar, para que la tarjeta se vaya).
    pub changed: Instant,
    /// La fracción de donde partió la última animación de la barra (`have/total`).
    pub from_fraction: f32,
    /// Cuántos progresos van: cambia la llave de la animación de la barra.
    pub progress_seq: u64,
}

impl Transfer {
    /// Lo que falta por pasar, en 0..1 (sin total conocido, 0; terminado, 1).
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return if self.state == TransferState::Done { 1.0 } else { 0.0 };
        }
        (self.have.min(self.total) as f32) / (self.total as f32)
    }
}

/// Un arrastre de archivos está en el borde, listo para soltar («Suelta para
/// mandar N archivos a X»): lo dice el tab y, si el notch está abierto, él.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragHint {
    /// El equipo destino (su id): para ubicar su lado en el borde.
    pub id: String,
    pub name: String,
    pub count: usize,
}

/// De qué tipo es una entrada del historial del portapapeles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipViewKind {
    Text,
    Image,
    Files,
    Other,
}

/// Una entrada del historial del portapapeles, como la muestra el notch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipEntryRow {
    /// El id de la entrada, para volver a copiarla.
    pub seq: u64,
    /// De qué equipo vino; `None` si se copió aquí.
    pub from_name: Option<String>,
    pub kind: ClipViewKind,
    /// Cuánto pesa, en bytes.
    pub size: u64,
    /// Una línea de muestra (sin saltos de línea).
    pub preview: String,
    pub at: SystemTime,
    /// Llegó a algún otro equipo.
    pub delivered: bool,
    /// Se puede volver a copiar.
    pub can_recopy: bool,
}

/// El último acercamiento de un cursor ajeno al borde de este equipo: el
/// cursor de `id` va hacia el borde `side`; `along` (0 a 1) dice por dónde
/// y `near` (0 a 1) qué tan cerca está (0 = apagar el aviso). Lo dibuja
/// `cross_overlay.rs`.
#[derive(Clone, Debug, PartialEq)]
pub struct ApproachNow {
    pub id: String,
    pub side: Side,
    pub along: f64,
    pub near: f32,
    pub at: Instant,
}

/// Un equipo vinculado pide ver esta pantalla y se espera la respuesta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenAsk {
    pub ask: u64,
    pub id: String,
    pub name: String,
    /// Si pide controlarla (o ya tiene permiso): el pedido dice «ver y controlar».
    pub control: bool,
    /// Pide compartir el portapapeles, y nada de la pantalla.
    pub clipboard: bool,
}

impl ScreenAsk {
    /// «Solo ver» sirve si todavía no mira: a quien ya está mirando se le rechaza y sigue igual.
    pub fn can_view_only(&self) -> bool {
        self.control && self.ask < OWN_ASKS
    }

    /// El título y la explicación del pedido.
    pub fn texts(&self) -> (String, &'static str) {
        let (title, hint) = if self.clipboard {
            ("pill.screen.askTitleClipboard", "pill.screen.askHintClipboard")
        } else if self.control {
            ("pill.screen.askTitleControl", "pill.screen.askHintControl")
        } else {
            ("pill.screen.askTitle", "pill.screen.askHint")
        };
        (tf(title, &[("name", &self.name)]), t(hint))
    }
}

/// Alguien que mira esta pantalla ahora y lo que tiene permitido, para dárselo o quitárselo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watcher {
    pub id: String,
    pub name: String,
    pub control: bool,
    pub clipboard: bool,
}

/// Lo que se le contesta a un [`ScreenAsk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenAnswer {
    Refuse,
    /// Que mire, sin controlar.
    ViewOnly,
    /// Lo que pide, solo por esta vez.
    Allow,
    /// Lo que pide, ahora y sin volver a preguntar.
    Always,
}

/// Si este equipo atiende a otro que pida vincularse, como lo muestra Ajustes.
/// En minutos, hacia arriba: «queda 1 min» hasta que se cierra.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PairWindow {
    #[default]
    Closed,
    Open { minutes: u64 },
    /// Hubo varios intentos fallidos: no se atiende a nadie por un rato.
    Locked { minutes: u64 },
}

impl From<PairingState> for PairWindow {
    fn from(state: PairingState) -> Self {
        let minutes = |left: Duration| (left.as_millis() as u64).div_ceil(60_000).max(1);
        match state {
            PairingState::Closed => Self::Closed,
            PairingState::Open(left) => Self::Open { minutes: minutes(left) },
            PairingState::Locked(left) => Self::Locked { minutes: minutes(left) },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// El interruptor de la sección.
    pub enabled: bool,
    /// «Pausar»: todo cortado (lo que antes hacía el interruptor apagado).
    pub paused: bool,
    pub running: bool,
    pub starting: bool,
    /// El id de este equipo (para vincular sin la búsqueda).
    pub id: String,
    /// El nombre de este equipo como lo ven los otros.
    pub this_name: String,
    pub peers: Vec<PeerRow>,
    pub clipboard: bool,
    /// El efecto al cruzar (borde que respira y anillo del control).
    pub cross_fx: bool,
    /// Otro equipo quiere vincularse: su nombre y el código que hay que mostrar aquí.
    pub pair_code: Option<(String, String)>,
    /// Si se atiende a un equipo que pida vincularse con este.
    pub pair_window: PairWindow,
    /// El código corto vigente para vincular desde otra red, si se está
    /// esperando un vínculo.
    pub invite_code: Option<String>,
    /// Vinculando con otro: su nombre y si ya hay que escribir su código.
    pub pairing: Option<(String, bool)>,
    /// Resolviendo un código corto en el directorio (todavía no se sabe el id).
    pub resolving: Option<String>,
    pub searching: bool,
    /// Lo que encontró la última búsqueda (id y nombre), sin los ya vinculados.
    pub nearby: Option<Vec<(String, String)>>,
    pub notice: Option<Notice>,
    /// El cursor de este equipo anda en otro (su nombre).
    pub away: Option<String>,
    /// El mouse de otro equipo anda en este (su nombre).
    pub controlled: Option<String>,
    /// Lo último que pasaron otros equipos, del más nuevo al más viejo.
    pub received: Vec<ReceivedFile>,
    /// Llegó algo hace poco: el notch lo muestra resaltado arriba.
    pub received_fresh: bool,
    /// Lo que pasó hace poco entre equipos, del más nuevo al más viejo.
    pub activity: Vec<Activity>,
    /// El último cruce del cursor, con el punto exacto (para el efecto).
    pub crossed: Option<Crossed>,
    /// El último vuelo hacia la pill (`file_fly.rs`): lado y altura de
    /// origen, formato, cuántos y cuándo. Lo mira `file_fly::sync`.
    pub received_fly: Option<FlyEvent>,
    /// Pedidos de ver esta pantalla que esperan respuesta, el más viejo primero.
    pub screen_asks: Vec<ScreenAsk>,
    /// Quiénes miran esta pantalla y qué tienen permitido.
    pub watchers: Vec<Watcher>,
    /// Quiénes están viendo esta pantalla ahora (sus nombres, sin repetir).
    pub watched_by: Vec<String>,
    /// Quién controla esta pantalla ahora: su nombre y si está en pausa
    /// (porque el dueño está usando su equipo).
    pub controlled_by: Option<(String, bool)>,
    /// Los envíos de archivos en curso o recién terminados, del más viejo al más nuevo.
    pub transfers: Vec<Transfer>,
    /// El historial del portapapeles compartido, del más nuevo al más viejo (máx. 5).
    pub clip_history: Vec<ClipEntryRow>,
    /// Hay un arrastre de archivos en el borde, listo para soltar.
    pub drag_hint: Option<DragHint>,
    /// Una entrada del historial se está volviendo a copiar ahora (en segundo
    /// plano): su fila se muestra apretada apenas se toca, antes del aviso.
    pub clip_recopying: Option<u64>,
    /// El traspaso de reuniones a la vista (`migrate.rs`).
    pub migration: Option<crate::migrate::View>,
}

/// Dónde y cuándo cruzó el cursor por última vez: sale del aviso de kvm justo
/// después de `Away` o `Controlled`. `seq` cambia en cada cruce, aunque sea por
/// el mismo lado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crossed {
    pub seq: u64,
    /// Entró a este equipo (si no, salió de él).
    pub arrival: bool,
    pub side: Side,
    /// La altura sobre el borde, en milésimas del largo (0 a 1000).
    pub along_permille: u16,
    pub at: Instant,
    /// El otro equipo del cruce es un Mac (para el color del efecto).
    pub mac: bool,
}

/// En qué anda todo, en una frase: lo primero del vistazo de la tira.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Headline {
    Off,
    Starting,
    /// Prendido y sin equipos vinculados.
    NoPeers,
    /// Hay vinculados, pero ninguno conectado.
    Offline,
    Connected(String),
    /// El cursor de este anda en ese.
    Away(String),
    /// Ese está usando el mouse y teclado de este.
    Controlled(String),
}

impl Status {
    /// Lo que más importa primero: dónde anda el cursor y, si no, con quién
    /// hay conexión (con el que se comparte, si está).
    pub fn headline(&self) -> Headline {
        if self.paused || !self.enabled {
            return Headline::Off;
        }
        if !self.running {
            return Headline::Starting;
        }
        if self.peers.is_empty() {
            return Headline::NoPeers;
        }
        if let Some(name) = &self.away {
            return Headline::Away(name.clone());
        }
        if let Some(name) = &self.controlled {
            return Headline::Controlled(name.clone());
        }
        let connected = self.peers.iter().filter(|p| p.connected);
        match connected.clone().find(|p| p.sharing).or_else(|| connected.clone().next()) {
            Some(peer) => Headline::Connected(peer.name.clone()),
            None => Headline::Offline,
        }
    }
}

struct Running {
    rt: tokio::runtime::Runtime,
    service: Arc<Service>,
}

struct Pairing {
    id: EndpointId,
    name: String,
    /// El otro ya muestra su código: falta escribirlo.
    asking: bool,
    code: Option<oneshot::Sender<String>>,
    task: Option<tokio::task::AbortHandle>,
}

/// Resolviendo un código corto en el directorio: todavía no se sabe el id.
struct Resolving {
    code: String,
    task: Option<tokio::task::AbortHandle>,
    /// La vuelta de `pair_gen` en que empezó: si algo la abortó y resolvió
    /// igual, no arranca el vínculo.
    gen: u64,
}

#[derive(Default)]
struct State {
    /// El código para mostrar y cuándo llegó (vence en `CODE_VALID`).
    pair_code: Option<(String, String, Instant)>,
    pairing: Option<Pairing>,
    /// Resolviendo un código corto en el directorio.
    resolving: Option<Resolving>,
    /// Cuántas veces se empezó a vincular o a resolver: cada intento nuevo
    /// invalida al anterior, aunque su tarea siga corriendo.
    pair_gen: u64,
    searching: bool,
    nearby: Option<Vec<(String, String)>>,
    notice: Option<Notice>,
    live: Live,
    /// Lo último que pasaron otros equipos (`received.json` en disco).
    received: Vec<ReceivedFile>,
    /// Cuándo llegó lo último (para resaltar la entrada nueva un rato).
    files_at: Option<Instant>,
    /// El último vuelo hacia la pill y cuántos van (`FlyEvent::seq`).
    fly: Option<FlyEvent>,
    fly_seq: u64,
    /// Pedidos de ver esta pantalla en espera, con cuándo llegaron (vencen a
    /// los `SCREEN_ASK_TIMEOUT`).
    screen_asks: Vec<(ScreenAsk, Instant)>,
    /// Quiénes pidieron controlar y todavía no llega su pedido de ver (van por conexiones
    /// distintas, en cualquier orden).
    control_wanted: BTreeMap<EndpointId, Instant>,
    /// Quiénes miran esta pantalla ahora, por pedido: pregunta → (equipo, nombre).
    watching: BTreeMap<u64, (EndpointId, String)>,
    /// Quién controla esta pantalla ahora: equipo, nombre y si está en pausa.
    controlled_by: Option<(EndpointId, String, bool)>,
    /// Lo que pasó hace poco entre equipos, del más nuevo al más viejo (máx. 5).
    activity: Vec<Activity>,
    /// Los equipos que se están intentando conectar ahora (por su id).
    connecting: BTreeSet<String>,
    /// El último acercamiento de un cursor ajeno al borde de este equipo.
    approach: Option<ApproachNow>,
    /// Los envíos de archivos en curso o recién terminados, del más viejo al más nuevo.
    transfers: Vec<Transfer>,
    /// El historial del portapapeles, del más nuevo al más viejo (máx. 5).
    clip: Vec<ClipEntryRow>,
    /// La entrada que se está recopiendo en segundo plano, si hay una.
    clip_recopying: Option<u64>,
}

/// Anota `activity` al principio de la lista (lo más nuevo primero, máximo 5).
fn push_activity(list: &mut Vec<Activity>, activity: Activity) {
    list.insert(0, activity);
    list.truncate(5);
}

/// Una actividad de ahora, con el equipo `id` (como lo ven los otros, `name`).
fn activity_now(kind: ActivityKind, id: &str, name: &str, detail: Option<String>) -> Activity {
    Activity { kind, id: id.to_string(), name: name.to_string(), detail, at: SystemTime::now() }
}

/// El detalle de unos archivos que llegaron: el nombre del primero, y «+N»
/// si hay más. Sin archivos (o sin nombre que mostrar), nada.
fn file_detail(paths: &[PathBuf]) -> Option<String> {
    let first = paths.first()?;
    let name = first.file_name()?.to_string_lossy().into_owned();
    let extra = paths.len() - 1;
    Some(if extra > 0 { format!("{name} +{extra}") } else { name })
}

/// Cuánto se queda la tarjeta en «listo» antes de pasar a la actividad.
const TRANSFER_DONE_FOR: Duration = Duration::from_secs(3);
/// Cuánto se queda la tarjeta de una cancelación o una falla, con su motivo.
const TRANSFER_BAD_FOR: Duration = Duration::from_secs(6);

/// Si la tarjeta de `t` ya cumplió su rato y se va. En curso y reconectando
/// no se vencen solas.
fn transfer_expired(t: &Transfer, now: Instant) -> bool {
    let limit = match t.state {
        TransferState::Done => TRANSFER_DONE_FOR,
        TransferState::Cancelled | TransferState::Failed => TRANSFER_BAD_FOR,
        TransferState::Running | TransferState::Reconnecting => return false,
    };
    now.saturating_duration_since(t.changed) >= limit
}

/// Anota el comienzo (o la reanudación) de un envío: si ya estaba, sigue con
/// lo que llevaba; si no, entra al final de la lista.
fn transfer_start(
    list: &mut Vec<Transfer>,
    xfer: u64,
    id: &str,
    name: &str,
    outgoing: bool,
    count: usize,
    bytes: u64,
    now: Instant,
) {
    if let Some(t) = list.iter_mut().find(|t| t.xfer == xfer) {
        // Un envío ya terminado no vuelve: el reanude llega con el mismo id
        // solo para uno en curso o en pausa (el entrante lo reusa el servicio).
        if matches!(t.state, TransferState::Done | TransferState::Cancelled | TransferState::Failed) {
            return;
        }
        t.name = name.to_string();
        t.outgoing = outgoing;
        t.count = count;
        t.total = bytes;
        t.state = TransferState::Running;
        t.reason = None;
        t.changed = now;
        // La barra sigue donde iba (`have` no se toca): la próxima animación
        // parte de la fracción actual, no de cero ni de un paso atrás.
        t.from_fraction = t.fraction();
        t.progress_seq += 1;
        return;
    }
    list.push(Transfer {
        xfer,
        id: id.to_string(),
        name: name.to_string(),
        outgoing,
        count,
        total: bytes,
        have: 0,
        bps: 0,
        state: TransferState::Running,
        reason: None,
        changed: now,
        from_fraction: 0.0,
        progress_seq: 0,
    });
}

/// Anota un progreso: la barra anima desde la fracción anterior a la nueva.
/// Si el envío no se conocía (llegó desordenado), entra con lo que se sabe.
fn transfer_progress(list: &mut Vec<Transfer>, xfer: u64, outgoing: bool, have: u64, total: u64, bps: u64, now: Instant) {
    let Some(t) = list.iter_mut().find(|t| t.xfer == xfer) else {
        list.push(Transfer {
            xfer,
            id: String::new(),
            name: String::new(),
            outgoing,
            count: 0,
            total,
            have,
            bps,
            state: TransferState::Running,
            reason: None,
            changed: now,
            from_fraction: 0.0,
            progress_seq: 1,
        });
        return;
    };
    // Un envío ya terminado no vuelve atrás con un progreso tardío.
    if matches!(t.state, TransferState::Done | TransferState::Cancelled | TransferState::Failed) {
        return;
    }
    t.from_fraction = t.fraction();
    t.have = have;
    t.total = total;
    t.bps = bps;
    t.state = TransferState::Running;
    t.reason = None;
    t.changed = now;
    t.progress_seq += 1;
}

/// Anota que un envío se cortó y se está reintentando solo.
fn transfer_pause(list: &mut Vec<Transfer>, xfer: u64, now: Instant) {
    if let Some(t) = list.iter_mut().find(|t| t.xfer == xfer) {
        if t.state == TransferState::Running {
            t.state = TransferState::Reconnecting;
            t.changed = now;
        }
    }
}

/// Anota el término de un envío. Devuelve la tarjeta como quedó, si estaba.
/// Bien terminado, la barra llega al 100 % animando desde donde iba.
fn transfer_finish(list: &mut Vec<Transfer>, xfer: u64, state: TransferState, reason: Option<String>, now: Instant) -> Option<Transfer> {
    let t = list.iter_mut().find(|t| t.xfer == xfer)?;
    t.from_fraction = t.fraction();
    if state == TransferState::Done && t.total > 0 {
        t.have = t.total;
    }
    t.state = state;
    t.reason = reason;
    t.changed = now;
    t.progress_seq += 1;
    Some(t.clone())
}

/// Un aviso de actividad que entra cuando la tarjeta termina de mostrarse
/// («listo», 3 s): la tarjeta pasa a ser la fila de actividad.
fn push_activity_later(kind: ActivityKind, id: String, name: String, detail: Option<String>) {
    tokio::spawn(async move {
        tokio::time::sleep(TRANSFER_DONE_FOR).await;
        let mut state = STATE.lock_or_recover();
        push_activity(&mut state.activity, Activity { kind, id, name, detail, at: SystemTime::now() });
    });
}

/// `size` bytes en MB con un decimal, con la coma o el punto según el idioma.
pub fn mb_text(size: usize) -> String {
    decimal_text(size as f64 / (1024.0 * 1024.0))
}

pub(crate) fn decimal_text(value: f64) -> String {
    let text = format!("{value:.1}");
    if english() {
        text
    } else {
        text.replace('.', ",")
    }
}

/// La velocidad de un envío: «12,3 MB/s» (con coma en español, punto en inglés).
pub fn speed_text(bps: u64) -> String {
    if bps >= 1024 * 1024 {
        format!("{} MB/s", decimal_text(bps as f64 / (1024.0 * 1024.0)))
    } else if bps >= 1024 {
        format!("{} KB/s", decimal_text(bps as f64 / 1024.0))
    } else {
        format!("{bps} B/s")
    }
}

/// Lo que falta, en palabras cortas: «quedan 2 min». Sin velocidad medida o
/// sin nada que falte, nada (la tarjeta dice «calculando…»).
pub fn eta_text(t: &Transfer) -> Option<String> {
    eta_for(t.have, t.total, t.bps)
}

/// Como [`eta_text`], para lo que no es un envío de la lista (el traspaso de reuniones).
pub fn eta_for(have: u64, total: u64, bps: u64) -> Option<String> {
    if bps == 0 || have >= total {
        return None;
    }
    let secs = (total - have).div_ceil(bps);
    let (one, many, n) = if secs < 60 {
        ("pill.devices.panel.xferEtaSecond", "pill.devices.panel.xferEtaSeconds", secs)
    } else if secs < 3_600 {
        ("pill.devices.panel.xferEtaMinute", "pill.devices.panel.xferEtaMinutes", secs.div_ceil(60))
    } else {
        ("pill.devices.panel.xferEtaHour", "pill.devices.panel.xferEtaHours", secs.div_ceil(3_600))
    };
    Some(tf(if n == 1 { one } else { many }, &[("n", &n)]))
}

/// Una entrada del historial del crate, como la guarda la pill: el equipo que
/// la mandó por su nombre y la muestra en una sola línea.
fn clip_row_of(entry: &atic_kvm::ClipEntry) -> ClipEntryRow {
    let preview: String = entry
        .preview
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        .collect();
    ClipEntryRow {
        seq: entry.seq,
        from_name: entry.from.as_ref().map(|(_, name)| name.clone()),
        kind: match entry.kind {
            atic_kvm::ClipItemKind::Text => ClipViewKind::Text,
            atic_kvm::ClipItemKind::Image => ClipViewKind::Image,
            atic_kvm::ClipItemKind::Files => ClipViewKind::Files,
            atic_kvm::ClipItemKind::Other => ClipViewKind::Other,
        },
        size: entry.size,
        preview: preview.trim().to_string(),
        at: entry.at,
        delivered: !entry.delivered_to.is_empty(),
        can_recopy: entry.can_recopy,
    }
}

/// Los avisos cortos del tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NoteKind {
    Connected,
    Disconnected,
    Text,
    Image,
    /// Se están yendo archivos al otro.
    Sending,
    /// Llegaron archivos del otro a Descargas (arrastrados o mandados).
    Downloaded,
    /// Llegaron archivos copiados en el otro: listos para pegar.
    FilesReady,
    FilesFailed,
    /// Lo copiado (texto) pasa del tope: no se envió.
    ClipTextTooBig,
    /// La imagen copiada pasa del tope: no se envió.
    ClipImageTooBig,
    /// Los archivos copiados pasan del tope: hay que arrastrarlos al borde.
    ClipFilesTooBig,
    /// El otro está usando su equipo: el cursor de este volvió aquí.
    ReturnedLocal,
    /// El otro está en uso: el cursor de este no pudo entrar.
    Busy,
    /// No se puede usar el otro: el cursor de este volvió aquí.
    ReturnedBlocked,
    /// Se cortó la conexión con el otro: el cursor de este volvió aquí.
    ReturnedLost,
    /// El dueño de este equipo tomó su mouse: lo que controlaba el otro se fue.
    Reclaimed,
}

/// Un aviso corto: qué, de quién, cuántos archivos y dónde quedaron (para
/// mostrarlos en su carpeta con un clic en el tab).
#[derive(Clone, Debug)]
struct Said {
    kind: NoteKind,
    name: String,
    count: usize,
    path: Option<PathBuf>,
    /// Lo que falta para decirlo entero: el motivo de una falla o el peso
    /// (en MB) de lo copiado que no cabe.
    detail: String,
}

impl Said {
    fn new(kind: NoteKind, name: &str) -> Self {
        Self { kind, name: name.to_string(), count: 0, path: None, detail: String::new() }
    }
}

/// Lo que dice el tab: dónde anda el cursor y el último aviso corto.
#[derive(Default)]
struct Live {
    /// El cursor de este equipo está en el otro (id y nombre).
    away: Option<(EndpointId, String)>,
    /// El mouse del otro está en este.
    controlled: Option<(EndpointId, String)>,
    /// El aviso a la vista, de quién y desde cuándo.
    note: Option<(Said, Instant)>,
    /// Cuándo se avisó por última vez cada cosa de cada equipo.
    said: HashMap<(EndpointId, NoteKind), Instant>,
    /// Lo copiado en el otro mientras el cursor estaba allá: se avisa al volver
    /// (solo lo último).
    copied_away: Option<(EndpointId, Said)>,
    /// El último cruce del cursor y cuántos van (`Crossed::seq`).
    crossed: Option<Crossed>,
    crossings: u64,
    /// El nombre del otro equipo del último cruce (de dónde viene o a dónde va).
    crossed_peer: String,
    /// Un arrastre de archivos está en el borde de este equipo, listo para
    /// soltar: a quién y cuántos. Manda sobre el resto del tab.
    drag: Option<(EndpointId, String, usize)>,
}

impl Live {
    /// Avisa, salvo que lo mismo del mismo equipo se haya dicho hace poco.
    fn note(&mut self, id: EndpointId, name: &str, kind: NoteKind, now: Instant) {
        self.say(id, Said::new(kind, name), now);
    }

    fn say(&mut self, id: EndpointId, said: Said, now: Instant) {
        if self.said.get(&(id, said.kind)).is_some_and(|at| now.duration_since(*at) < NOTE_QUIET) {
            return;
        }
        self.said.insert((id, said.kind), now);
        self.note = Some((said, now));
    }

    /// Lo que llega del otro: con el cursor allá no se ve el tab, así que se
    /// dice al volver (solo lo último).
    fn arrived(&mut self, id: EndpointId, said: Said, now: Instant) {
        if self.away.is_some() {
            self.copied_away = Some((id, said));
        } else {
            self.say(id, said, now);
        }
    }

    /// El aviso a la vista, si sigue.
    fn showing(&self, now: Instant) -> Option<&Said> {
        self.note.as_ref().filter(|(_, at)| now.duration_since(*at) < NOTE_FOR).map(|(said, _)| said)
    }

    fn event(&mut self, event: &Event, now: Instant) {
        match event {
            Event::Connected { id, name } => self.note(*id, name, NoteKind::Connected, now),
            Event::Disconnected { id, name } => {
                // Se cortó: el cursor ya no anda allá ni el suyo aquí.
                if self.away.as_ref().is_some_and(|(away, _)| away == id) {
                    self.away = None;
                }
                if self.controlled.as_ref().is_some_and(|(by, _)| by == id) {
                    self.controlled = None;
                }
                if self.drag.as_ref().is_some_and(|(dragged, _, _)| dragged == id) {
                    self.drag = None;
                }
                self.note(*id, name, NoteKind::Disconnected, now);
                CROSS_DIRTY.store(true, Ordering::SeqCst);
            }
            Event::Crossed { arrival, side, along } => {
                self.crossings += 1;
                // El otro equipo es al que se fue el cursor o el que lo controla.
                self.crossed_peer = self.away.as_ref().or(self.controlled.as_ref()).map(|(_, name)| name.clone()).unwrap_or_default();
                self.crossed = Some(Crossed {
                    seq: self.crossings,
                    arrival: *arrival,
                    side: *side,
                    along_permille: (along.clamp(0.0, 1.0) * 1000.0).round() as u16,
                    at: now,
                    mac: true,
                });
            }
            Event::Away { id, name } => self.away = Some((*id, name.clone())),
            Event::Home => {
                self.away = None;
                if let Some((id, said)) = self.copied_away.take() {
                    self.say(id, said, now);
                }
            }
            Event::Controlled { id, name, on } => {
                if *on {
                    self.controlled = Some((*id, name.clone()));
                } else if self.controlled.as_ref().is_some_and(|(by, _)| by == id) {
                    self.controlled = None;
                }
            }
            Event::Returned { id, name, reason } => {
                // El cursor de este volvió (o no pudo entrar): ya no anda allá.
                if self.away.as_ref().is_some_and(|(away, _)| away == id) {
                    self.away = None;
                }
                CROSS_DIRTY.store(true, Ordering::SeqCst);
                // Shortcut, Shake y Button no avisan: lo hizo el propio usuario.
                // Los demás van con `note` directo (no esperan a volver como lo
                // copiado): se dicen apenas llegan, con el `Home` o justo después.
                let kind = match *reason {
                    ReturnReason::LocalUse => Some(NoteKind::ReturnedLocal),
                    ReturnReason::Busy => Some(NoteKind::Busy),
                    ReturnReason::Blocked => Some(NoteKind::ReturnedBlocked),
                    ReturnReason::ConnectionLost => Some(NoteKind::ReturnedLost),
                    ReturnReason::Shortcut | ReturnReason::Shake | ReturnReason::Button => None,
                };
                if let Some(kind) = kind {
                    self.note(*id, name, kind, now);
                }
            }
            Event::Reclaimed { id, name } => {
                // El dueño de este equipo tomó su mouse: el del otro se fue.
                if self.controlled.as_ref().is_some_and(|(by, _)| by == id) {
                    self.controlled = None;
                }
                CROSS_DIRTY.store(true, Ordering::SeqCst);
                self.note(*id, name, NoteKind::Reclaimed, now);
            }
            Event::Clipboard { id, name, image } => {
                let kind = if *image { NoteKind::Image } else { NoteKind::Text };
                self.arrived(*id, Said::new(kind, name), now);
            }
            Event::FilesSending { id, name, count, .. } => {
                self.say(*id, Said { count: *count, ..Said::new(NoteKind::Sending, name) }, now);
            }
            Event::FilesReceived { id, name, paths, purpose, .. } => {
                let kind = match purpose {
                    Purpose::Drop => NoteKind::Downloaded,
                    Purpose::Clipboard => NoteKind::FilesReady,
                    // Las reuniones que se traspasan tienen su propia tarjeta.
                    Purpose::Migration => return,
                };
                let said = Said { count: paths.len(), path: paths.first().cloned(), ..Said::new(kind, name) };
                self.arrived(*id, said, now);
            }
            // Sin de quién: se dice siempre (pasa poco y hay que saberlo).
            Event::FilesFailed { reason, .. } => {
                self.note = Some((Said { detail: reason.clone(), ..Said::new(NoteKind::FilesFailed, "") }, now))
            }
            // Lo copiado pasa del tope: el tab lo dice con su peso (los
            // archivos, que se mandan arrastrándolos al borde).
            Event::ClipboardTooBig { kind, size } => {
                let kind = match kind {
                    atic_kvm::ClipKind::Text => NoteKind::ClipTextTooBig,
                    atic_kvm::ClipKind::Image => NoteKind::ClipImageTooBig,
                    atic_kvm::ClipKind::Files => NoteKind::ClipFilesTooBig,
                };
                self.note = Some((Said { detail: mb_text(*size), ..Said::new(kind, "") }, now));
            }
            Event::DragArmed { id, name, count } => self.drag = Some((*id, name.clone(), *count)),
            Event::DragDisarmed => self.drag = None,
            _ => {}
        }
    }

    /// El texto del tab y el color de su punto. Un arrastre en el borde va
    /// primero (hay que soltarlo ahora); después, un aviso a la vista y dónde
    /// anda el cursor.
    fn tab(&self, now: Instant) -> Option<(String, u32)> {
        if let Some((_, name, count)) = &self.drag {
            let key = if *count <= 1 {
                "pill.devices.panel.xferDragOne"
            } else {
                "pill.devices.panel.xferDrag"
            };
            return Some((tf(key, &[("name", &short_name(name)), ("count", count)]), TAB_BLUE));
        }
        if let Some(said) = self.showing(now) {
            // Una falla con motivo se dice con el motivo.
            if said.kind == NoteKind::FilesFailed && !said.detail.is_empty() {
                return Some((tf("pill.kvm.tabFilesFailedReason", &[("reason", &said.detail)]), TAB_RED));
            }
            let name = short_name(&said.name);
            let one = said.count <= 1;
            let (key, color) = match said.kind {
                NoteKind::Connected => ("pill.kvm.tabConnected", TAB_GREEN),
                NoteKind::Disconnected => ("pill.kvm.tabDisconnected", TAB_GRAY),
                NoteKind::Text => ("pill.kvm.tabText", TAB_GREEN),
                NoteKind::Image => ("pill.kvm.tabImage", TAB_GREEN),
                NoteKind::Sending if one => ("pill.kvm.tabSendingOne", TAB_BLUE),
                NoteKind::Sending => ("pill.kvm.tabSending", TAB_BLUE),
                NoteKind::Downloaded if one => ("pill.kvm.tabDownloadedOne", TAB_GREEN),
                NoteKind::Downloaded => ("pill.kvm.tabDownloaded", TAB_GREEN),
                NoteKind::FilesReady if one => ("pill.kvm.tabFilesReadyOne", TAB_GREEN),
                NoteKind::FilesReady => ("pill.kvm.tabFilesReady", TAB_GREEN),
                NoteKind::FilesFailed => ("pill.kvm.tabFilesFailed", TAB_RED),
                NoteKind::ClipTextTooBig => ("pill.kvm.tabClipTooBigText", TAB_RED),
                NoteKind::ClipImageTooBig => ("pill.kvm.tabClipTooBigImage", TAB_RED),
                NoteKind::ClipFilesTooBig => ("pill.kvm.tabClipTooBigFiles", TAB_RED),
                NoteKind::ReturnedLocal => ("pill.kvm.tabReturnedLocal", TAB_BLUE),
                NoteKind::Busy => ("pill.kvm.tabBusy", TAB_GRAY),
                NoteKind::ReturnedBlocked => ("pill.kvm.tabReturnedBlocked", TAB_RED),
                NoteKind::ReturnedLost => ("pill.kvm.tabReturnedLost", TAB_GRAY),
                NoteKind::Reclaimed => ("pill.kvm.tabReclaimed", TAB_BLUE),
            };
            return Some((
                tf(key, &[("name", &name), ("count", &said.count), ("size", &said.detail)]),
                color,
            ));
        }
        if let Some((_, name)) = &self.away {
            return Some((tf("pill.kvm.tabAway", &[("name", &short_name(name))]), TAB_BLUE));
        }
        self.controlled.as_ref().map(|(_, name)| (tf("pill.kvm.tabControlled", &[("name", &short_name(name))]), TAB_BLUE))
    }
}

/// El nombre cortado para el tab: «LENOVOIDEAPA…».
fn short_name(name: &str) -> String {
    let name = name.trim();
    if name.chars().count() <= TAB_NAME {
        return name.to_string();
    }
    let cut: String = name.chars().take(TAB_NAME - 1).collect();
    format!("{}…", cut.trim_end())
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
/// Arrancando (abrir la conexión tarda un poco): no se arranca dos veces.
static STARTING: AtomicBool = AtomicBool::new(false);
static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    // La lista sobrevive a reiniciar la pill (lo que ya no existe se poda).
    let mut state = State::default();
    if let Some(dir) = dir() {
        state.received = received_files::load(&dir);
    }
    Mutex::new(state)
});
/// Llegó un código para mostrar: la pill abre el notch en Computadores.
static PAIR_CODE_NEW: AtomicBool = AtomicBool::new(false);
/// Un equipo vinculado pide ver esta pantalla: la pill abre Computadores
/// para responder el pedido.
static SCREEN_ASK_NEW: AtomicBool = AtomicBool::new(false);
/// Llegó algo arrastrado al borde: la pill abre el notch en Computadores.
/// Lo copiado para pegar no lo prende (basta el aviso del tab).
static FILES_NEW: AtomicBool = AtomicBool::new(false);
/// El usuario acaba de prender la sección: al arrancar, se abre el vínculo.
static PAIR_ON_START: AtomicBool = AtomicBool::new(false);
/// Si este equipo puede controlar la pantalla de cada otro (por su id), como
/// va avisando el crate: el visor lo lee en su sondeo (`screen_control_state`).
static SCREEN_CONTROL_STATES: LazyLock<Mutex<BTreeMap<String, ControlState>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));
/// `share.json` se lee y se escribe de a uno.
static PREFS: Mutex<()> = Mutex::new(());

/// El nombre de este equipo sin el servicio arriba (el que ven los otros es
/// el que se le dio al arrancar). Se calcula una vez: en macOS pregunta con
/// un proceso (`phone::computer_name`) y `status()` se lee seguido.
fn own_name() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| crate::phone::computer_name().unwrap_or_else(|| t("pill.kvm.thisComputer").to_string())).clone()
}

fn dir() -> Option<PathBuf> {
    Some(AppDirs::new().ok()?.data_dir().join("kvm"))
}

fn load_prefs() -> Prefs {
    dir()
        .and_then(|dir| std::fs::read(dir.join("share.json")).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Lee, cambia y guarda `share.json`; devuelve cómo quedó.
fn edit_prefs(apply: impl FnOnce(&mut Prefs)) -> Prefs {
    let _guard = PREFS.lock_or_recover();
    let mut prefs = load_prefs();
    apply(&mut prefs);
    if let Some(dir) = dir() {
        let _ = std::fs::create_dir_all(&dir);
        match serde_json::to_string_pretty(&prefs) {
            Ok(json) => {
                if let Err(error) = atic_core::write_atomic_str(&dir.join("share.json"), &json) {
                    tracing::warn!(%error, "computadores: no se pudo guardar share.json");
                }
            }
            Err(error) => tracing::warn!(%error, "computadores: share.json"),
        }
    }
    prefs
}

/// Si ya hay equipos vinculados (`peers.json` del servicio), sin abrir la conexión.
fn has_peers() -> bool {
    #[derive(Deserialize)]
    struct PeerFile {
        #[serde(default)]
        peers: BTreeMap<String, serde_json::Value>,
    }
    dir()
        .and_then(|dir| std::fs::read(dir.join("peers.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<PeerFile>(&bytes).ok())
        .is_some_and(|file| !file.peers.is_empty())
}

/// Al abrir la pill: prende el servicio si ya hay equipos vinculados y no se apagó.
pub fn start() {
    let prefs = load_prefs();
    let wanted = match prefs.enabled {
        Some(on) => on,
        // La de desarrollo no se prende sola: la instalada usa la misma identidad.
        None => !crate::dev::on() && has_peers(),
    };
    // Con solo un celular y «Pasar el mouse al celular» prendido el servicio
    // también arranca (sin esto, a nadie sin equipos kvm se le prendía
    // nada). En pausa no: pausar corta todo, también el cruce al celular.
    let wanted = wanted || (!prefs.paused() && crate::phone::cursor_wanted());
    if wanted {
        launch();
    }
}

/// Prende el servicio para el puente del celular (`phone_cursor.rs`), si
/// no está arriba ni arrancando y esta sección no está en pausa. Sin la
/// opción del celular nadie llama a esto: para quien no la prende, nada
/// cambia.
pub(crate) fn ensure_started_for_phone() {
    if load_prefs().paused() {
        return;
    }
    launch();
}

/// Copia del servicio, sin retener `RUNNING` (para el puente del celular:
/// los dos `RUNNING` jamás se tienen tomados a la vez). Va con su runtime:
/// poner un virtual instala el gancho, que lanza tareas, y hay que entrar a
/// él porque el puente corre en el hilo de la ventana o en el del celular.
pub(crate) fn service_handle() -> Option<(Arc<Service>, tokio::runtime::Handle)> {
    RUNNING.lock_or_recover().as_ref().map(|running| (running.service.clone(), running.rt.handle().clone()))
}

/// Si Computadores está en pausa: el mouse tampoco cruza al celular.
pub(crate) fn is_paused() -> bool {
    load_prefs().paused()
}

/// El gancho no se pudo instalar para el celular: falta el permiso.
pub(crate) fn notice_permission() {
    set_notice(Some(Notice::Permission));
}

/// El celular devolvió el cursor: trae el cursor de vuelta por kvm si
/// estaba en ese virtual.
pub(crate) fn virtual_left(id: EndpointId, reason: ReturnReason) {
    with_service(|service| service.virtual_left(id, reason));
}

/// Al salir: el cursor vuelve a este equipo y se cortan las sesiones avisando.
pub fn stop() {
    crate::migrate::stopping();
    if let Some(running) = RUNNING.lock_or_recover().take() {
        shutdown(running);
    }
}

fn shutdown(running: Running) {
    let Running { rt, service } = running;
    {
        let _enter = rt.enter();
        service.stop();
    }
    rt.block_on(async {
        let _ = tokio::time::timeout(Duration::from_millis(300), service.node().endpoint.close()).await;
    });
    // Las tareas del servicio (y el hilo que mira el portapapeles) terminan con el runtime.
    rt.shutdown_background();
}

/// Abre la conexión en un hilo aparte (tarda un poco).
fn launch() {
    if RUNNING.lock_or_recover().is_some() || STARTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("computadores".into()).spawn(|| {
        if let Err(error) = open() {
            tracing::warn!(%error, "computadores: no arrancó");
            set_notice(Some(Notice::Error(error)));
        }
        STARTING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        STARTING.store(false, Ordering::SeqCst);
    }
}

fn open() -> Result<(), String> {
    let dir = dir().ok_or("sin carpeta de datos")?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("computadores")
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let name = crate::phone::computer_name().unwrap_or_else(|| t("pill.kvm.thisComputer").to_string());
    let (events, rx) = mpsc::unbounded_channel();
    let service = Arc::new(rt.block_on(Service::start_in_keychain(&dir, name, events)).map_err(|e| format!("{e:#}"))?);
    // El id de este equipo queda guardado: el lienzo lo dibuja aunque el
    // servicio esté apagado después.
    let own_id = service.id().to_string();
    edit_prefs(|prefs| prefs.own_id = Some(own_id));
    let prefs = load_prefs();
    // Se apagó (o se pausó) mientras arrancaba.
    if prefs.paused() {
        shutdown(Running { rt, service });
        return Ok(());
    }
    service.set_clipboard(prefs.clipboard);
    // El historial del portapapeles que ya había: entra de una, y de ahí en
    // adelante lo mantiene el evento `ClipHistory`.
    {
        let mut clip: Vec<ClipEntryRow> = service.clip_history().iter().map(clip_row_of).collect();
        clip.truncate(5);
        STATE.lock_or_recover().clip = clip;
    }
    // Otro computador puede pedir ver esta pantalla (y controlarla si tiene permiso).
    service.set_screen_handler(Some(Arc::new(crate::phone_screen::share_with_computer)));
    // Con quién se comparte el portapapeles aparte de lo que vale para todos.
    for (id, on) in &prefs.clipboard_with {
        if let Ok(peer) = id.parse::<EndpointId>() {
            service.set_clipboard_with(peer, Some(*on));
        }
    }
    // El permiso de controlar que quedó guardado, equipo por equipo.
    for id in &prefs.screen_control {
        if let Ok(peer) = id.parse::<EndpointId>() {
            service.set_screen_control(peer, true);
        }
    }
    // Antes se compartía por la derecha si nunca se elegía el lado: queda
    // elegido así (también para el `shares` migrado del `share` viejo).
    let missing: Vec<String> = prefs.shares.iter().filter(|id| !prefs.sides.contains_key(id.as_str())).cloned().collect();
    let prefs = if missing.is_empty() {
        prefs
    } else {
        edit_prefs(|prefs| {
            for id in &missing {
                prefs.sides.insert(id.clone(), Placement { side: Side::Right, rev: 0 });
            }
        })
    };
    service.set_placements(prefs.sides.iter().filter_map(|(id, placement)| Some((id.parse::<EndpointId>().ok()?, *placement))));
    // El orden libre guardado manda; si no hay, el servicio lo deriva solo
    // de los lados de arriba.
    if !prefs.layout3.devices.is_empty() {
        // Sin subir su `rev`: si otro equipo lo cambió mientras este estaba
        // apagado, el suyo gana al conectarse.
        service.restore_layout3(prefs.layout3.clone());
    }
    if PAIR_ON_START.swap(false, Ordering::SeqCst) {
        service.open_pairing(PAIR_OPEN);
    }
    rt.spawn(handle_events(service.clone(), rx));
    // Seguir compartiendo con quienes se compartía (si siguen vinculados):
    // el que falte en el documento entra a la derecha del propio.
    let this = service.id().to_string();
    let linked: Vec<EndpointId> = service.peers().into_iter().map(|(id, _)| id).collect();
    for id in &prefs.shares {
        let Ok(peer) = id.parse::<EndpointId>() else { continue };
        if !linked.contains(&peer) {
            continue;
        }
        let current = service.layout3();
        let doc = doc_with_peer(&current, &this, id);
        if doc != current {
            service.set_layout3(doc);
            let saved = service.layout3();
            edit_prefs(|prefs| prefs.layout3 = saved);
        }
        let _enter = rt.enter();
        if service.set_share(peer, true).is_err() {
            set_notice(Some(Notice::Permission));
        }
    }
    *RUNNING.lock_or_recover() = Some(Running { rt, service });
    // El puente del celular pone sus virtuales en el servicio recién up.
    crate::phone_cursor::refresh();
    Ok(())
}

/// Hace algo con el servicio dentro de su runtime (`share` lanza tareas).
fn with_service<T>(apply: impl FnOnce(&Arc<Service>) -> T) -> Option<T> {
    let guard = RUNNING.lock_or_recover();
    let running = guard.as_ref()?;
    let _enter = running.rt.enter();
    Some(apply(&running.service))
}

/// Al partir otro envío, el error del anterior ya no dice nada útil. El aviso
/// de permisos se queda: sigue faltando.
fn clear_error(notice: &mut Option<Notice>) {
    if matches!(notice, Some(Notice::Error(_))) {
        *notice = None;
    }
}

fn set_notice(notice: Option<Notice>) {
    STATE.lock_or_recover().notice = notice;
}

async fn handle_events(service: Arc<Service>, mut rx: mpsc::UnboundedReceiver<Event>) {
    while let Some(event) = rx.recv().await {
        let now = Instant::now();
        STATE.lock_or_recover().live.event(&event, now);
        // Ya no controla o ya no lo controlan: no queda nada que avisar de ese lado.
        let gone = matches!(event, Event::Disconnected { .. });
        if gone || matches!(event, Event::Home | Event::Returned { .. }) {
            BLOCKED.lock_or_recover().remote = None;
        }
        if gone || matches!(event, Event::Controlled { on: false, .. } | Event::Reclaimed { .. }) {
            BLOCKED.lock_or_recover().here = None;
        }
        match event {
            Event::PairCode { name, code } => {
                STATE.lock_or_recover().pair_code = Some((name, code, Instant::now()));
                PAIR_CODE_NEW.store(true, Ordering::SeqCst);
            }
            Event::Paired { id, name } => {
                let mut state = STATE.lock_or_recover();
                state.pair_code = None;
                // La tarea que lo logró ya terminó; si queda otra (un código
                // que resolvió tarde), se aborta para que no vincule sola.
                abort_pairing_locked(&mut state);
                if let Some(found) = state.nearby.as_mut() {
                    found.retain(|(other, _)| *other != id.to_string());
                }
                state.notice = Some(Notice::Info(tf("pill.kvm.paired", &[("name", &name)])));
            }
            Event::PairFailed { reason } => {
                let mut state = STATE.lock_or_recover();
                state.pair_code = None;
                abort_pairing_locked(&mut state);
                state.notice = Some(Notice::Error(tf("pill.kvm.pairFailed", &[("reason", &reason)])));
            }
            Event::Connected { id, name } => {
                tracing::info!("computadores: «{name}» conectado");
                crate::migrate::connected(&id.to_string());
                STATE.lock_or_recover().connecting.remove(&id.to_string());
                let key = id.to_string();
                edit_prefs(|prefs| prefs.touch_seen(&key));
            }
            Event::Disconnected { id, name } => {
                tracing::info!("computadores: «{name}» se desconectó");
                crate::migrate::disconnected(&id.to_string());
                SCREEN_CONTROL_STATES.lock_or_recover().remove(&id.to_string());
                let mut state = STATE.lock_or_recover();
                state.connecting.remove(&id.to_string());
                if state.approach.as_ref().is_some_and(|a| a.id == id.to_string()) {
                    state.approach = None;
                }
                if state.controlled_by.as_ref().is_some_and(|(by, _, _)| *by == id) {
                    state.controlled_by = None;
                }
                drop(state);
                let key = id.to_string();
                edit_prefs(|prefs| prefs.touch_seen(&key));
            }
            // Por qué volvió el cursor (o no entró): los motivos que avisan en
            // el tab también quedan en el log. `Busy` no volvió: no entró.
            Event::Returned { name, reason, .. } => {
                let msg = match reason {
                    ReturnReason::LocalUse => format!("«{name}» está usando su equipo: el cursor volvió"),
                    ReturnReason::Busy => format!("«{name}» está en uso: el cursor no entró"),
                    ReturnReason::Blocked => format!("no se puede usar «{name}»: el cursor volvió"),
                    ReturnReason::ConnectionLost => format!("se cortó la conexión con «{name}»: el cursor volvió"),
                    ReturnReason::Shortcut | ReturnReason::Shake | ReturnReason::Button => {
                        format!("el cursor volvió de «{name}»")
                    }
                };
                tracing::info!("computadores: {msg}");
            }
            Event::Reclaimed { name, .. } => tracing::info!("computadores: el dueño tomó su mouse de vuelta de «{name}»"),
            // Dónde anda el cursor y lo copiado allá: los lleva `Live` (el tab).
            // El cruce además ensucia el overlay (`take_cross_dirty`) y apaga el
            // aviso del borde: el cursor ya cruzó (o volvió).
            Event::Away { .. } | Event::Home | Event::Crossed { .. } => {
                STATE.lock_or_recover().approach = None;
                CROSS_DIRTY.store(true, Ordering::SeqCst)
            }
            Event::Controlled { id, name, on } => {
                if on {
                    let mut state = STATE.lock_or_recover();
                    push_activity(
                        &mut state.activity,
                        activity_now(ActivityKind::ControlledBy, &id.to_string(), &name, None),
                    );
                }
                CROSS_DIRTY.store(true, Ordering::SeqCst);
            }
            // Un cursor ajeno se acerca al borde de este equipo: queda para el
            // overlay (`cross_overlay.rs`) y ensucia para que se sincronice.
            Event::Approach { id, side, along, near } => {
                STATE.lock_or_recover().approach =
                    Some(ApproachNow { id: id.to_string(), side, along, near, at: now });
                CROSS_DIRTY.store(true, Ordering::SeqCst);
            }
            Event::Clipboard { id, name, image } => {
                // El evento no trae el texto y leer el portapapeles local aquí
                // no sale barato (sin una dependencia nueva): el detalle queda
                // en nada y la actividad igual dice qué llegó.
                let kind = if image { ActivityKind::ClipImage } else { ActivityKind::ClipText };
                let mut state = STATE.lock_or_recover();
                push_activity(&mut state.activity, activity_now(kind, &id.to_string(), &name, None));
            }
            // Los archivos que van y vienen: también los dice el tab (`Live`) y
            // la tarjeta de transferencia del notch lleva el progreso.
            Event::FilesSending { xfer, id, name, count, bytes, .. } => {
                let mut state = STATE.lock_or_recover();
                transfer_start(&mut state.transfers, xfer, &id.to_string(), &name, true, count, bytes, now);
                clear_error(&mut state.notice);
            }
            Event::FilesIncoming { xfer, id, name, count, bytes, .. } => {
                let mut state = STATE.lock_or_recover();
                transfer_start(&mut state.transfers, xfer, &id.to_string(), &name, false, count, bytes, now);
                clear_error(&mut state.notice);
            }
            Event::FilesProgress { xfer, outgoing, have, total, bps } => {
                let mut state = STATE.lock_or_recover();
                transfer_progress(&mut state.transfers, xfer, outgoing, have, total, bps, now);
            }
            Event::FilesPaused { xfer, .. } => {
                let mut state = STATE.lock_or_recover();
                transfer_pause(&mut state.transfers, xfer, now);
            }
            Event::FilesCancelled { xfer, by_peer, .. } => {
                let reason = by_peer.then(|| t("pill.devices.panel.xferCancelledByPeer").to_string());
                let mut state = STATE.lock_or_recover();
                let _ = transfer_finish(&mut state.transfers, xfer, TransferState::Cancelled, reason, now);
            }
            Event::FilesSent { xfer, id, name, .. } => {
                {
                    let mut state = STATE.lock_or_recover();
                    let _ = transfer_finish(&mut state.transfers, xfer, TransferState::Done, None, now);
                }
                // La fila de actividad entra cuando la tarjeta se va («listo»).
                push_activity_later(ActivityKind::FilesOut, id.to_string(), name, None);
            }
            Event::FilesReceived { xfer, id, name, paths, purpose, .. } => {
                tracing::info!("computadores: {} archivo(s) de «{name}»", paths.len());
                let entry = ReceivedFile {
                    peer: name.clone(),
                    at_millis: received_files::now_millis(),
                    purpose,
                    paths: paths.clone(),
                };
                {
                    let mut state = STATE.lock_or_recover();
                    let _ = transfer_finish(&mut state.transfers, xfer, TransferState::Done, None, now);
                }
                // Como en `FilesSent`: la fila entra cuando la tarjeta se va.
                push_activity_later(ActivityKind::FilesIn, id.to_string(), name.clone(), file_detail(&paths));
                let files = {
                    let mut state = STATE.lock_or_recover();
                    received_files::push(&mut state.received, entry);
                    state.files_at = Some(now);
                    state.received.clone()
                };
                if let Some(dir) = dir() {
                    received_files::save(&dir, &files);
                }
                // Solo el arrastre abre el notch; lo copiado ya avisa en el tab.
                if purpose == Purpose::Drop {
                    FILES_NEW.store(true, Ordering::SeqCst);
                }
                // El vuelo hacia la pill (`file_fly.rs`): el aviso visual para
                // los dos propósitos. El origen es el borde por donde está el
                // otro equipo, a la altura del último cruce si fue hace poco.
                {
                    let mut state = STATE.lock_or_recover();
                    let id_str = id.to_string();
                    let side = service
                        .placement(&id)
                        .map(|p| p.side)
                        .or_else(|| load_prefs().side(&id_str))
                        .or_else(|| state.live.crossed.map(|crossed| crossed.side))
                        .unwrap_or(Side::Right);
                    let fresh =
                        state.live.crossed.filter(|crossed| now.duration_since(crossed.at) < Duration::from_secs(30));
                    let along = fresh.map(|crossed| crossed.along_permille).unwrap_or(500);
                    let first = paths.first();
                    let is_dir = first.is_some_and(|p| p.is_dir());
                    let fname = first
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let kind = file_fly::kind_of_name(&fname, is_dir);
                    state.fly_seq += 1;
                    let seq = state.fly_seq;
                    state.fly = Some(FlyEvent {
                        seq,
                        side,
                        along_permille: along,
                        kind,
                        label: file_fly::label_for(kind, &fname).unwrap_or_default(),
                        count: paths.len(),
                        at: now,
                    });
                }
                FLY_NEW.store(true, Ordering::SeqCst);
            }
            Event::FilesFailed { xfer, reason } => {
                tracing::warn!(%reason, "computadores: archivos");
                // Con envío conocido, su tarjeta queda unos segundos con el
                // motivo; sin él (o sin envío), basta el aviso.
                if let Some(xfer) = xfer {
                    let mut state = STATE.lock_or_recover();
                    let _ = transfer_finish(&mut state.transfers, xfer, TransferState::Failed, Some(reason.clone()), now);
                }
                set_notice(Some(Notice::Error(tf("pill.kvm.filesFailed", &[("reason", &reason)]))));
            }
            // Lo copiado pasa del tope: antes se descartaba sin decir nada.
            // Los archivos no se mandan solos: hay que arrastrarlos al borde.
            Event::ClipboardTooBig { kind, size } => {
                let key = match kind {
                    atic_kvm::ClipKind::Text => "pill.kvm.clipTextTooBig",
                    atic_kvm::ClipKind::Image => "pill.kvm.clipImageTooBig",
                    atic_kvm::ClipKind::Files => "pill.kvm.clipFilesTooBig",
                };
                set_notice(Some(Notice::Error(tf(key, &[("size", &mb_text(size))]))));
            }
            // El arrastre en el borde lo lleva `Live` (el tab) y el notch lee
            // `drag_hint` de ahí; aquí solo hace falta cerrar el match.
            Event::DragArmed { .. } | Event::DragDisarmed => {}
            // La lista completa del historial, lo más nuevo primero (máx. 5).
            Event::ClipHistory { entries } => {
                let mut clip: Vec<ClipEntryRow> = entries.iter().map(clip_row_of).collect();
                clip.truncate(5);
                STATE.lock_or_recover().clip = clip;
            }
            // Una entrada llegó a otro equipo: su fila muestra el «llegó».
            Event::ClipDelivered { seq, .. } => {
                let mut state = STATE.lock_or_recover();
                if let Some(entry) = state.clip.iter_mut().find(|entry| entry.seq == seq) {
                    entry.delivered = true;
                }
            }
            // El lado se eligió allá después que aquí (el servicio ya lo sigue): se guarda.
            Event::PeerLayout { id, side, rev } => {
                // El servicio ya movió a ese equipo en el documento: se guarda
                // también, o al arrancar el documento viejo lo pisaría.
                let doc = service.layout3();
                edit_prefs(|prefs| {
                    prefs.sides.insert(id.to_string(), Placement { side, rev });
                    prefs.layout3 = doc;
                });
            }
            // El orden libre cambió allá (o el servicio lo derivó): se guarda tal cual.
            Event::Layout3Changed { doc } => {
                edit_prefs(|prefs| prefs.layout3 = doc);
            }
            // El otro comparte su mouse y teclado con este: si este no comparte
            // con él todavía, comparte de vuelta. Donde no está en el documento,
            // entra del lado que dice el otro.
            Event::PeerShares { id, side } => {
                if !service.shares().contains(&id) {
                    let this = service.id().to_string();
                    let current = service.layout3();
                    let doc = doc_with_peer_side(&current, &this, &id.to_string(), side);
                    if doc != current {
                        service.set_layout3(doc);
                        let saved = service.layout3();
                        edit_prefs(|prefs| prefs.layout3 = saved);
                    }
                    match service.set_share(id, true) {
                        Ok(()) => {
                            edit_prefs(|prefs| {
                                if !prefs.shares.iter().any(|s| s == &id.to_string()) {
                                    prefs.shares.push(id.to_string());
                                }
                            });
                        }
                        Err(_) => set_notice(Some(Notice::Permission)),
                    }
                }
            }
            // Lo único que avisa así es que falta el permiso para escuchar el teclado.
            Event::Error(error) => {
                tracing::warn!(%error, "computadores");
                set_notice(Some(Notice::Permission));
            }
            // Un equipo vinculado pidió ver esta pantalla: según lo que se
            // haya elegido para él se acepta, se rechaza o se pregunta.
            Event::ScreenAsked { ask, id, name } => {
                let prefs = load_prefs();
                let permitted = prefs.screen_control.contains(&id.to_string());
                let wanted = STATE.lock_or_recover().control_wanted.remove(&id).is_some_and(|at| at.elapsed() < atic_kvm::service::SCREEN_ASK_TIMEOUT);
                match prefs.screen_access(&id.to_string()) {
                    ScreenAccess::Always => {
                        tracing::info!("computadores: «{name}» ve tu pantalla (siempre permitido)");
                        service.answer_screen(ask, true);
                        if wanted && !permitted {
                            ask_for(id, name, Access::Control);
                        }
                    }
                    ScreenAccess::Never => {
                        tracing::info!("computadores: «{name}» pidió ver tu pantalla y no tiene permiso");
                        service.answer_screen(ask, false);
                    }
                    ScreenAccess::Ask => {
                        let control = permitted || wanted;
                        let mut state = STATE.lock_or_recover();
                        state.screen_asks.retain(|(pending, _)| pending.ask != ask);
                        state.screen_asks.push((ScreenAsk { ask, id: id.to_string(), name, control, clipboard: false }, Instant::now()));
                        SCREEN_ASK_NEW.store(true, Ordering::SeqCst);
                    }
                }
            }
            // Pide controlar: si ya está permitido no hay nada que contestar; si su pedido de
            // ver está esperando, es el mismo pedido; si ya mira, va aparte; y si no, se
            // recuerda para cuando llegue el de ver.
            Event::AccessAsked { id, name, what } => {
                let prefs = load_prefs();
                let key = id.to_string();
                if what != Access::Control {
                    if what == Access::Clipboard && !service.clipboard_with(&id).0 {
                        ask_for(id, name, what);
                    }
                    continue;
                }
                if prefs.screen_access(&key) == ScreenAccess::Never || prefs.screen_control.contains(&key) {
                    continue;
                }
                let mut state = STATE.lock_or_recover();
                if let Some((pending, _)) = state.screen_asks.iter_mut().find(|(pending, _)| pending.id == key && !pending.clipboard) {
                    pending.control = true;
                } else if state.watching.values().any(|(watcher, _)| *watcher == id) {
                    drop(state);
                    ask_for(id, name, Access::Control);
                } else {
                    state.control_wanted.insert(id, Instant::now());
                }
            }
            // El pedido venció o el otro se fue sin respuesta.
            Event::ScreenAskGone { ask } => {
                STATE.lock_or_recover().screen_asks.retain(|(pending, _)| pending.ask != ask);
            }
            // Alguien empezó o dejó de mirar esta pantalla (la conexión de
            // video es aparte: un `Disconnected` no lo borra).
            Event::ScreenWatched { ask, id, name, on } => {
                if on {
                    tracing::info!("computadores: «{name}» empezó a ver tu pantalla");
                    let mut state = STATE.lock_or_recover();
                    push_activity(
                        &mut state.activity,
                        activity_now(ActivityKind::WatchedBy, &id.to_string(), &name, None),
                    );
                    state.watching.insert(ask, (id, name));
                } else {
                    tracing::info!("computadores: «{name}» dejó de ver tu pantalla");
                    let still = {
                        let mut state = STATE.lock_or_recover();
                        state.watching.remove(&ask);
                        state.watching.values().any(|(watcher, _)| *watcher == id)
                    };
                    // Lo que se dio por una vez se va con la vista.
                    if !still {
                        let (prefs, key) = (load_prefs(), id.to_string());
                        service.set_screen_control(id, prefs.screen_control.contains(&key));
                        service.set_clipboard_with(id, prefs.clipboard_with.get(&key).copied());
                    }
                }
            }
            // Este equipo mira la pantalla de `id`: si puede controlarla
            // ahora. Lo lee el visor en su sondeo ([`screen_control_state`]).
            Event::ScreenControl { id, state } => {
                SCREEN_CONTROL_STATES.lock_or_recover().insert(id.to_string(), state);
            }
            // `id` controla esta pantalla: en uso, en pausa (el dueño está
            // usando su equipo) o ya no.
            Event::ScreenControlledBy { id, name, state } => {
                let mut state_lock = STATE.lock_or_recover();
                match state {
                    ControlState::On => state_lock.controlled_by = Some((id, name, false)),
                    ControlState::Paused => state_lock.controlled_by = Some((id, name, true)),
                    ControlState::Off | ControlState::Other => {
                        if state_lock.controlled_by.as_ref().is_some_and(|(by, _, _)| *by == id) {
                            state_lock.controlled_by = None;
                        }
                    }
                }
            }
            // Pasar las reuniones: lo lleva `migrate.rs`, que hace lo de disco en sus hilos.
            Event::Migrate { id, name, msg } => crate::migrate::message(&id.to_string(), &name, msg),
            Event::MigrateItemReceived { id, session, item, dir } => {
                crate::migrate::item_received(&id.to_string(), session, &item, dir);
            }
            Event::MigrateProgress { id, session, item, outgoing, have, total, bps } => {
                crate::migrate::progress(&id.to_string(), session, &item, outgoing, have, total, bps);
            }
            Event::MigrateItemSent { id, session, item } => crate::migrate::item_sent(&id.to_string(), session, &item),
            Event::MigrateItemFailed { id, session, item, outgoing, reason } => {
                tracing::warn!(%reason, "computadores: una reunión no pasó");
                crate::migrate::item_failed(&id.to_string(), session, &item, outgoing, &reason);
            }
            Event::Blocked { name, reason, here, .. } => {
                let mut blocked = BLOCKED.lock_or_recover();
                if here {
                    blocked.here = reason;
                } else {
                    blocked.remote = reason.map(|reason| (name, reason));
                }
            }
        }
    }
}

/// Lo que el sistema no deja hacer con el mouse y el teclado de otro equipo
/// (`atic_kvm::proto::Blocked`): lo muestra `key_hud.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockedNow {
    /// En este equipo, mientras otro lo controla (Windows: una ventana de administrador adelante).
    pub here: Option<atic_kvm::proto::Blocked>,
    /// En el otro, mientras este lo controla: su nombre y por qué (la pantalla segura de Windows).
    pub remote: Option<(String, atic_kvm::proto::Blocked)>,
}

static BLOCKED: std::sync::Mutex<BlockedNow> = std::sync::Mutex::new(BlockedNow { here: None, remote: None });

/// Lo que no deja mover el mouse ni el teclado ahora.
pub fn blocked() -> BlockedNow {
    BLOCKED.lock_or_recover().clone()
}

/// El cruce cambió (dónde anda el cursor o quién controla): la pill
/// sincroniza el overlay en su próximo sondeo ([`take_cross_dirty`]).
static CROSS_DIRTY: AtomicBool = AtomicBool::new(false);

/// Si el cruce cambió desde la última vez que se preguntó.
pub fn take_cross_dirty() -> bool {
    CROSS_DIRTY.swap(false, Ordering::SeqCst)
}

/// Prende o apaga el efecto al cruzar (borde que respira y anillo).
pub fn set_cross_fx(on: bool) {
    edit_prefs(|prefs| prefs.cross_fx = on);
    CROSS_DIRTY.store(true, Ordering::SeqCst);
}

/// Si llegó un código para mostrar desde la última vez que se preguntó.
pub fn take_pair_code() -> bool {
    PAIR_CODE_NEW.swap(false, Ordering::SeqCst)
}

/// Si un equipo vinculado pidió ver esta pantalla desde la última vez que
/// se preguntó.
pub fn take_screen_ask() -> bool {
    SCREEN_ASK_NEW.swap(false, Ordering::SeqCst)
}

/// Los pedidos que no son de ver (controlar de quien ya mira, el portapapeles) no tienen número
/// del servicio: van desde aquí para arriba, donde los del servicio nunca llegan.
const OWN_ASKS: u64 = 1 << 63;

/// Muestra un pedido que no es de ver: controlar (de alguien que ya mira) o el portapapeles.
fn ask_for(id: EndpointId, name: String, what: Access) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(OWN_ASKS);
    let ask = NEXT.fetch_add(1, Ordering::Relaxed);
    let ask = ScreenAsk { ask, id: id.to_string(), name, control: what == Access::Control, clipboard: what == Access::Clipboard };
    let mut state = STATE.lock_or_recover();
    // Pedirlo de nuevo no suma otra tarjeta.
    state.screen_asks.retain(|(pending, _)| pending.id != ask.id || (pending.control, pending.clipboard) != (ask.control, ask.clipboard));
    state.screen_asks.push((ask, Instant::now()));
    drop(state);
    SCREEN_ASK_NEW.store(true, Ordering::SeqCst);
}

/// Responde el pedido `ask` de ver (y quizá controlar) esta pantalla.
pub fn answer_screen(ask: u64, answer: ScreenAnswer) {
    let pending = {
        let mut state = STATE.lock_or_recover();
        state.screen_asks.iter().position(|(pending, _)| pending.ask == ask).map(|index| state.screen_asks.remove(index).0)
    };
    let Some(pending) = pending else { return };
    if pending.clipboard {
        if answer == ScreenAnswer::Always {
            edit_prefs(|prefs| {
                prefs.clipboard_with.insert(pending.id.clone(), true);
            });
        }
        if answer != ScreenAnswer::Refuse {
            share_clipboard_with(&pending.id, true);
        }
        return;
    }
    if answer == ScreenAnswer::Always {
        edit_prefs(|prefs| {
            prefs.screen.insert(pending.id.clone(), ScreenAccess::Always);
            if pending.control {
                prefs.screen_control.insert(pending.id.clone());
            }
        });
    }
    with_service(|service| {
        // El control antes que la vista: así empieza controlando.
        if let (true, Ok(peer)) = (pending.control && answer != ScreenAnswer::Refuse, pending.id.parse::<EndpointId>()) {
            service.set_screen_control(peer, answer != ScreenAnswer::ViewOnly);
        }
        if ask < OWN_ASKS {
            service.answer_screen(ask, answer != ScreenAnswer::Refuse);
        }
    });
}

/// Si este equipo puede controlar la pantalla de `id` ahora: encendido, en
/// pausa (el dueño de allá está usando su equipo) o apagado. Lo que no avisó
/// el crate se lee apagado. Lo consulta el visor en su sondeo.
pub fn screen_control_state(id: &str) -> ControlState {
    SCREEN_CONTROL_STATES.lock_or_recover().get(id).copied().unwrap_or(ControlState::Off)
}

/// Da o quita a `id` el permiso de controlar esta pantalla mientras la mira.
/// Queda guardado y se aplica al arrancar el servicio.
pub fn set_screen_control(id: &str, on: bool) {
    edit_prefs(|prefs| {
        if on {
            prefs.screen_control.insert(id.to_string());
        } else {
            prefs.screen_control.remove(id);
        }
    });
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    with_service(|service| service.set_screen_control(peer, on));
}

/// Le pide a `id` controlar su pantalla. `false` si no se puede pedir (sin conexión, o su
/// Atic es de antes: ahí se da desde sus Ajustes).
pub fn ask_control(id: &str) -> bool {
    let Ok(peer) = id.parse::<EndpointId>() else { return false };
    with_service(|service| service.ask_access(&peer, Access::Control)).unwrap_or(false)
}

/// Comparte (o deja de compartir) el portapapeles con `id`, por ahora: no queda guardado.
pub fn share_clipboard_with(id: &str, on: bool) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    with_service(|service| service.set_clipboard_with(peer, Some(on)));
}

/// El portapapeles con `id` vuelve a como está en Ajustes.
pub fn reset_clipboard_with(id: &str) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    let saved = load_prefs().clipboard_with.get(id).copied();
    with_service(|service| service.set_clipboard_with(peer, saved));
}

/// Si este equipo comparte el portapapeles con `id`, y si `id` lo comparte con este.
pub fn clipboard_with(id: &str) -> (bool, bool) {
    let Ok(peer) = id.parse::<EndpointId>() else { return (false, false) };
    with_service(|service| service.clipboard_with(&peer)).unwrap_or((false, false))
}

/// Comparte el portapapeles con `id` y, si él no lo comparte, se lo pide. `false` si su Atic
/// es de antes y no se le puede pedir.
pub fn ask_clipboard(id: &str) -> bool {
    share_clipboard_with(id, true);
    let Ok(peer) = id.parse::<EndpointId>() else { return false };
    clipboard_with(id).1 || with_service(|service| service.ask_access(&peer, Access::Clipboard)).unwrap_or(false)
}

/// Da o quita, por ahora, el control a alguien que mira esta pantalla (no queda guardado).
pub fn allow_control_now(id: &str, on: bool) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    with_service(|service| service.set_screen_control(peer, on));
}

/// Los equipos cuya pantalla se está controlando desde su ventana.
static CONTROLLING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Se controla (`on`) la pantalla de `id` desde su ventana: mientras haya alguna, el cursor no
/// cruza por el borde. Con `keys` (la ventana al frente) todo el teclado va para allá; sin
/// él, vuelve si iba a `id`. Devuelve si quedó yéndose (hace falta el permiso para escucharlo).
pub fn window_control(id: &str, on: bool, keys: bool) -> bool {
    let Ok(peer) = id.parse::<EndpointId>() else { return false };
    let paused = {
        let mut controlling = CONTROLLING.lock_or_recover();
        if on {
            controlling.insert(id.to_string());
        } else {
            controlling.remove(id);
        }
        !controlling.is_empty()
    };
    with_service(|service| {
        let sending = keys && service.send_keys_to(Some(peer));
        if !keys && service.keys_to() == Some(peer) {
            service.send_keys_to(None);
        }
        service.pause_crossing(paused);
        sending
    })
    .unwrap_or(false)
}

/// Si el teclado sigue yéndose a `id` ([`window_control`]): Ctrl+Alt+Esc lo suelta.
pub fn keys_going_to(id: &str) -> bool {
    with_service(|service| service.keys_to()).flatten().is_some_and(|peer| peer.to_string() == id)
}

/// Manda una entrada del visor (puntero, botón, rueda, tecla) a la pantalla
/// de `id`, que este equipo está mirando.
pub fn screen_input(id: &str, input: ScreenInput) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    let _ = with_service(|service| service.screen_input(&peer, input));
}

/// Dice qué pedazo de pantalla se le comparte a `device_id` (el monitor que
/// se está mirando, en el espacio del cursor del sistema), o que ya no se le
/// comparte nada con `None`.
pub fn set_screen_area(device_id: &str, area: Option<(i32, i32, u32, u32)>) {
    let Ok(peer) = device_id.parse::<EndpointId>() else { return };
    with_service(|service| {
        service.set_screen_area(
            peer,
            area.map(|(x, y, w, h)| Rect { x: f64::from(x), y: f64::from(y), w: f64::from(w), h: f64::from(h) }),
        )
    });
}

/// Si `id` puede ver esta pantalla (nunca, preguntando cada vez o siempre).
/// Al pasar a nunca se le corta la vista si estaba mirando, se le apaga el
/// control y se rechazan sus pedidos en espera.
pub fn set_screen_access(id: &str, access: ScreenAccess) {
    edit_prefs(|prefs| prefs.set_screen_access(id, access));
    if access != ScreenAccess::Never {
        return;
    }
    let own = id.parse::<EndpointId>().ok();
    let mut state = STATE.lock_or_recover();
    let refused: Vec<u64> = state.screen_asks.iter().filter(|(pending, _)| pending.id == id).map(|(pending, _)| pending.ask).collect();
    state.screen_asks.retain(|(pending, _)| pending.id != id);
    if let Some(peer) = &own {
        state.watching.retain(|_, (watcher, _)| watcher != peer);
    }
    drop(state);
    for ask in refused {
        with_service(|service| service.answer_screen(ask, false));
    }
    if let Some(peer) = own {
        with_service(|service| {
            service.set_screen_control(peer, false);
            service.stop_screen(Some(peer));
        });
    }
}

/// Deja de compartir esta pantalla con quien la mira (con todos).
pub fn stop_screen_share() {
    STATE.lock_or_recover().watching.clear();
    with_service(|service| service.stop_screen(None));
}

/// Abre el visor de la pantalla de `id` (o trae al frente el que ya está abierto). Con
/// `control`, además pide controlarla.
pub fn view_screen(id: &str, name: &str, control: bool, cx: &mut gpui::App) {
    if let Err(error) = crate::phone_screen::open_computer(id.to_string(), name.to_string(), control, cx) {
        tracing::warn!(%error, "computadores: no se pudo ver la pantalla de «{name}»");
    }
}

/// Pide ver la pantalla de `id` y deja una tarea en el runtime de
/// computadores dueña del `ScreenView`: reenvía lo que llegue por `control`
/// (pedir un keyframe, otro bitrate, otra pantalla) y al soltarlo (con
/// `Stop` o al cerrarse el canal) deja de mirar. Los cuadros y el aviso de
/// término van a `on_frame`/`on_end` tal cual los entrega el servicio.
#[allow(clippy::too_many_arguments)]
pub(crate) fn watch_screen(
    id: &str,
    max_width: u32,
    monitor: Option<u32>,
    on_ready: Box<dyn FnOnce(Vec<ScreenInfo>, u32) + Send>,
    on_frame: Box<dyn Fn(VideoFrame) + Send + Sync>,
    on_end: Box<dyn FnOnce(Option<String>) + Send>,
    mut control: mpsc::UnboundedReceiver<VideoControl>,
) -> Option<()> {
    let peer = id.parse::<EndpointId>().ok()?;
    with_service(|service| {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let view = service.watch_screen(peer, max_width, monitor, on_ready, on_frame, on_end)?;
        handle.spawn(async move {
            while let Some(asked) = control.recv().await {
                match asked {
                    VideoControl::RequestKeyframe => view.request_keyframe(),
                    VideoControl::SetBitrate { bps } => view.set_bitrate(bps),
                    VideoControl::SetMonitor { index } => view.set_monitor(index),
                    // Son de la cámara del celular: una pantalla no los recibe.
                    VideoControl::SetLens { .. } | VideoControl::SetTorch { .. } | VideoControl::SetZoom { .. } | VideoControl::SetSize { .. } => {}
                    VideoControl::Stop => break,
                }
            }
            // Soltar la vista le avisa al otro que deje de mandar.
        });
        Some(())
    })
    .flatten()
}

/// Si llegó algo arrastrado al borde desde la última vez que se preguntó.
pub fn take_files_received() -> bool {
    FILES_NEW.swap(false, Ordering::SeqCst)
}

/// Llegó algo (arrastrado o copiado): la pill lo muestra volando hacia ella
/// (`file_fly::sync`, con el destino real de la pill).
static FLY_NEW: AtomicBool = AtomicBool::new(false);

/// Si llegó algo para volar hacia la pill desde la última vez que se preguntó.
pub fn take_fly_new() -> bool {
    FLY_NEW.swap(false, Ordering::SeqCst)
}

/// Borra la lista de archivos recibidos (también del disco).
pub fn clear_received() {
    STATE.lock_or_recover().received.clear();
    if let Some(dir) = dir() {
        received_files::save(&dir, &[]);
    }
}

/// Los archivos del aviso a la vista en el tab (los que llegaron del otro),
/// para mostrarlos en su carpeta con un clic.
pub fn tab_reveal() -> Option<PathBuf> {
    STATE.lock_or_recover().live.showing(Instant::now()).and_then(|said| said.path.clone())
}

/// Manda archivos (soltados en el panel o el vistazo) a las Descargas de `id`;
/// abre la sesión con él si hace falta. El tab avisa cuando empiezan a irse.
pub fn send_files(id: &str, paths: Vec<PathBuf>) -> bool {
    let Ok(peer) = id.parse::<EndpointId>() else { return false };
    if paths.is_empty() {
        return false;
    }
    let guard = RUNNING.lock_or_recover();
    let Some(running) = guard.as_ref() else { return false };
    let service = running.service.clone();
    running.rt.spawn(async move {
        match service.connect(peer).await {
            Ok(()) => service.send_files(peer, paths),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "computadores: no se pudo conectar para mandar archivos");
                set_notice(Some(Notice::Error(t("pill.kvm.sendOffline").to_string())));
            }
        }
    });
    true
}

/// Si `id` está conectado y sabe recibir reuniones.
pub(crate) fn migrate_capable(id: &str) -> bool {
    let Ok(peer) = id.parse::<EndpointId>() else { return false };
    with_service(|service| service.migrate_capable(&peer)).unwrap_or(false)
}

/// Un aviso del traspaso de reuniones; `false` si no salió.
pub(crate) fn migrate_send(id: &str, msg: MigrateMsg) -> bool {
    let Ok(peer) = id.parse::<EndpointId>() else { return false };
    with_service(|service| service.migrate_send(&peer, msg)).unwrap_or(false)
}

/// Abre (`Some`) o cierra la puerta a las reuniones que manda `id`.
pub(crate) fn migrate_accept(id: &str, session: u64, dir: Option<PathBuf>) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    with_service(|service| service.migrate_accept(peer, session, dir));
}

/// Manda los archivos de una reunión; van en fila, de a una.
pub(crate) fn migrate_files(id: &str, session: u64, item: String, paths: Vec<PathBuf>) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    with_service(|service| service.migrate_files(peer, session, item, paths));
}

/// Cancela el envío `xfer` (el botón de su tarjeta en el notch).
pub fn cancel_transfer(xfer: u64) {
    with_service(|service| service.cancel_files(xfer));
}

/// Vuelve a copiar una entrada del historial al portapapeles («Copiado» en el
/// notch; si no se puede, el motivo). Corre en segundo plano: `recopy` puede
/// decodificar una imagen de varios MB y tocar disco, y esto lo llama el hilo
/// de la ventana. Al tiro queda marcada la fila (`clip_recopying`, para que
/// se vea apretada); el aviso llega cuando termina, como siempre. Devuelve
/// si se echó a andar (sin servicio no hay nada que recopiar y el aviso de
/// error sale en seguida).
pub fn recopy_clip(seq: u64) -> bool {
    let started = {
        let guard = RUNNING.lock_or_recover();
        guard.as_ref().map(|running| (running.rt.handle().clone(), running.service.clone()))
    };
    let Some((rt, service)) = started else {
        let off = t("pill.kvm.off");
        set_notice(Some(Notice::Error(tf("pill.devices.panel.clipRecopyFailed", &[("reason", &off)]))));
        return false;
    };
    {
        let mut state = STATE.lock_or_recover();
        if state.clip_recopying == Some(seq) {
            return true;
        }
        state.clip_recopying = Some(seq);
    }
    rt.spawn(async move {
        let result = tokio::task::spawn_blocking(move || service.recopy(seq)).await;
        {
            let mut state = STATE.lock_or_recover();
            if state.clip_recopying == Some(seq) {
                state.clip_recopying = None;
            }
        }
        match result {
            Ok(Ok(())) => set_notice(Some(Notice::Info(t("pill.kvm.copied").to_string()))),
            Ok(Err(error)) => {
                let reason = format!("{error:#}");
                set_notice(Some(Notice::Error(tf("pill.devices.panel.clipRecopyFailed", &[("reason", &reason)]))));
            }
            Err(_) => {
                let off = t("pill.kvm.off");
                set_notice(Some(Notice::Error(tf("pill.devices.panel.clipRecopyFailed", &[("reason", &off)]))));
            }
        }
    });
    true
}

/// Lo que dice el tab de la pill ahora (texto y color del punto), si algo.
/// Barato: la pill lo pregunta seguido. Que controlen esta pantalla va
/// primero y después que la miran (punto rojo): es lo que avisa de forma
/// visible.
pub fn tab_status() -> Option<(String, u32)> {
    let state = STATE.lock_or_recover();
    // Que otro equipo controle esta pantalla manda sobre que la mire.
    if let Some((_, name, _)) = &state.controlled_by {
        return Some((tf("pill.screen.tabControlledBy", &[("name", &short_name(name))]), TAB_RED));
    }
    if let Some((_, name)) = state.watching.values().next() {
        return Some((tf("pill.screen.tabWatching", &[("name", &short_name(name))]), TAB_RED));
    }
    if let Some(tab) = crate::phone_camera::tab_status() {
        return Some(tab);
    }
    state.live.tab(Instant::now())
}

/// Quiénes miran esta pantalla, con lo que tiene permitido cada uno. Los candados van de a
/// uno: primero quiénes son, después el servicio.
fn watchers() -> Vec<Watcher> {
    let mut watching: Vec<(EndpointId, String)> = Vec::new();
    for (id, name) in STATE.lock_or_recover().watching.values() {
        if !watching.iter().any(|(known, _)| known == id) {
            watching.push((*id, name.clone()));
        }
    }
    if watching.is_empty() {
        return Vec::new();
    }
    with_service(|service| {
        watching
            .into_iter()
            .map(|(id, name)| Watcher { control: service.screen_control_allowed(&id), clipboard: service.clipboard_with(&id).0, id: id.to_string(), name })
            .collect()
    })
    .unwrap_or_default()
}

pub fn status() -> Status {
    let prefs = load_prefs();
    let starting = STARTING.load(Ordering::SeqCst);
    let connecting = STATE.lock_or_recover().connecting.clone();
    let (running, id, this_name, peers, pair_window, invite_code) = {
        let guard = RUNNING.lock_or_recover();
        match guard.as_ref() {
            Some(running) => {
                let service = &running.service;
                let connected = service.connected();
                let sharing = service.shares();
                let doc = service.layout3();
                let this_key = service.id().to_string();
                let mut peers: Vec<PeerRow> = service
                    .peers()
                    .into_iter()
                    .map(|(id, peer)| {
                        let key = id.to_string();
                        let quality = service.link_quality(&id);
                        PeerRow {
                            id: key.clone(),
                            // El lado sale del documento libre; el guardado
                            // (o el acordado con un equipo viejo) es el respaldo.
                            side: to_side(&doc, &this_key, &key)
                                .or_else(|| service.placement(&id).map(|p| p.side))
                                .or_else(|| prefs.side(&key)),
                            claim: service.claim(&id),
                            name: peer.name,
                            mac: peer.os == Os::Macos,
                            connected: connected.contains(&id),
                            sharing: sharing.contains(&id),
                            screen: service.screen_capable(&id),
                            screen_access: prefs.screen_access(&key),
                            screen_control: prefs.screen_control.contains(&key),
                            can_control: service.screen_control_capable(&id),
                            route: quality.and_then(|q| q.route),
                            rtt_ms: quality.and_then(|q| q.rtt_ms),
                            last_seen: prefs.last_seen_at(&key),
                            connecting: connecting.contains(&key),
                            migrate: service.migrate_capable(&id),
                        }
                    })
                    .collect();
                peers.sort_by_key(|p| p.name.to_lowercase());
                (
                    true,
                    service.id().to_string(),
                    service.name().to_string(),
                    peers,
                    PairWindow::from(service.pairing_state()),
                    service.invite_code(),
                )
            }
            None => (false, String::new(), own_name(), Vec::new(), PairWindow::Closed, None),
        }
    };
    let watchers = watchers();
    let migration = crate::migrate::view();
    let mut state = STATE.lock_or_recover();
    // Los pedidos que pasaron el plazo ya no se muestran.
    state.screen_asks.retain(|(_, at)| at.elapsed() < atic_kvm::service::SCREEN_ASK_TIMEOUT);
    // Las tarjetas de envíos terminados ya cumplieron su rato («listo» o el motivo).
    let now = Instant::now();
    state.transfers.retain(|t| !transfer_expired(t, now));
    let screen_asks: Vec<ScreenAsk> = state.screen_asks.iter().map(|(ask, _)| ask.clone()).collect();
    let mut watched_by: Vec<String> = Vec::new();
    for (_, name) in state.watching.values() {
        if !watched_by.contains(name) {
            watched_by.push(name.clone());
        }
    }
    let crossed = state.live.crossed.map(|crossed| Crossed {
        mac: peers.iter().find(|p| p.name == state.live.crossed_peer).map(|p| p.mac).unwrap_or(true),
        ..crossed
    });
    let status = Status {
        enabled: running || starting || prefs.enabled == Some(true),
        paused: prefs.paused(),
        running,
        starting,
        id,
        this_name,
        peers,
        clipboard: prefs.clipboard,
        cross_fx: prefs.cross_fx,
        pair_code: state
            .pair_code
            .as_ref()
            .filter(|(_, _, at)| at.elapsed() < CODE_VALID)
            .map(|(name, code, _)| (name.clone(), code.clone())),
        pair_window,
        invite_code,
        pairing: state.pairing.as_ref().map(|p| (p.name.clone(), p.asking)),
        resolving: state.resolving.as_ref().map(|r| r.code.clone()),
        searching: state.searching,
        nearby: state.nearby.clone(),
        notice: state.notice.clone(),
        away: state.live.away.as_ref().map(|(_, name)| name.clone()),
        controlled: state.live.controlled.as_ref().map(|(_, name)| name.clone()),
        received: state.received.clone(),
        activity: state.activity.clone(),
        received_fresh: state.files_at.is_some_and(|at| at.elapsed() < Duration::from_secs(received_files::FRESH_SECS)),
        received_fly: state.fly.clone(),
        crossed,
        screen_asks,
        watchers,
        watched_by,
        controlled_by: state.controlled_by.as_ref().map(|(_, name, paused)| (name.clone(), *paused)),
        transfers: state.transfers.clone(),
        clip_history: state.clip.clone(),
        drag_hint: state.live.drag.as_ref().map(|(id, name, count)| DragHint {
            id: id.to_string(),
            name: name.clone(),
            count: *count,
        }),
        clip_recopying: state.clip_recopying,
        migration,
    };
    drop(state);
    demo_status(status)
}

/// Con `PILL_MIGRATE_DEMO` (solo en debug): un equipo de mentira conectado,
/// para revisar el traspaso de reuniones sin un segundo equipo.
fn demo_status(mut status: Status) -> Status {
    if crate::migrate::demo().is_none() {
        return status;
    }
    status.enabled = true;
    status.paused = false;
    status.running = true;
    status.starting = false;
    status.peers = vec![PeerRow {
        id: crate::migrate::DEMO_PEER.into(),
        name: crate::migrate::DEMO_NAME.into(),
        mac: false,
        connected: true,
        side: Some(Side::Right),
        claim: None,
        sharing: false,
        screen: false,
        screen_access: ScreenAccess::Ask,
        screen_control: false,
        can_control: false,
        route: Some(Route::Direct),
        rtt_ms: Some(4),
        last_seen: None,
        connecting: false,
        migrate: true,
    }];
    status
}

/// Prende o apaga todo (el interruptor de la sección).
pub fn set_enabled(on: bool) {
    edit_prefs(|prefs| prefs.enabled = Some(on));
    if on {
        set_notice(None);
        // Quien lo prende a mano está por vincular: se aceptan pedidos un rato.
        if with_service(|service| service.open_pairing(PAIR_OPEN)).is_none() {
            PAIR_ON_START.store(true, Ordering::SeqCst);
        }
        launch();
        return;
    }
    PAIR_ON_START.store(false, Ordering::SeqCst);
    // Antes de soltar el servicio: al otro todavía se le puede avisar.
    crate::migrate::stopping();
    let running = RUNNING.lock_or_recover().take();
    // Sin servicio no hay cruce: el overlay se cierra en el sondeo.
    CROSS_DIRTY.store(true, Ordering::SeqCst);
    {
        let mut state = STATE.lock_or_recover();
        abort_pairing_locked(&mut state);
        // La lista de recibidos sobrevive al apagado (está guardada en disco).
        let received = std::mem::take(&mut state.received);
        let fly_seq = state.fly_seq;
        *state = State::default();
        state.received = received;
        state.fly_seq = fly_seq;
    }
    SCREEN_CONTROL_STATES.lock_or_recover().clear();
    // Cortar las sesiones espera un poco: fuera del hilo de la ventana.
    if let Some(running) = running {
        let _ = std::thread::Builder::new().name("computadores-stop".into()).spawn(move || shutdown(running));
    }
}

/// «Pausar»: corta todo de una sola vez (lo que hacía el interruptor global
/// apagado). Si el cursor de este equipo está en otro, primero vuelve y
/// después se pausa: pausar nunca deja atrapado. Reanudar no abre el vínculo
/// (eso queda para el interruptor de Ajustes, [`set_enabled`]).
pub fn set_paused(paused: bool) {
    if paused {
        let away = STATE.lock_or_recover().live.away.is_some();
        if away {
            come_back();
        }
        set_enabled(false);
        return;
    }
    edit_prefs(|prefs| prefs.enabled = Some(true));
    set_notice(None);
    launch();
}

/// «Permitir vincular»: por un rato se atiende a un equipo que pida vincularse
/// con este. Se cierra solo al vincularse uno o al pasar el plazo.
/// Sin servicio (instalación nueva o en pausa) lo prende, y el vínculo se
/// abre al arrancar: ya no hay interruptor global que prender antes.
pub fn open_pairing() {
    if with_service(|service| service.open_pairing(PAIR_OPEN)).is_none() {
        set_enabled(true);
    }
}

pub fn close_pairing() {
    with_service(|service| service.close_pairing());
}

/// Busca los equipos con Atic abierto en la red. Bloquea unos segundos:
/// llamar fuera del hilo de la ventana.
pub fn search() {
    let found = {
        let guard = RUNNING.lock_or_recover();
        let Some(running) = guard.as_ref() else { return };
        (running.rt.handle().clone(), running.service.clone())
    };
    let (handle, service) = found;
    // Buscar es estar vinculando: el otro equipo también puede pedirlo a este.
    service.open_pairing(PAIR_OPEN);
    {
        let mut state = STATE.lock_or_recover();
        state.searching = true;
        state.notice = None;
    }
    let found = handle.block_on(service.nearby(SEARCH));
    let paired: Vec<EndpointId> = service.peers().into_iter().map(|(id, _)| id).collect();
    let found = found.into_iter().filter(|(id, _)| !paired.contains(id)).map(|(id, name)| (id.to_string(), name)).collect();
    let mut state = STATE.lock_or_recover();
    state.searching = false;
    state.nearby = Some(found);
}

/// Pide vincularse con `id` (de la búsqueda o pegado a mano) o con un código
/// corto de invitación (de cualquier red). Cuando el otro muestra su código,
/// Ajustes pide escribirlo ([`submit_code`]).
pub fn pair(id: &str, name: Option<String>) -> Result<(), String> {
    let trimmed = id.trim();
    // Corto y legible: es una invitación, no un id (se distingue por la forma).
    if InviteCode::parse(trimmed).is_some() {
        return pair_with_invite(trimmed);
    }
    let id: EndpointId = trimmed.parse().map_err(|_| t("pill.kvm.badId").to_string())?;
    let guard = RUNNING.lock_or_recover();
    let running = guard.as_ref().ok_or_else(|| t("pill.kvm.off").to_string())?;
    if running.service.id() == id {
        return Err(t("pill.kvm.ownIdError").to_string());
    }
    let name = name.unwrap_or_else(|| t("pill.kvm.theOther").to_string());
    start_pairing(running.service.clone(), running.rt.handle().clone(), id, name);
    Ok(())
}

/// Empieza el vínculo de 6 dígitos con `id`: espera su código y lo manda.
/// Aborta lo que estuviera en curso (otro vínculo o una resolución).
fn start_pairing(service: Arc<Service>, rt: tokio::runtime::Handle, id: EndpointId, name: String) {
    let (code_tx, code_rx) = oneshot::channel::<String>();
    {
        let mut state = STATE.lock_or_recover();
        abort_pairing_locked(&mut state);
        state.notice = None;
        state.pairing = Some(Pairing { id, name, asking: false, code: Some(code_tx), task: None });
    }
    let task = rt.spawn(async move {
        // Se espera recién cuando el otro ya muestra su código.
        let code = async move {
            if let Some(pairing) = STATE.lock_or_recover().pairing.as_mut().filter(|p| p.id == id) {
                pairing.asking = true;
            }
            code_rx.await.map_err(|_| anyhow::anyhow!("cancelado"))
        };
        let _ = service.pair(id, code).await;
    });
    if let Some(pairing) = STATE.lock_or_recover().pairing.as_mut().filter(|p| p.id == id) {
        pairing.task = Some(task.abort_handle());
    }
}

/// Resuelve un código corto en el directorio y, con el id real que trae,
/// empieza el vínculo de 6 dígitos de siempre. Tarda unos segundos (derivar
/// el código + preguntar en la red): corre fuera del hilo de la ventana.
fn pair_with_invite(input: &str) -> Result<(), String> {
    let code = InviteCode::parse(input).map(|code| code.display()).ok_or_else(|| t("pill.kvm.badId").to_string())?;
    let guard = RUNNING.lock_or_recover();
    let running = guard.as_ref().ok_or_else(|| t("pill.kvm.off").to_string())?;
    let (service, rt) = (running.service.clone(), running.rt.handle().clone());
    let gen = {
        let mut state = STATE.lock_or_recover();
        abort_pairing_locked(&mut state);
        state.notice = None;
        state.pair_gen += 1;
        let gen = state.pair_gen;
        state.resolving = Some(Resolving { code: code.clone(), task: None, gen });
        gen
    };
    let task = {
        let (service, code) = (service, code.clone());
        rt.clone().spawn(async move {
            match service.resolve_invite(&code).await {
                Err(error) => {
                    // Sin el código en el registro: nunca se publica ni se manda.
                    tracing::warn!("computadores: no se resolvió la invitación: {error:#}");
                    let mut state = STATE.lock_or_recover();
                    state.resolving = None;
                    state.notice = Some(Notice::Error(t("pill.kvm.inviteNotFound").to_string()));
                }
                Ok((id, name)) => {
                    if service.id() == id {
                        let mut state = STATE.lock_or_recover();
                        state.resolving = None;
                        state.notice = Some(Notice::Error(t("pill.kvm.ownIdError").to_string()));
                        return;
                    }
                    // Otro intento (o el usuario que canceló) invalidó este:
                    // no se arranca el vínculo a escondidas.
                    let ours = STATE.lock_or_recover().resolving.as_ref().is_some_and(|r| r.gen == gen);
                    if ours {
                        start_pairing(service, rt, id, name);
                    }
                }
            }
        })
    };
    // start_pairing ya limpió `resolving` si alcanzó a arrancar; si este
    // todavía es el mismo, guarda cómo abortarlo.
    if let Some(resolving) = STATE.lock_or_recover().resolving.as_mut().filter(|r| r.code == code && r.gen == gen) {
        resolving.task = Some(task.abort_handle());
    }
    Ok(())
}

/// Aborta el vínculo y la resolución en curso, si los hay.
fn abort_pairing_locked(state: &mut State) {
    if let Some(task) = state.pairing.take().and_then(|p| p.task) {
        task.abort();
    }
    if let Some(task) = state.resolving.take().and_then(|r| r.task) {
        task.abort();
    }
}

/// El código que muestra el otro equipo.
pub fn submit_code(code: &str) {
    let code: String = code.chars().filter(char::is_ascii_digit).collect();
    let mut state = STATE.lock_or_recover();
    if let Some(pairing) = state.pairing.as_mut() {
        if let Some(tx) = pairing.code.take() {
            let _ = tx.send(code);
            pairing.asking = false;
        }
    }
}

pub fn cancel_pair() {
    let mut state = STATE.lock_or_recover();
    abort_pairing_locked(&mut state);
}

/// El id de este equipo, si el servicio está arriba (es el que llevan los
/// documentos `layout3` y el que muestra Ajustes para vincular).
pub fn this_id() -> Option<String> {
    with_service(|service| service.id().to_string())
}

/// El documento `layout3` vigente, si el servicio está arriba: el orden
/// libre de las pantallas, derivado de los lados viejos si nunca se guardó.
pub fn layout3() -> Option<Layout3> {
    with_service(|service| service.layout3())
}

/// El documento vigente aunque el servicio esté apagado: el guardado en
/// `share.json` (el lienzo lo dibuja igual, en pausa).
pub(crate) fn layout3_or_prefs() -> Layout3 {
    layout3().unwrap_or_else(|| load_prefs().layout3)
}

/// El id de este equipo: el del servicio si está arriba, o el guardado la
/// última vez que arrancó.
pub(crate) fn this_id_text() -> Option<String> {
    this_id().or_else(|| load_prefs().own_id.clone())
}

/// Los rectángulos guardados de los celulares en el lienzo (solo locales:
/// jamás van al documento compartido `layout3`).
pub(crate) fn phone_rects() -> BTreeMap<String, DeviceRect> {
    load_prefs().phone_rects
}

/// Guarda el rectángulo de un celular sin más (lo usa el puente al poner
/// y al girar; la reconciliación sigue sola en `phone_cursor::refresh`).
pub(crate) fn store_phone_rect(id: &str, rect: &DeviceRect) {
    edit_prefs(|prefs| {
        prefs.phone_rects.insert(id.to_string(), rect.clone());
    });
}

/// Guarda el rectángulo de un celular y repone el virtual en kvm con la
/// posición nueva (lo usa el lienzo al soltar un arrastre).
pub(crate) fn set_phone_rect(id: &str, rect: DeviceRect) {
    store_phone_rect(id, &rect);
    crate::phone_cursor::refresh();
}

/// Quita el rectángulo guardado de un celular desvinculado.
pub(crate) fn remove_phone_rect(id: &str) {
    edit_prefs(|prefs| {
        prefs.phone_rects.remove(id);
    });
}

/// El documento vigente con este equipo siempre presente (en sus pantallas
/// si no está guardado, como lo hace kvm al juntar los virtuales) y su id.
/// El lienzo y el puente del celular parten de aquí, para que el celular
/// quede en el mismo lugar en los dos.
pub(crate) fn placing_doc() -> (Layout3, String) {
    let mut doc = layout3_or_prefs();
    let this_id = this_id_text().unwrap_or_else(|| "este-pc".to_string());
    if !doc.devices.iter().any(|d| d.id == this_id) {
        let r = atic_kvm::sys::screens().bounds().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 });
        doc.devices.insert(0, DeviceRect { id: this_id.clone(), x: r.x, y: r.y, w: r.w, h: r.h, rot: 0 });
    }
    (doc, this_id)
}

/// El documento para el lienzo: el vigente más los celulares vinculados
/// como rectángulos (con la opción prendida), con el id de este equipo y
/// la lista de celulares (id, nombre, conectado). El documento compartido
/// queda intacto: esto es una copia local para dibujar y arrastrar; al
/// guardar la posición de un equipo se vuelve a leer el documento del
/// servicio (sin celulares) y la del celular va a su campo aparte.
pub fn canvas_doc() -> (Layout3, String, Vec<(String, String, bool)>) {
    let (doc, this_id) = placing_doc();
    let mut phones: Vec<(String, String, bool)> = Vec::new();
    let mut rects: Vec<(String, DeviceRect)> = Vec::new();
    if crate::phone::cursor_enabled() {
        let stored = phone_rects();
        let mut placed = doc.devices.clone();
        for (id, name) in crate::phone::paired_phones() {
            let size = crate::phone_cursor::known_size(&id).map_or((1080.0, 2400.0), |(w, h)| (f64::from(w), f64::from(h)));
            let rect = crate::phone_cursor::effective_rect(stored.get(&id), &doc, &this_id, &id, size, &placed);
            placed.push(rect.clone());
            phones.push((id.clone(), name, crate::phone_cursor::is_connected(&id)));
            rects.push((id, rect));
        }
    }
    let doc = crate::phone_cursor::merged_doc(&doc, &this_id, &rects);
    (doc, this_id, phones)
}

/// Guarda el documento `layout3` y se lo pasa al servicio, que sube su
/// revisión y lo manda a los demás equipos que comparten.
/// Se guarda el documento como quedó en el servicio (con su `rev` ya subido),
/// para que al arrancar no parezca más viejo de lo que es.
pub fn set_layout3(doc: Layout3) {
    let saved = with_service(|service| {
        service.set_layout3(doc.clone());
        service.layout3()
    })
    .unwrap_or(doc);
    edit_prefs(|prefs| prefs.layout3 = saved);
}

/// Deja a `peer` en el documento (a la derecha del propio si faltaba),
/// guardándolo si hubo que agregarlo. Sin servicio no hay documento que
/// tocar: el lugar se resuelve al arrancar.
fn ensure_in_layout(peer: &str) {
    let (Some(this), Some(current)) = (this_id(), layout3()) else { return };
    let doc = doc_with_peer(&current, &this, peer);
    if doc != current {
        set_layout3(doc);
    }
}

/// Usar (o dejar de usar) este mouse y teclado en `id`. Varios equipos a la
/// vez: prender uno no apaga a los otros. El documento siempre tiene una
/// posición para el otro (si faltaba, entra a la derecha del propio), así
/// que ya no hace falta elegir el lado antes.
pub fn set_sharing(id: &str, on: bool) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    if on {
        ensure_in_layout(id);
    }
    match with_service(|service| service.set_share(peer, on)) {
        Some(Ok(())) => {
            set_notice(None);
            edit_prefs(|prefs| {
                if on {
                    if !prefs.shares.iter().any(|s| s == id) {
                        prefs.shares.push(id.to_string());
                    }
                } else {
                    prefs.shares.retain(|s| s != id);
                }
            });
        }
        Some(Err(_)) => set_notice(Some(Notice::Permission)),
        // Sin servicio: queda guardado y se aplica al arrancar.
        None => {
            edit_prefs(|prefs| {
                if on {
                    if !prefs.shares.iter().any(|s| s == id) {
                        prefs.shares.push(id.to_string());
                    }
                } else {
                    prefs.shares.retain(|s| s != id);
                }
            });
        }
    }
}

/// De qué lado de este está `id`. Si se comparte con él, sigue con el lado
/// nuevo, y se le avisa al otro para que allá quede igual. No empieza a
/// compartir (eso es el interruptor).
pub fn set_side(id: &str, side: Side) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    let placement = with_service(|service| service.set_side(peer, side)).unwrap_or_else(|| {
        let rev = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        Placement { side, rev }
    });
    // El servicio pegó a ese equipo de ese lado en el documento: se guarda.
    let doc = with_service(|service| service.layout3());
    edit_prefs(|prefs| {
        prefs.sides.insert(id.to_string(), placement);
        if let Some(doc) = doc {
            prefs.layout3 = doc;
        }
    });
    if matches!(STATE.lock_or_recover().notice, Some(Notice::Info(_))) {
        set_notice(None);
    }
}

/// «Usar ese»: este equipo toma el lado que dice el otro.
pub fn use_claim(id: &str) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    if let Some(side) = with_service(|service| service.claim(&peer)).flatten() {
        set_side(id, side);
    }
}

/// Deja de aceptar a `id` (hay que volver a vincularse).
pub fn forget(id: &str) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    crate::migrate::forgot(id);
    if let Some(Err(error)) = with_service(|service| service.forget(&peer)) {
        set_notice(Some(Notice::Error(format!("{error:#}"))));
        return;
    }
    edit_prefs(|prefs| prefs.forget(id));
}

pub fn set_clipboard(on: bool) {
    edit_prefs(|prefs| {
        prefs.clipboard = on;
        prefs.clipboard_with.clear();
    });
    with_service(|service| service.set_clipboard(on));
}

pub fn dismiss_notice() {
    set_notice(None);
}

/// Trae el cursor de vuelta a este equipo, como el atajo para volver
/// (Ctrl+Alt+Esc; en macOS, ⌃⌥Esc): sirve desde el notch, sin tocar el teclado.
pub fn come_back() {
    with_service(|service| service.come_back());
}

/// Reintenta conectar con `id` ahora (el botón «Reintentar» del panel).
/// Mientras dura el intento, su fila va con `connecting` prendido.
pub fn retry(id: &str) {
    let Ok(peer) = id.parse::<EndpointId>() else { return };
    let (rt, service) = {
        let guard = RUNNING.lock_or_recover();
        let Some(running) = guard.as_ref() else { return };
        (running.rt.handle().clone(), running.service.clone())
    };
    STATE.lock_or_recover().connecting.insert(id.to_string());
    rt.spawn(async move {
        if let Err(error) = service.connect(peer).await {
            tracing::warn!(error = %format!("{error:#}"), "computadores: no se pudo reconectar");
        }
        STATE.lock_or_recover().connecting.remove(&peer.to_string());
    });
}

/// El último acercamiento de un cursor ajeno al borde de este equipo, si lo
/// hubo: lo lee el overlay para dibujar la franja que avisa (`cross_overlay.rs`).
pub fn approach() -> Option<ApproachNow> {
    STATE.lock_or_recover().approach.clone()
}

/// El arrastre de archivos armado en el borde, si lo hay. Barato a propósito
/// (sin leer preferencias ni el servicio): la pill lo pregunta en cada sondeo
/// para abrir el escudo del borde (`edge_drop.rs`) sin esperar al bloque
/// periódico que lee [`status`].
pub fn drag_hint_now() -> Option<DragHint> {
    STATE.lock_or_recover().live.drag.as_ref().map(|(id, name, count)| DragHint {
        id: id.to_string(),
        name: name.clone(),
        count: *count,
    })
}

/// Si el servicio está arriba ahora. Barato, para el mismo sondeo del escudo
/// del borde (`edge_drop.rs`): al apagarse compartir, la ventana se cierra.
pub fn serving() -> bool {
    RUNNING.lock_or_recover().is_some()
}

/// Si otro equipo controla este (el `controlled` de [`status`]). Barato, para el
/// sondeo de las teclas (`key_hud.rs`).
pub fn controlled_now() -> bool {
    STATE.lock_or_recover().live.controlled.is_some()
}

/// Cuándo fue algo, en palabras cortas: «ahora», «hace 2 min», «hace 3 h»,
/// «hace 2 días» (para el «visto por última vez» de un equipo). Una hora que
/// quedó en el futuro se dice «ahora».
pub fn ago_text(at: SystemTime) -> String {
    let secs = SystemTime::now().duration_since(at).map_or(0, |d| d.as_secs());
    if secs < 60 {
        return t("pill.devices.ago.now").to_string();
    }
    let (one, many, n) = if secs < 3_600 {
        ("pill.devices.ago.minute", "pill.devices.ago.minutes", secs / 60)
    } else if secs < 86_400 {
        ("pill.devices.ago.hour", "pill.devices.ago.hours", secs / 3_600)
    } else {
        ("pill.devices.ago.day", "pill.devices.ago.days", secs / 86_400)
    };
    tf(if n == 1 { one } else { many }, &[("n", &n)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_json_sin_campos_trae_el_portapapeles_prendido() {
        let prefs: Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs, Prefs::default());
        assert!(prefs.clipboard);
        assert_eq!(prefs.enabled, None);
    }

    /// La migración al «Pausar»: el `enabled: false` guardado es la pausa, y
    /// lo demás (prendido o nunca tocado) no queda en pausa.
    #[test]
    fn enabled_apagado_es_pausa_y_lo_otro_no() {
        let off: Prefs = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert!(off.paused());
        let on: Prefs = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(!on.paused());
        let never: Prefs = serde_json::from_str("{}").unwrap();
        assert!(!never.paused());
    }

    /// `last_seen`: un `share.json` viejo (sin la clave) se lee vacío y uno
    /// nuevo viaja como ms desde 1970 por equipo.
    #[test]
    fn last_seen_viaja_en_share_json_y_el_viejo_no_lo_trae() {
        let old: Prefs = serde_json::from_str(r#"{"enabled":true,"clipboard":false}"#).unwrap();
        assert!(old.last_seen.is_empty());
        assert_eq!(old.last_seen_at("a"), None);
        let mut prefs = Prefs::default();
        prefs.last_seen.insert("a".into(), 1_700_000_000_000);
        assert_eq!(
            prefs.last_seen_at("a"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""last_seen":{"a":1700000000000}"#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.last_seen_at("a"), prefs.last_seen_at("a"));
        assert_eq!(back.last_seen_at("b"), None);
        // Al tocar un equipo queda anotado ahora.
        prefs.touch_seen("b");
        let at = prefs.last_seen_at("b").expect("recién tocado");
        assert!(SystemTime::now().duration_since(at).unwrap() < Duration::from_secs(2));
    }

    /// Los rectángulos de los celulares: un `share.json` viejo (sin la
    /// clave) se lee vacío, y el campo viaja aparte del documento
    /// compartido (nunca dentro de `layout3`).
    #[test]
    fn los_rectangulos_del_celular_viajan_aparte_del_documento() {
        let old: Prefs = serde_json::from_str(r#"{"enabled":true,"clipboard":false}"#).unwrap();
        assert!(old.phone_rects.is_empty());
        assert_eq!(old.own_id, None);
        let mut prefs = Prefs::default();
        prefs.layout3.devices.push(DeviceRect { id: "yo".into(), x: 0., y: 0., w: 1920., h: 1080., rot: 0 });
        prefs
            .phone_rects
            .insert("cel".into(), DeviceRect { id: "cel".into(), x: 1920., y: 270., w: 243., h: 540., rot: 0 });
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""phone_rects":{"cel":"#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.phone_rects, prefs.phone_rects);
        // En el documento compartido el celular no aparece.
        assert!(!serde_json::to_string(&back.layout3).unwrap().contains("cel"));
    }

    /// La actividad guarda solo lo último (5), del más nuevo al más viejo.
    #[test]
    fn la_actividad_guarda_lo_ultimo_cinco_del_mas_nuevo_al_viejo() {
        let at = SystemTime::now();
        let mk = |i: u64| Activity {
            kind: ActivityKind::ClipText,
            id: "a".into(),
            name: format!("eq{i}"),
            detail: None,
            at: at + Duration::from_secs(i),
        };
        let mut list: Vec<Activity> = Vec::new();
        for i in 0..7 {
            push_activity(&mut list, mk(i));
        }
        assert_eq!(list.len(), 5);
        let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["eq6", "eq5", "eq4", "eq3", "eq2"]);
    }

    #[test]
    fn el_detalle_de_archivos_es_el_primero_y_cuenta_el_resto() {
        assert_eq!(file_detail(&[]), None);
        assert_eq!(file_detail(&[PathBuf::from("/tmp/captura.png")]).as_deref(), Some("captura.png"));
        assert_eq!(
            file_detail(&[PathBuf::from("/tmp/captura.png"), PathBuf::from("/tmp/otra.pdf")]).as_deref(),
            Some("captura.png +1")
        );
    }

    #[test]
    fn ago_text_dice_minutos_horas_y_dias() {
        let now = SystemTime::now();
        // Solo el número manda: la frase cambia con el idioma.
        assert!(ago_text(now - Duration::from_secs(2 * 60)).contains('2'), "{}", ago_text(now - Duration::from_secs(120)));
        assert!(ago_text(now - Duration::from_secs(60)).contains('1'));
        assert!(ago_text(now - Duration::from_secs(3 * 3_600)).contains('3'));
        assert!(ago_text(now - Duration::from_secs(2 * 86_400)).contains('2'));
        assert!(ago_text(now - Duration::from_secs(86_400)).contains('1'));
        // Recién pasado (o en el futuro): sin número.
        assert!(!ago_text(now).chars().any(|c| c.is_ascii_digit()), "{}", ago_text(now));
    }

    #[test]
    fn el_lado_se_guarda_por_equipo() {
        let mut prefs = Prefs::default();
        // Nadie lo eligió: no se inventa uno.
        assert_eq!(prefs.side("a"), None);
        prefs.sides.insert("a".into(), Placement { side: Side::Top, rev: 7 });
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""a":{"side":"top","rev":7}"#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.side("a"), Some(Side::Top));
        assert_eq!(back.sides["a"].rev, 7);
        assert_eq!(back.side("b"), None);
    }

    /// El `share.json` de antes guardaba solo el lado: se lee con `rev` 0 y
    /// no se pierde nada más.
    #[test]
    fn share_json_viejo_se_lee() {
        let old = r#"{"enabled":true,"share":"a","sides":{"a":"left","b":"bottom"},"clipboard":false}"#;
        let prefs: Prefs = serde_json::from_str(old).unwrap();
        assert_eq!(prefs.enabled, Some(true));
        assert_eq!(prefs.shares, ["a"]);
        assert!(!prefs.clipboard);
        assert_eq!(prefs.sides["a"], Placement { side: Side::Left, rev: 0 });
        assert_eq!(prefs.sides["b"], Placement { side: Side::Bottom, rev: 0 });
        // Mezclado (uno ya guardado con la versión nueva) también.
        let mixed: Prefs = serde_json::from_str(r#"{"sides":{"a":"left","b":{"side":"top","rev":9}}}"#).unwrap();
        assert_eq!(mixed.sides["b"], Placement { side: Side::Top, rev: 9 });
    }

    /// La migración `share` (uno solo) → `shares` (varios): el viejo queda
    /// como lista de uno, el nuevo manda si viene y sin ninguno va vacío.
    /// Al guardar sale también la clave vieja con el primero: una versión
    /// anterior que lea el archivo sigue compartiendo con ese equipo.
    #[test]
    fn share_viejo_migra_a_shares_y_el_nuevo_manda() {
        let old: Prefs = serde_json::from_str(r#"{"share":"a"}"#).unwrap();
        assert_eq!(old.shares, ["a"]);
        let none: Prefs = serde_json::from_str(r#"{"share":null}"#).unwrap();
        assert!(none.shares.is_empty());
        let new: Prefs = serde_json::from_str(r#"{"shares":["a","b"]}"#).unwrap();
        assert_eq!(new.shares, ["a", "b"]);
        let both: Prefs = serde_json::from_str(r#"{"share":"a","shares":["b"]}"#).unwrap();
        assert_eq!(both.shares, ["b"]);
        let json = serde_json::to_string(&old).unwrap();
        assert!(json.contains(r#""shares":["a"]"#), "{json}");
        assert!(json.contains(r#""share":"a""#), "{json}");
        let two: Prefs = serde_json::from_str(r#"{"shares":["b","c"]}"#).unwrap();
        let json = serde_json::to_string(&two).unwrap();
        assert!(json.contains(r#""share":"b""#), "{json}");
        let empty = serde_json::to_string(&Prefs::default()).unwrap();
        assert!(empty.contains(r#""share":null"#), "{empty}");
    }

    /// `layout3` en `share.json`: el viejo sin la clave se lee vacío y el
    /// nuevo viaja con sus rectángulos.
    #[test]
    fn layout3_viaja_en_share_json_y_el_viejo_no_lo_trae() {
        let old: Prefs = serde_json::from_str(r#"{"enabled":true,"clipboard":false}"#).unwrap();
        assert_eq!(old.layout3, Layout3::default());
        let mut prefs = Prefs::default();
        prefs.layout3 = Layout3 {
            rev: 7,
            devices: vec![
                DeviceRect { id: "yo".into(), x: 0., y: 0., w: 1920., h: 1080., rot: 0 },
                DeviceRect { id: "otro".into(), x: 1920., y: -100., w: 1280., h: 800., rot: 90 },
            ],
        };
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""layout3":{"rev":7,"devices":"#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.layout3, prefs.layout3);
    }

    /// El lugar por defecto de un equipo que falta en el documento: pegado
    /// a la derecha del propio y centrado (mismo tamaño: alineado).
    #[test]
    fn el_equipo_que_falta_entra_a_la_derecha_del_propio() {
        let doc = Layout3 {
            rev: 0,
            devices: vec![DeviceRect { id: "yo".into(), x: 100., y: 50., w: 800., h: 600., rot: 0 }],
        };
        let next = doc_with_peer(&doc, "yo", "otro");
        let peer = next.devices.iter().find(|d| d.id == "otro").expect("quedó el otro");
        assert_eq!((peer.x, peer.y, peer.w, peer.h), (900., 50., 800., 600.));
        // Si ya está, el documento no se toca.
        assert_eq!(doc_with_peer(&next, "yo", "otro"), next);
        // Y del lado que se pida (el que reclama un equipo viejo).
        let left = doc_with_peer_side(&doc, "yo", "otro", Side::Left);
        let peer = left.devices.iter().find(|d| d.id == "otro").unwrap();
        assert_eq!((peer.x, peer.y), (-700., 50.));
        // Sin el propio: se parte de un rectángulo nominal y el otro va igual.
        // Un segundo equipo sin lugar no queda encima del primero.
        let third = doc_with_peer(&next, "yo", "tercero");
        let at = |doc: &Layout3, id: &str| doc.devices.iter().find(|d| d.id == id).map(|d| (d.x, d.y)).unwrap();
        assert_ne!(at(&third, "tercero"), at(&third, "otro"));
        let bare = doc_with_peer(&Layout3::default(), "yo", "otro");
        assert_eq!(bare.devices.len(), 2);
        assert_eq!(to_side(&bare, "yo", "otro"), Some(Side::Right));
    }

    /// El `share.json` de antes no trae `screen`: se lee con el mapa vacío
    /// (todo se pregunta) y cada valor viaja como `never`/`ask`/`always`.
    #[test]
    fn el_acceso_a_la_pantalla_viaja_en_share_json() {
        let old: Prefs = serde_json::from_str(r#"{"enabled":true,"clipboard":false}"#).unwrap();
        assert!(old.screen.is_empty());
        assert_eq!(old.screen_access("a"), ScreenAccess::Ask);
        let mut prefs = Prefs::default();
        prefs.screen.insert("a".into(), ScreenAccess::Never);
        prefs.screen.insert("b".into(), ScreenAccess::Ask);
        prefs.screen.insert("c".into(), ScreenAccess::Always);
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""a":"never""#), "{json}");
        assert!(json.contains(r#""b":"ask""#), "{json}");
        assert!(json.contains(r#""c":"always""#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.screen_access("a"), ScreenAccess::Never);
        assert_eq!(back.screen_access("b"), ScreenAccess::Ask);
        assert_eq!(back.screen_access("c"), ScreenAccess::Always);
        assert_eq!(back.screen_access("d"), ScreenAccess::Ask);
    }

    /// Sin `screen_control` (un `share.json` viejo) nadie puede controlar;
    /// con la clave, viaja como conjunto de ids.
    #[test]
    fn el_control_de_pantalla_viaja_en_share_json_y_apaga_por_defecto() {
        let old: Prefs = serde_json::from_str(r#"{"enabled":true,"clipboard":false}"#).unwrap();
        assert!(old.screen_control.is_empty());
        let mut prefs = Prefs::default();
        prefs.screen_control.insert("a".into());
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""screen_control":["a"]"#), "{json}");
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert!(back.screen_control.contains("a"));
        assert!(!back.screen_control.contains("b"));
    }

    /// Al poner el acceso en «No», el control de ese equipo queda apagado
    /// (guardado): sin ver la pantalla, no puede controlarla.
    #[test]
    fn nunca_apaga_el_control_de_pantalla() {
        let mut prefs = Prefs::default();
        prefs.screen_control.insert("a".into());
        prefs.set_screen_access("a", ScreenAccess::Always);
        assert!(prefs.screen_control.contains("a"));
        prefs.set_screen_access("a", ScreenAccess::Never);
        assert_eq!(prefs.screen_access("a"), ScreenAccess::Never);
        assert!(!prefs.screen_control.contains("a"));
    }

    #[test]
    fn olvidar_un_equipo_le_quita_la_pantalla_y_el_control() {
        let mut prefs = Prefs::default();
        for id in ["a", "b"] {
            prefs.set_screen_access(id, ScreenAccess::Always);
            prefs.screen_control.insert(id.into());
        }
        prefs.forget("a");
        assert_eq!(prefs.screen_access("a"), ScreenAccess::Ask);
        assert!(!prefs.screen_control.contains("a"));
        // El otro queda igual.
        assert_eq!(prefs.screen_access("b"), ScreenAccess::Always);
        assert!(prefs.screen_control.contains("b"));
    }

    #[test]
    fn lo_que_queda_para_vincular_se_dice_en_minutos_hacia_arriba() {
        let open = |millis| PairWindow::from(PairingState::Open(Duration::from_millis(millis)));
        assert_eq!(open(299_990), PairWindow::Open { minutes: 5 });
        assert_eq!(open(240_000), PairWindow::Open { minutes: 4 });
        assert_eq!(open(500), PairWindow::Open { minutes: 1 });
        assert_eq!(PairWindow::from(PairingState::Locked(Duration::from_secs(61))), PairWindow::Locked { minutes: 2 });
        assert_eq!(PairWindow::from(PairingState::Closed), PairWindow::Closed);
    }

    /// Dos ids válidos: el neutro y el punto base de ed25519.
    fn ids() -> (EndpointId, EndpointId) {
        let mut one = [0u8; 32];
        one[0] = 1;
        let mut base = [0x66u8; 32];
        base[0] = 0x58;
        (EndpointId::from_bytes(&one).unwrap(), EndpointId::from_bytes(&base).unwrap())
    }

    fn text(live: &Live, now: Instant) -> Option<String> {
        live.tab(now).map(|(text, _)| text)
    }

    fn peer(name: &str, connected: bool, sharing: bool) -> PeerRow {
        PeerRow {
            id: name.into(),
            name: name.into(),
            mac: true,
            connected,
            side: Some(Side::Right),
            claim: None,
            sharing,
            screen: false,
            screen_access: ScreenAccess::Ask,
            screen_control: false,
            can_control: false,
            route: None,
            rtt_ms: None,
            last_seen: None,
            connecting: false,
            migrate: false,
        }
    }

    #[test]
    fn los_archivos_avisan_en_el_tab_y_lo_recibido_se_puede_mostrar() {
        let (mac, _) = ids();
        let now = Instant::now();
        let mut live = Live::default();
        live.event(
            &Event::FilesSending { xfer: 1, id: mac, name: "Mac".into(), count: 3, bytes: 10, purpose: Purpose::Drop },
            now,
        );
        let sending = text(&live, now).unwrap();
        assert!(sending.contains("Mac") && sending.contains('3'));
        assert!(live.showing(now).unwrap().path.is_none());
        // Lo que llega con el cursor allá se dice al volver, con su ruta.
        live.event(&Event::Away { id: mac, name: "Mac".into() }, now);
        let file = PathBuf::from("/tmp/informe.pdf");
        live.event(
            &Event::FilesReceived { xfer: 2, id: mac, name: "Mac".into(), paths: vec![file.clone()], purpose: Purpose::Drop },
            now,
        );
        assert!(text(&live, now).unwrap().contains("Mac"));
        assert!(live.showing(now).is_some_and(|said| said.kind == NoteKind::Sending));
        let back = now + Duration::from_secs(1);
        live.event(&Event::Home, back);
        assert_eq!(live.showing(back).and_then(|said| said.path.clone()), Some(file));
        assert!(live.showing(back + NOTE_FOR).is_none());
        // Un error se dice aunque no se sepa de quién.
        live.event(&Event::FilesFailed { xfer: None, reason: "x".into() }, back);
        assert!(live.showing(back).is_some_and(|said| said.kind == NoteKind::FilesFailed));
    }

    #[test]
    fn otro_envio_borra_el_error_anterior_y_no_el_aviso_de_permisos() {
        let mut notice = Some(Notice::Error("venció el plazo".into()));
        clear_error(&mut notice);
        assert!(notice.is_none());
        let mut notice = Some(Notice::Permission);
        clear_error(&mut notice);
        assert!(matches!(notice, Some(Notice::Permission)));
    }

    #[test]
    fn el_vistazo_dice_primero_donde_anda_el_cursor() {
        let mut status = Status::default();
        assert_eq!(status.headline(), Headline::Off);
        status.enabled = true;
        assert_eq!(status.headline(), Headline::Starting);
        status.running = true;
        assert_eq!(status.headline(), Headline::NoPeers);
        status.peers = vec![peer("A", false, false), peer("B", false, false)];
        assert_eq!(status.headline(), Headline::Offline);
        // Conectados los dos: manda el que usa este mouse y teclado.
        status.peers = vec![peer("A", true, false), peer("B", true, true)];
        assert_eq!(status.headline(), Headline::Connected("B".into()));
        status.peers[1].sharing = false;
        assert_eq!(status.headline(), Headline::Connected("A".into()));
        status.controlled = Some("A".into());
        assert_eq!(status.headline(), Headline::Controlled("A".into()));
        status.away = Some("B".into());
        assert_eq!(status.headline(), Headline::Away("B".into()));
        // Apagado gana a todo.
        status.enabled = false;
        assert_eq!(status.headline(), Headline::Off);
    }

    #[test]
    fn en_pausa_el_titular_es_off_aunque_aparezca_prendido() {
        let mut status = Status::default();
        status.enabled = true;
        status.running = true;
        status.peers = vec![peer("A", true, false)];
        assert_eq!(status.headline(), Headline::Connected("A".into()));
        status.paused = true;
        assert_eq!(status.headline(), Headline::Off);
    }

    #[test]
    fn el_tab_dice_donde_anda_el_cursor() {
        let (mac, pc) = ids();
        let now = Instant::now();
        let mut live = Live::default();
        assert_eq!(live.tab(now), None);
        live.event(&Event::Away { id: mac, name: "Mac de Chris".into() }, now);
        let away = text(&live, now).unwrap();
        assert!(away.contains("Mac de Chris"));
        live.event(&Event::Home, now);
        assert_eq!(live.tab(now), None);
        live.event(&Event::Controlled { id: pc, name: "LENOVOIDEAPAD3".into(), on: true }, now);
        // Un nombre de hasta `TAB_NAME` letras cabe entero; uno más largo se corta.
        assert!(text(&live, now).unwrap().contains("LENOVOIDEAPAD3") && !text(&live, now).unwrap().contains('…'));
        let long = Event::Controlled { id: pc, name: "LENOVOIDEAPAD3-OFICINA".into(), on: true };
        live.event(&long, now);
        assert!(text(&live, now).unwrap().contains("LENOVOIDEAPAD3…"));
        live.event(&Event::Controlled { id: pc, name: "LENOVOIDEAPAD3".into(), on: true }, now);
        // Otro equipo que suelta no borra al que sigue aquí.
        live.event(&Event::Controlled { id: mac, name: "Mac de Chris".into(), on: false }, now);
        assert!(live.tab(now).is_some());
        live.event(&Event::Controlled { id: pc, name: "LENOVOIDEAPAD3".into(), on: false }, now);
        assert_eq!(live.tab(now), None);
    }

    #[test]
    fn un_aviso_dura_poco_y_no_se_repite_seguido() {
        let (mac, _) = ids();
        let now = Instant::now();
        let mut live = Live::default();
        live.event(&Event::Connected { id: mac, name: "Mac".into() }, now);
        assert!(live.tab(now).is_some());
        assert_eq!(live.tab(now + NOTE_FOR), None);
        // Se corta y vuelve: avisa que se cortó, pero el «conectado» de nuevo no.
        let later = now + Duration::from_secs(10);
        live.event(&Event::Disconnected { id: mac, name: "Mac".into() }, later);
        let gone = text(&live, later).unwrap();
        live.event(&Event::Connected { id: mac, name: "Mac".into() }, later + Duration::from_secs(1));
        assert_eq!(text(&live, later + Duration::from_secs(1)).unwrap(), gone);
        // Pasado el rato, sí.
        let much_later = now + NOTE_QUIET + Duration::from_secs(1);
        live.event(&Event::Connected { id: mac, name: "Mac".into() }, much_later);
        assert_ne!(text(&live, much_later).unwrap(), gone);
    }

    #[test]
    fn lo_copiado_alla_se_avisa_al_volver_y_una_vez() {
        let (mac, _) = ids();
        let now = Instant::now();
        let mut live = Live::default();
        live.event(&Event::Away { id: mac, name: "Mac".into() }, now);
        let away = text(&live, now).unwrap();
        for i in 0..5 {
            live.event(&Event::Clipboard { id: mac, name: "Mac".into(), image: i == 4 }, now);
        }
        // Mientras el cursor está allá, el tab sigue diciendo dónde.
        assert_eq!(text(&live, now).unwrap(), away);
        let back = now + Duration::from_secs(2);
        live.event(&Event::Home, back);
        let copied = text(&live, back).unwrap();
        assert_ne!(copied, away);
        assert_eq!(live.tab(back + NOTE_FOR), None);
        // Copiar de nuevo enseguida no vuelve a avisar.
        live.event(&Event::Clipboard { id: mac, name: "Mac".into(), image: true }, back + Duration::from_secs(5));
        assert_eq!(live.tab(back + Duration::from_secs(5)), None);
    }

    #[test]
    fn lo_devuelto_y_lo_reclamado_avisan_en_el_tab() {
        let (mac, pc) = ids();
        let now = Instant::now();
        // Volvió porque el otro está usando su equipo: el aviso va primero en
        // el tab, con su nombre (llega con el `Home` o justo después).
        let mut live = Live::default();
        live.event(&Event::Away { id: mac, name: "Mac de Chris".into() }, now);
        live.event(&Event::Returned { id: mac, name: "Mac de Chris".into(), reason: ReturnReason::LocalUse }, now);
        let returned = text(&live, now).unwrap();
        assert!(returned.contains("Mac de Chris"), "{returned}");
        assert!(live.showing(now).is_some_and(|said| said.kind == NoteKind::ReturnedLocal));
        // Los otros motivos que avisan dejan su propio aviso.
        for (reason, kind) in [
            (ReturnReason::Busy, NoteKind::Busy),
            (ReturnReason::Blocked, NoteKind::ReturnedBlocked),
            (ReturnReason::ConnectionLost, NoteKind::ReturnedLost),
        ] {
            let mut live = Live::default();
            live.event(&Event::Returned { id: pc, name: "LENOVO".into(), reason }, now);
            assert!(live.showing(now).is_some_and(|said| said.kind == kind), "{kind:?}");
        }
        // Devolverlo con una sacudida no avisa: lo hizo el propio usuario.
        let mut live = Live::default();
        live.event(&Event::Returned { id: mac, name: "Mac de Chris".into(), reason: ReturnReason::Shake }, now);
        assert!(live.showing(now).is_none());
        assert_eq!(live.tab(now), None);
        // El dueño tomó su mouse: se avisa de quién venía el control.
        let mut live = Live::default();
        live.event(&Event::Controlled { id: pc, name: "LENOVO".into(), on: true }, now);
        live.event(&Event::Reclaimed { id: pc, name: "LENOVO".into() }, now);
        let reclaimed = text(&live, now).unwrap();
        assert!(reclaimed.contains("LENOVO"), "{reclaimed}");
        assert!(live.showing(now).is_some_and(|said| said.kind == NoteKind::Reclaimed));
    }

    #[test]
    fn la_tarjeta_de_un_envio_sigue_el_progreso_y_se_va_a_tiempo() {
        let now = Instant::now();
        let mut list: Vec<Transfer> = Vec::new();
        transfer_start(&mut list, 7, "a", "Mac", true, 3, 1000, now);
        // El progreso anima desde la fracción anterior.
        transfer_progress(&mut list, 7, true, 500, 1000, 250, now);
        let t = &list[0];
        assert_eq!(t.fraction(), 0.5);
        assert_eq!(t.from_fraction, 0.0);
        assert_eq!(t.state, TransferState::Running);
        // Se cortó: reconectando, sin vencerse sola.
        transfer_pause(&mut list, 7, now);
        assert_eq!(list[0].state, TransferState::Reconnecting);
        assert!(!transfer_expired(&list[0], now + Duration::from_secs(600)));
        // Vuelve el progreso: en curso de nuevo, desde donde iba.
        transfer_progress(&mut list, 7, true, 750, 1000, 250, now);
        assert_eq!(list[0].state, TransferState::Running);
        assert_eq!(list[0].from_fraction, 0.5);
        // Bien terminado: 100 % y se va a los 3 s.
        let done = transfer_finish(&mut list, 7, TransferState::Done, None, now).unwrap();
        assert_eq!(done.fraction(), 1.0);
        assert!(!transfer_expired(&list[0], now + Duration::from_millis(2999)));
        assert!(transfer_expired(&list[0], now + TRANSFER_DONE_FOR));
        // Un progreso tardío no resucita un envío terminado.
        transfer_progress(&mut list, 7, true, 10, 1000, 1, now);
        assert_eq!(list[0].state, TransferState::Done);
        // Fallado: se queda 6 s con su motivo.
        transfer_start(&mut list, 8, "b", "LENOVO", false, 1, 10, now);
        let _ = transfer_finish(&mut list, 8, TransferState::Failed, Some("sin enlace".into()), now);
        assert_eq!(list[1].reason.as_deref(), Some("sin enlace"));
        assert!(!transfer_expired(&list[1], now + Duration::from_secs(5)));
        assert!(transfer_expired(&list[1], now + TRANSFER_BAD_FOR));
    }

    #[test]
    fn al_reanudar_no_se_duplica_la_tarjeta_ni_la_barra_vuelve_a_cero() {
        let now = Instant::now();
        let mut list: Vec<Transfer> = Vec::new();
        // Lo que llega: empieza, avanza la mitad y se corta.
        transfer_start(&mut list, 9, "a", "Mac", false, 2, 1000, now);
        transfer_progress(&mut list, 9, false, 500, 1000, 250, now);
        transfer_pause(&mut list, 9, now);
        assert_eq!(list[0].state, TransferState::Reconnecting);
        // Al volver la conexión, el servicio reanuda reusando el id local y
        // vuelve a avisar `FilesIncoming` con el total: no es un envío nuevo.
        transfer_start(&mut list, 9, "a", "Mac", false, 2, 1000, now);
        assert_eq!(list.len(), 1, "sin tarjeta duplicada");
        let t = &list[0];
        assert_eq!(t.have, 500, "lo ya pasado se conserva");
        assert_eq!(t.fraction(), 0.5, "la barra no vuelve a cero");
        assert_eq!(t.from_fraction, 0.5, "la animación parte de donde iba");
        assert_eq!(t.state, TransferState::Running);
        // Y un `FilesIncoming` repetido tras terminar tampoco lo resucita.
        let _ = transfer_finish(&mut list, 9, TransferState::Done, None, now);
        transfer_start(&mut list, 9, "a", "Mac", false, 2, 1000, now);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, TransferState::Done);
    }

    #[test]
    fn lo_que_llega_en_pausa_se_ve_en_pausa_y_no_se_vence() {
        let now = Instant::now();
        let mut list: Vec<Transfer> = Vec::new();
        transfer_start(&mut list, 11, "a", "Mac", false, 1, 2048, now);
        transfer_progress(&mut list, 11, false, 1024, 2048, 100, now);
        // `FilesPaused` de un entrante: la tarjeta queda en pausa (con su
        // botón de cancelar, que lee este estado) y no se va sola.
        transfer_pause(&mut list, 11, now);
        assert_eq!(list[0].state, TransferState::Reconnecting);
        assert!(!transfer_expired(&list[0], now + Duration::from_secs(3600)));
        // Cancelado desde ahí: queda cancelado con su tarjeta unos segundos.
        let _ = transfer_finish(&mut list, 11, TransferState::Cancelled, None, now);
        assert_eq!(list[0].state, TransferState::Cancelled);
        assert!(transfer_expired(&list[0], now + TRANSFER_BAD_FOR));
    }

    #[test]
    fn la_velocidad_y_lo_que_falta_se_dicen_en_palabras_cortas() {
        assert!(speed_text(12 * 1024 * 1024 + 1024 * 300).contains("MB/s"));
        assert!(speed_text(2048).contains("KB/s"));
        assert_eq!(speed_text(512), "512 B/s");
        let now = Instant::now();
        let mut t = Transfer {
            xfer: 1,
            id: "a".into(),
            name: "Mac".into(),
            outgoing: true,
            count: 1,
            total: 1000,
            have: 0,
            bps: 0,
            state: TransferState::Running,
            reason: None,
            changed: now,
            from_fraction: 0.0,
            progress_seq: 0,
        };
        // Sin velocidad medida no hay tiempo que decir.
        assert_eq!(eta_text(&t), None);
        t.bps = 10;
        t.total = 1200; // quedan 120 s a 10 B/s: 2 min
        let far = eta_text(&t).unwrap();
        assert!(far.contains('2'), "{far}");
        t.have = 1190; // queda 1 s
        assert!(eta_text(&t).unwrap().contains('1'));
        // Sin total no hay fracción inventada.
        t.total = 0;
        t.have = 0;
        assert_eq!(t.fraction(), 0.0);
    }

    #[test]
    fn el_arrastre_en_el_borde_manda_en_el_tab_hasta_que_se_suelta() {
        let (mac, _) = ids();
        let now = Instant::now();
        let mut live = Live::default();
        live.event(&Event::DragArmed { id: mac, name: "Mac de Chris".into(), count: 3 }, now);
        let armed = text(&live, now).unwrap();
        assert!(armed.contains("Mac de Chris") && armed.contains('3'), "{armed}");
        // No vence como un aviso corto: sigue hasta que se arme/desarme.
        assert_eq!(text(&live, now + NOTE_FOR + Duration::from_secs(60)).as_deref(), Some(armed.as_str()));
        live.event(&Event::DragDisarmed, now);
        assert_eq!(live.tab(now), None);
    }

    #[test]
    fn lo_copiado_que_pesa_mucho_se_avisa_en_el_tab_con_su_peso() {
        let now = Instant::now();
        let mut live = Live::default();
        live.event(&Event::ClipboardTooBig { kind: atic_kvm::ClipKind::Files, size: 20 * 1024 * 1024 }, now);
        assert!(live.showing(now).is_some_and(|said| said.kind == NoteKind::ClipFilesTooBig));
        assert!(text(&live, now).unwrap().contains("20"), "{}", text(&live, now).unwrap());
        let mut live = Live::default();
        live.event(&Event::ClipboardTooBig { kind: atic_kvm::ClipKind::Text, size: 3 * 1024 * 1024 }, now);
        assert!(live.showing(now).is_some_and(|said| said.kind == NoteKind::ClipTextTooBig));
    }
}
