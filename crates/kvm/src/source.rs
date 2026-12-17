//! El equipo con el mouse y el teclado. El gancho de cada sistema
//! (`sys::start_capture`) le pasa cada evento a [`Grab`], que decide al tiro
//! si el sistema lo ve ([`Verdict::Pass`]) o se va al otro equipo
//! ([`Verdict::Swallow`]).
//!
//! - El cursor cruza cuando toca el borde hacia el otro (sin otra pantalla de
//!   este lado) empujando hacia fuera, con la sesión arriba y sin botones
//!   apretados (un arrastre a medias no se parte entre dos equipos).
//! - Mientras está en el otro, el cursor de aquí queda quieto y todo se manda.
//! - Vuelve cuando el otro lo devuelve ([`Grab::back`], o cede con
//!   [`Msg::Yield`](crate::proto::Msg::Yield)), si se cae la sesión, con el
//!   atajo de emergencia Ctrl+Alt+Esc, sacudiendo el mouse o con «Volver»
//!   ([`Grab::recall_with`]). Cada vuelta que no es por el borde deja anotado
//!   su motivo ([`take_return_reason`](Grab::take_return_reason)) para la app.
//! - Las teclas que estaban apretadas aquí al cruzar se sueltan aquí, y las
//!   apretadas en el otro al volver no se sueltan aquí: ningún lado queda con
//!   una tecla pegada.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use iroh::EndpointId;

use crate::keys;
use crate::layout::{Rect, Screens, Side};
use crate::proto::{Button, Msg};
use crate::service::ReturnReason;
use crate::target::{LocalInput, LocalUse};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// El sistema lo procesa como siempre.
    Pass,
    /// Se lo traga el gancho: no llega a nada de este equipo.
    Swallow,
}

/// Lo que le pasa a un arrastre de archivos en el borde de salida: se arma
/// al llegar, se desarma al alejarse y se concreta solo al soltar el botón
/// estando todavía cerca del borde. El equipo es el destino de ese borde
/// (`None` en el modo viejo de un solo lado).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragEdge {
    Armed(Option<EndpointId>),
    Disarmed,
    Dropped(Option<EndpointId>),
}

/// El gancho del arrastre al borde: ver [`DragEdge`].
type DragHook = Box<dyn Fn(DragEdge) + Send + Sync>;

/// A cuántos píxeles del borde por donde se armó un arrastre sigue «armado»
/// (en las coordenadas de esa pantalla); más lejos se desarma.
pub(crate) const DRAG_EDGE_PX: f64 = 48.0;

/// Máquina de estados pura del arrastre al borde: se arma cuando el arrastre
/// (botón izquierdo apretado) llega al borde de salida, se desarma si el
/// cursor se aleja más de [`DRAG_EDGE_PX`] del borde por donde se armó (o el
/// arrastre termina fuera) y se concreta al soltar estando todavía cerca.
/// Después de desarmarse o soltarse se puede volver a armar en el mismo
/// arrastre si el cursor vuelve al borde.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DragMachine {
    armed: Option<(Option<EndpointId>, Side, Rect)>,
}

/// La distancia de `(x, y)` al borde `side` de `screen` (el punto se sujeta
/// a la pantalla, como en `approach_near`).
fn drag_edge_distance(screen: &Rect, side: Side, x: f64, y: f64) -> f64 {
    let (cx, cy) = screen_clamp(screen, x, y);
    match side {
        Side::Left => cx - screen.x,
        Side::Right => screen_right(screen) - cx,
        Side::Top => cy - screen.y,
        Side::Bottom => screen_bottom(screen) - cy,
    }
}

impl DragMachine {
    /// Un movimiento: `dragging` si el botón izquierdo va apretado (solo),
    /// `edge` el borde de salida que contiene al punto empujando hacia fuera
    /// (equipo, lado y pantalla). Devuelve lo que cambió, en orden.
    pub(crate) fn on_move(&mut self, dragging: bool, edge: Option<(Option<EndpointId>, Side, Rect)>, x: f64, y: f64) -> Vec<DragEdge> {
        let mut events = Vec::new();
        if let Some((_, side, screen)) = self.armed {
            if !dragging || drag_edge_distance(&screen, side, x, y) > DRAG_EDGE_PX {
                self.armed = None;
                events.push(DragEdge::Disarmed);
            }
        }
        if self.armed.is_none() && dragging {
            if let Some((peer, side, screen)) = edge {
                self.armed = Some((peer, side, screen));
                events.push(DragEdge::Armed(peer));
            }
        }
        events
    }

    /// Se soltó el botón izquierdo, en `pos` (la última posición conocida del
    /// cursor): `Dropped` si sigue cerca del borde donde estaba armado;
    /// `Disarmed` si se soltó lejos.
    pub(crate) fn on_release(&mut self, pos: Option<(f64, f64)>) -> Option<DragEdge> {
        let (peer, side, screen) = self.armed.take()?;
        match pos {
            Some((x, y)) if drag_edge_distance(&screen, side, x, y) > DRAG_EDGE_PX => Some(DragEdge::Disarmed),
            _ => Some(DragEdge::Dropped(peer)),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }
}

/// Una salida de este equipo hacia otro, ya resuelta desde el documento:
/// por qué franja de este lado (`lo`..`hi`, fracción de este lado) se cruza
/// hacia `peer`, mapeada a `to_lo`..`to_hi` del lado `to_side` (en el lienzo)
/// de ese equipo, cuyo contenido está rotado `to_rot`. Al cruzar se manda el
/// `Enter` con el lado y la fracción ya reorientados al sistema del destino.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrabExit {
    pub peer: Option<EndpointId>,
    pub side: Side,
    pub lo: f64,
    pub hi: f64,
    pub to_lo: f64,
    pub to_hi: f64,
    pub to_side: Side,
    pub gap: f64,
    pub to_rot: u16,
    /// Salida hacia un equipo virtual (solo local, ver
    /// [`crate::service::Service::set_virtual`]): el cursor sí cruza, pero
    /// un arrastre de archivos al borde no se arma hacia él.
    pub es_virtual: bool,
}

/// Tras un [`Msg::Yield`](crate::proto::Msg::Yield) el cursor no vuelve a
/// cruzar por el borde durante esto: quien aplicó el `Yield` está empujando el
/// borde, y sin enfriamiento rebotaría entrando y saliendo sin parar.
const YIELD_COOLDOWN: Duration = Duration::from_millis(1500);

/// Lo mismo tras volver por una sacudida: la mano sigue sacudiendo un momento
/// y el cursor quedó junto al borde, así que volvería a cruzar al instante.
const SHAKE_COOLDOWN: Duration = Duration::from_millis(800);

/// A menos de esto (unidades del cursor del sistema) del borde de cruce, el
/// otro equipo ya puede saber que el cursor se acerca (ver [`approach_near`]).
pub(crate) const APPROACH_ZONE: f64 = 80.0;
/// Como mucho un aviso de cercanía cada tanto: ~30 por segundo (34 ms, para
/// no pasarse). El aviso con `near` 0 al salir de la zona va aparte, una vez.
const APPROACH_INTERVAL: Duration = Duration::from_millis(34);

/// Detector puro de «sacudir el mouse» para traer el cursor de vuelta sin
/// esperar al otro (como Ctrl+Alt+Esc): cuenta cambios de dirección
/// horizontal largos y seguidos.
///
/// - Un «tramo» es el recorrido en una dirección sin cambiar de sentido; un
///   cambio de dirección cuenta solo si el tramo que termina llegó a
///   **30 px** (los vaivenes cortos, de ajustar la mano, no cuentan).
/// - Con **3 cambios contados** dentro de **400 ms** desde el primer tramo,
///   se sacudió. Si la ventana vence antes, la cuenta parte de cero.
/// - Solo se alimenta mientras el cursor está afuera ([`Grab::on_move`]).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Shake {
    /// Dirección del tramo en curso: 1, -1 o 0 (sin tramo).
    dir: i8,
    /// Píxeles recorridos en el tramo en curso.
    run: f64,
    /// Cambios de dirección ya contados en esta ventana.
    flips: u32,
    /// Cuándo empezó el primer tramo de esta ventana.
    window_at: Option<Instant>,
}

/// Cada tramo (sin cambiar de sentido) debe llegar a esto para que el cambio
/// de dirección cuente.
const SHAKE_RUN_PX: f64 = 30.0;
/// Cuántos cambios de dirección contados hacen «sacudir».
const SHAKE_FLIPS: u32 = 3;
/// La ventana en que deben caer los cambios.
const SHAKE_WINDOW: Duration = Duration::from_millis(400);

impl Shake {
    pub(crate) fn feed(&mut self, dx: f64, now: Instant) -> bool {
        if dx == 0.0 {
            return false;
        }
        let dir = if dx > 0.0 { 1 } else { -1 };
        if self.window_at.is_some_and(|at| now.duration_since(at) > SHAKE_WINDOW) {
            self.reset();
        }
        if self.dir == 0 {
            self.dir = dir;
            self.run = dx.abs();
            self.window_at = Some(now);
            return false;
        }
        if dir == self.dir {
            self.run += dx.abs();
            return false;
        }
        let counted = self.run >= SHAKE_RUN_PX;
        self.dir = dir;
        self.run = dx.abs();
        if counted {
            self.flips += 1;
            if self.flips >= SHAKE_FLIPS {
                self.reset();
                return true;
            }
        }
        false
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Si el punto `(x, y)` está a menos de `zone` del borde `side` de `screens`
/// por el tramo que de verdad cruza (el expuesto, como en
/// [`Screens::at_edge`]), a qué fracción de todo ese lado está (`along`, la
/// misma semántica que `Enter.along`) y cuán cerca (`near` = 1 −
/// distancia/`zone`: 1 pegado al borde). Fuera de la zona, `None`.
///
/// El punto se sujeta a su pantalla como en `at_edge` (el gancho de Windows
/// puede darlo un poco más allá del borde: ahí la distancia es 0). Sin
/// asignaciones: solo recorre las pantallas.
pub fn approach_near(screens: &Screens, side: Side, x: f64, y: f64, zone: f64) -> Option<(f64, f32)> {
    if !(zone > 0.0) {
        return None;
    }
    let r = nearest_screen(screens, x, y)?;
    let (cx, cy) = screen_clamp(r, x, y);
    let dist = match side {
        Side::Left => cx - r.x,
        Side::Right => screen_right(r) - cx,
        Side::Top => cy - r.y,
        Side::Bottom => screen_bottom(r) - cy,
    };
    if dist < 0.0 || dist >= zone {
        return None;
    }
    // El tramo que cruza es el expuesto: un poco más allá de la línea del
    // borde (no del punto, que puede estar hacia dentro) no debe caer en
    // otra pantalla de este equipo (lo mismo que `at_edge`).
    let (bx, by) = match side {
        Side::Left => (r.x - 1.5, cy),
        Side::Right => (screen_right(r) + 1.5, cy),
        Side::Top => (cx, r.y - 1.5),
        Side::Bottom => (cx, screen_bottom(r) + 1.5),
    };
    if screens.0.iter().any(|o| screen_contains(o, bx, by)) {
        return None;
    }
    let b = screens.bounds()?;
    let vertical = matches!(side, Side::Left | Side::Right);
    let (lo, hi) = if vertical { (b.y, screen_bottom(&b)) } else { (b.x, screen_right(&b)) };
    let c = if vertical { cy } else { cx };
    let along = if hi <= lo { 0.5 } else { ((c - lo) / (hi - lo)).clamp(0.0, 1.0) };
    let near = (1.0 - dist / zone).clamp(0.0, 1.0) as f32;
    Some((along, near))
}

fn screen_right(r: &Rect) -> f64 {
    // Como `Rect::right` en `layout` (privado allá): el último píxel de la pantalla.
    (r.x + r.w - 1.0).max(r.x)
}

fn screen_bottom(r: &Rect) -> f64 {
    (r.y + r.h - 1.0).max(r.y)
}

fn screen_contains(r: &Rect, x: f64, y: f64) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

fn screen_clamp(r: &Rect, x: f64, y: f64) -> (f64, f64) {
    (x.clamp(r.x, screen_right(r)), y.clamp(r.y, screen_bottom(r)))
}

/// La pantalla que contiene el punto, o la más cercana (como `display_near`
/// en `layout`, que es privado allá).
fn nearest_screen(screens: &Screens, x: f64, y: f64) -> Option<&Rect> {
    screens.0.iter().find(|r| screen_contains(r, x, y)).or_else(|| {
        screens.0.iter().min_by(|a, b| {
            let (ax, ay) = screen_clamp(a, x, y);
            let (bx, by) = screen_clamp(b, x, y);
            let da = (ax - x).powi(2) + (ay - y).powi(2);
            let db = (bx - x).powi(2) + (by - y).powi(2);
            da.total_cmp(&db)
        })
    })
}

pub struct Grab {
    state: Mutex<State>,
    /// Cada mensaje lleva el equipo destino (`None` en el modo viejo): la
    /// bomba del servicio lo enruta a su vínculo, así `Move`/`Key`/… van
    /// siempre al equipo donde está el cursor, aunque sea un salto más allá.
    tx: UnboundedSender<(Option<EndpointId>, Msg)>,
    on_drag_edge: Mutex<Option<DragHook>>,
    on_local_use: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

struct State {
    /// De qué lado está el otro, en el modo viejo de un solo lado; `None`:
    /// no se comparte (el cursor no cruza). Con [`Grab::set_exits`] mandan
    /// las salidas y este lado solo queda como el lado de vuelta.
    side: Option<Side>,
    /// Las salidas vigentes (ver [`GrabExit`]); vacías con `exits_set` en
    /// `true` quiere decir que por ningún borde se cruza.
    exits: Vec<GrabExit>,
    exits_set: bool,
    /// El equipo donde está el cursor mientras está afuera.
    remote_peer: Option<EndpointId>,
    /// El lado por el que salió el cursor, para volver por el mismo aunque cambie la configuración.
    exit_side: Side,
    screens: Screens,
    connected: bool,
    remote: bool,
    /// Dónde salió (fracción del borde), para devolver ahí con el atajo.
    exit_along: f64,
    local_buttons: HashSet<Button>,
    /// El estado del arrastre en el borde (ver [`DragMachine`]).
    drag: DragMachine,
    /// La última posición local conocida del cursor: el soltar del botón no
    /// trae coordenadas, así que de aquí sale si fue cerca del borde.
    last_pos: Option<(f64, f64)>,
    local_keys: HashSet<u16>,
    remote_keys: HashSet<u16>,
    /// Vigilar si alguien usa este equipo localmente (mientras otro lo
    /// controla): los eventos físicos se le pasan al detector
    /// ([`LocalUse`]) sin cambiar los veredictos.
    watch_local: bool,
    local_use: LocalUse,
    /// Se controla la pantalla de otro desde una ventana: el cursor no cruza por el borde.
    crossing_paused: bool,
    /// El equipo que se controla desde esa ventana, mientras la ventana tiene el foco: todo
    /// el teclado va para allá, también los atajos que se queda el sistema (⌘Tab).
    keys_to: Option<EndpointId>,
    /// Vaivenes del mouse mientras el cursor está afuera (ver [`Shake`]).
    shake: Shake,
    /// Por qué volvió la última vez que el cursor regresó sin venir por el
    /// borde; lo recoge quien avisa a la app (`take_return_reason`).
    pending_reason: Option<ReturnReason>,
    /// Hasta cuándo no se cruza por el borde (tras un `Yield` del otro o una
    /// sacudida).
    cooldown_until: Option<Instant>,
    /// Cuándo salió el último aviso de cercanía (el ritmo lo manda
    /// [`APPROACH_INTERVAL`]) y a qué fracción del borde fue.
    approach_at: Option<Instant>,
    approach_along: f64,
    /// El otro equipo sabe que estábamos en la zona: al salir se le manda un
    /// solo `near` 0 para apagar su borde.
    approach_lit: bool,
    /// A qué equipo y con qué lado (ya del destino) se avisó la cercanía que
    /// está encendida, para apagarla bien al salir de la zona.
    approach_peer: Option<EndpointId>,
    approach_side: Side,
}

impl State {
    fn exit_count(&self) -> usize {
        if self.crossing_paused {
            0
        } else if self.exits_set {
            self.exits.len()
        } else if self.side.is_some() {
            1
        } else {
            0
        }
    }

    fn exit_at(&self, i: usize) -> Option<GrabExit> {
        if self.exits_set {
            self.exits.get(i).copied()
        } else if i == 0 {
            // El modo viejo es una salida de solape completo, sin rotación.
            self.side.map(|side| GrabExit {
                peer: None,
                side,
                lo: 0.0,
                hi: 1.0,
                to_lo: 0.0,
                to_hi: 1.0,
                to_side: side.opposite(),
                gap: 0.0,
                to_rot: 0,
                es_virtual: false,
            })
        } else {
            None
        }
    }
}

impl Grab {
    /// `side`: de qué lado de este equipo está el otro (`None`: todavía no se
    /// comparte). Lo que se manda sale por `tx`.
    pub fn new(side: Option<Side>, screens: Screens, tx: UnboundedSender<(Option<EndpointId>, Msg)>) -> Self {
        Self {
            state: Mutex::new(State {
                side,
                exits: Vec::new(),
                exits_set: false,
                remote_peer: None,
                exit_side: side.unwrap_or(Side::Right),
                screens,
                connected: false,
                remote: false,
                exit_along: 0.5,
                local_buttons: HashSet::new(),
                drag: DragMachine::default(),
                last_pos: None,
                local_keys: HashSet::new(),
                remote_keys: HashSet::new(),
                watch_local: false,
                local_use: LocalUse::default(),
                crossing_paused: false,
                keys_to: None,
                shake: Shake::default(),
                pending_reason: None,
                cooldown_until: None,
                approach_at: None,
                approach_along: 0.5,
                approach_lit: false,
                approach_peer: None,
                approach_side: Side::Left,
            }),
            tx,
            on_drag_edge: Mutex::new(None),
            on_local_use: Mutex::new(None),
        }
    }

    /// Qué hacer cuando un arrastre (botón izquierdo apretado) llega al
    /// borde hacia el otro, se aleja de él o se suelta ahí mismo (ver
    /// [`DragEdge`]): los archivos recién se mandan al soltar.
    pub fn on_drag_edge(&self, hook: impl Fn(DragEdge) + Send + Sync + 'static) {
        *self.on_drag_edge.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hook));
    }

    /// Qué hacer cuando el detector de uso local dice que alguien está usando
    /// este equipo (y [`set_watch_local`](Grab::set_watch_local) está
    /// prendido): se llama fuera del candado del estado, en el hilo del
    /// gancho, así que debe ser rápido y no llamar de vuelta a `Grab`.
    pub fn on_local_use(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.on_local_use.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(hook));
    }

    fn fire_local_use(&self) {
        let hook = self.on_local_use.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Prender o apagar la vigilancia de uso local (mientras otro equipo
    /// controla este). Al prenderla, el detector parte de cero.
    pub fn set_watch_local(&self, on: bool) {
        let mut s = self.lock();
        s.watch_local = on;
        if on {
            s.local_use.reset();
        }
    }

    /// El motivo de la vuelta sin borde que quedó anotado, si hay (atajo,
    /// sacudida, botón o conexión caída); se consume al leerlo.
    pub fn take_return_reason(&self) -> Option<ReturnReason> {
        self.lock().pending_reason.take()
    }

    /// A qué fracción del borde salió el cursor (donde devolverlo si el otro
    /// cede sin decir por dónde).
    pub fn exit_along(&self) -> f64 {
        self.lock().exit_along
    }

    /// El otro cedió el cursor con [`Msg::Yield`](crate::proto::Msg::Yield):
    /// no volver a cruzar por el borde durante el enfriamiento, aunque se
    /// siga empujando (ver [`YIELD_COOLDOWN`]).
    pub fn cool_down(&self) {
        self.lock().cooldown_until = Some(Instant::now() + YIELD_COOLDOWN);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Deja de cruzar (o vuelve a cruzar) por los bordes, sin tocar cómo están configurados:
    /// mientras se controla otra pantalla desde una ventana, el cursor se queda aquí.
    pub fn pause_crossing(&self, paused: bool) {
        self.lock().crossing_paused = paused;
    }

    /// Manda todo el teclado a `peer` (`None`: vuelve a este equipo). Al soltarlo se suelta
    /// allá lo que quedó apretado; Ctrl+Alt+Esc también lo suelta.
    pub fn send_keys_to(&self, peer: Option<EndpointId>) {
        let mut s = self.lock();
        if s.keys_to != peer {
            self.release_window_keys(&mut s);
            s.keys_to = peer;
        }
    }

    /// A quién va el teclado ahora por [`send_keys_to`](Grab::send_keys_to).
    pub fn keys_to(&self) -> Option<EndpointId> {
        self.lock().keys_to
    }

    /// Suelta allá lo apretado desde la ventana. Sigue anotado en `remote_keys`: cuando esas
    /// teclas suban de verdad, este equipo no debe ver una subida sin su bajada.
    fn release_window_keys(&self, s: &mut State) {
        if let Some(peer) = s.keys_to.take() {
            for &hid in &s.remote_keys {
                let _ = self.tx.send((Some(peer), Msg::Key { hid, down: false }));
            }
        }
    }

    pub fn is_remote(&self) -> bool {
        self.lock().remote
    }

    /// Cambia de qué lado está el otro, o deja de compartir (`None`).
    pub fn set_side(&self, side: Option<Side>) {
        let mut s = self.lock();
        s.side = side;
        // Lo que el borde anterior sabía de la cercanía ya no vale para el nuevo.
        s.approach_at = None;
        s.approach_lit = false;
        s.approach_peer = None;
    }

    /// Fija las salidas vigentes (ver [`GrabExit`]): desde ahora el cursor
    /// solo cruza dentro de los solapes de estas, a los equipos dichos, y
    /// todo lo que se manda lleva su destino. Una lista vacía no cruza por
    /// ningún lado.
    pub fn set_exits(&self, exits: Vec<GrabExit>) {
        let mut s = self.lock();
        s.exits = exits;
        s.exits_set = true;
        s.approach_at = None;
        s.approach_lit = false;
        s.approach_peer = None;
        // El primer lado es el de vuelta si el otro lo devuelve sin decir más.
        if let Some(first) = s.exits.first() {
            s.side = Some(first.side);
        }
    }

    /// Vuelve al modo viejo de un solo lado ([`Grab::set_side`]).
    pub fn clear_exits(&self) {
        let mut s = self.lock();
        s.exits.clear();
        s.exits_set = false;
        s.approach_at = None;
        s.approach_lit = false;
        s.approach_peer = None;
    }

    /// El equipo donde está el cursor ahora (`None` si está en este equipo o
    /// no se sabe quién es, en el modo viejo).
    pub fn remote_peer(&self) -> Option<EndpointId> {
        self.lock().remote_peer
    }

    /// El lado de este equipo por el que salió el cursor (para dibujar su
    /// regreso aunque el destino esté rotado y su lado de entrada sea otro).
    pub fn exit_side(&self) -> Side {
        self.lock().exit_side
    }

    /// El controlador pasó el cursor a otro equipo: lo que se siga mandando
    /// va a ese destino, sin que el cursor vuelva a este equipo.
    pub fn move_remote_to(&self, peer: Option<EndpointId>) {
        let mut s = self.lock();
        if s.remote {
            s.remote_peer = peer;
        }
    }

    /// El otro devolvió el cursor por `side` (lado de este equipo) a `along`
    /// de su largo: como [`Grab::back`], pero diciendo el lado.
    pub fn back_at(&self, side: Side, along: f64) {
        let mut s = self.lock();
        s.pending_reason = None;
        s.exit_side = side;
        let to = if s.remote { come_back(&mut s, along) } else { None };
        drop(s);
        release(to);
    }

    /// Por dónde puede salir un arrastre hacia el otro: su lado y estas
    /// pantallas, si se comparte y hay sesión (si no, `None`). Las salidas
    /// hacia equipos virtuales no cuentan: un arrastre no se arma hacia ellos.
    pub fn drop_edge(&self) -> Option<(Side, Screens)> {
        let s = self.lock();
        let side = (0..s.exit_count()).filter_map(|i| s.exit_at(i)).find(|e| !e.es_virtual).map(|e| e.side).filter(|_| s.connected)?;
        Some((side, s.screens.clone()))
    }

    pub fn set_screens(&self, screens: Screens) {
        if !screens.is_empty() {
            self.lock().screens = screens;
        }
    }

    /// Con la sesión abajo, el cursor no cruza; si estaba en el otro, vuelve
    /// (por pérdida de la sesión: queda anotado como [`ConnectionLost`]).
    pub fn set_connected(&self, connected: bool) {
        let mut s = self.lock();
        s.connected = connected;
        if !connected {
            s.approach_at = None;
            s.approach_lit = false;
            s.approach_peer = None;
        }
        let to = if !connected && s.remote {
            s.pending_reason = Some(ReturnReason::ConnectionLost);
            let along = s.exit_along;
            come_back(&mut s, along)
        } else {
            None
        };
        drop(s);
        release(to);
    }

    /// El otro devolvió el cursor por el borde, a `along` de su largo.
    pub fn back(&self, along: f64) {
        let mut s = self.lock();
        s.pending_reason = None;
        let to = if s.remote { come_back(&mut s, along) } else { None };
        drop(s);
        release(to);
    }

    /// El mouse se movió: `(x, y)` es donde el sistema dejaría el cursor y
    /// `(dx, dy)` cuánto se movió. `strict`: exige empujar hacia fuera (en
    /// macOS el movimiento llega aunque el cursor esté contra el borde; en
    /// Windows el punto puede quedar recortado y el empuje no se ve).
    pub fn on_move(&self, x: f64, y: f64, dx: f64, dy: f64, strict: bool) -> Verdict {
        // El aviso de uso local se dispara al final, fuera del candado: acá
        // solo se anota si el detector dijo que sí (sin cambiar veredictos).
        let mut local_use = false;
        // Lo del arrastre en el borde se dispara igual, al final.
        let mut drag_events: Vec<DragEdge> = Vec::new();
        let verdict = 'salida: {
            let mut s = self.lock();
            if s.remote {
                // Sacudir el mouse trae el cursor de vuelta, como el atajo:
                // cuenta vaivenes horizontales (ver `Shake`).
                if s.shake.feed(dx, Instant::now()) {
                    let to = self.leave_with(&mut s, ReturnReason::Shake);
                    s.cooldown_until = Some(Instant::now() + SHAKE_COOLDOWN);
                    drop(s);
                    release(to);
                    break 'salida Verdict::Swallow;
                }
                let (dx, dy) = (dx.round() as i32, dy.round() as i32);
                if dx != 0 || dy != 0 {
                    let _ = self.tx.send((s.remote_peer, Msg::Move { dx, dy }));
                }
                break 'salida Verdict::Swallow;
            }
            if s.watch_local {
                local_use = s.local_use.feed(LocalInput::Move { dx, dy }, Instant::now());
            }
            s.last_pos = Some((x, y));
            if s.exit_count() == 0 {
                break 'salida Verdict::Pass;
            }
            // Arrastrando con el botón izquierdo contra el borde: el cursor no cruza
            // (un arrastre no se parte entre dos equipos), pero lo que se arrastra puede ir.
            let dragging = s.local_buttons.len() == 1 && s.local_buttons.contains(&Button::Left);
            let now = Instant::now();
            // Enfriamiento tras un `Yield` o una sacudida: empujar el borde no reentra al tiro.
            let cooling = s.cooldown_until.is_some_and(|hasta| now < hasta);
            // La salida que contiene este punto empujando hacia fuera, dentro de
            // su solape; con varias, la de menor hueco (como `layout::cross`).
            // Fuera del solape no hay salida: el cursor se queda.
            let mut crossing: Option<(GrabExit, f64)> = None;
            let mut drag_exit: Option<GrabExit> = None;
            for i in 0..s.exit_count() {
                let Some(exit) = s.exit_at(i) else { continue };
                let push = exit.side.outward(dx, dy);
                if push < 0.0 || (strict && push == 0.0) {
                    continue;
                }
                let Some(along) = s.screens.at_edge(exit.side, x, y) else { continue };
                if along < exit.lo || along > exit.hi {
                    continue;
                }
                // El arrastre al borde no se arma hacia un equipo virtual:
                // esas salidas quedan fuera de `drag_exit` (sí cruzan sin arrastrar).
                if drag_exit.is_none() && !exit.es_virtual {
                    drag_exit = Some(exit);
                }
                if !s.local_buttons.is_empty() || cooling {
                    continue;
                }
                if crossing.is_none_or(|(best, _)| exit.gap < best.gap) {
                    crossing = Some((exit, along));
                }
            }
            // La cercanía al borde de cruce se avisa al equipo de esa salida (a
            // lo más cada `APPROACH_INTERVAL`; al salir de la zona, un solo
            // `near` 0), para que allá se encienda su borde antes de cruzar. Si
            // este mismo movimiento cruza, no se avisa: el `Enter` ya apaga el
            // aviso en el equipo que recibe. Sin sesión no se manda nada (y el
            // servicio, además, solo lo pasa a quien anunció la capacidad).
            if s.connected {
                if crossing.is_some() {
                    s.approach_at = None;
                    s.approach_lit = false;
                    s.approach_peer = None;
                } else {
                    let mut near_hit: Option<(GrabExit, f64, f32)> = None;
                    for i in 0..s.exit_count() {
                        let Some(exit) = s.exit_at(i) else { continue };
                        let Some((along, near)) = approach_near(&s.screens, exit.side, x, y, APPROACH_ZONE) else { continue };
                        if along < exit.lo || along > exit.hi {
                            continue;
                        }
                        near_hit = Some((exit, along, near));
                        break;
                    }
                    match near_hit {
                        Some((exit, along, near)) => {
                            // La cercanía venía de otro equipo: se apaga su borde antes
                            // de encender el de este.
                            if s.approach_lit && s.approach_peer != exit.peer {
                                let _ = self.tx.send((s.approach_peer, Msg::Approach { side: s.approach_side, along: s.approach_along, near: 0.0 }));
                                s.approach_lit = false;
                                s.approach_at = None;
                                s.approach_peer = None;
                            }
                            if s.approach_at.is_none_or(|at| now.duration_since(at) >= APPROACH_INTERVAL) {
                                s.approach_at = Some(now);
                                s.approach_lit = true;
                                s.approach_peer = exit.peer;
                                let (side_in, along_in) = mapped(&exit, along);
                                s.approach_along = along_in;
                                s.approach_side = side_in;
                                let _ = self.tx.send((exit.peer, Msg::Approach { side: side_in, along: along_in, near }));
                            }
                        }
                        None if s.approach_lit => {
                            s.approach_lit = false;
                            s.approach_at = None;
                            let peer = s.approach_peer;
                            let side = s.approach_side;
                            let along = s.approach_along;
                            let _ = self.tx.send((peer, Msg::Approach { side, along, near: 0.0 }));
                        }
                        None => {}
                    }
                }
            }
            // El arrastre en el borde se arma, se desarma al alejarse más de
            // `DRAG_EDGE_PX` del borde por donde se armó y recién se concreta
            // al soltar el botón ahí mismo (ver `DragMachine`).
            if s.connected {
                let edge = drag_exit.and_then(|exit| nearest_screen(&s.screens, x, y).map(|screen| (exit.peer, exit.side, *screen)));
                drag_events.extend(s.drag.on_move(dragging, edge, x, y));
            }
            let Some((exit, along)) = crossing else { break 'salida Verdict::Pass };
            if !s.connected {
                break 'salida Verdict::Pass;
            }
            // Cruza: el cursor queda aquí, quieto, y aparece en el otro.
            s.remote = true;
            s.remote_peer = exit.peer;
            s.exit_along = along;
            s.exit_side = exit.side;
            s.pending_reason = None;
            s.shake.reset();
            s.cooldown_until = None;
            // El Enter apaga el aviso en el otro equipo: aquí no se manda un `near` 0.
            s.approach_at = None;
            s.approach_lit = false;
            s.approach_peer = None;
            let park = s.screens.inward(exit.side, along, crate::sys::PARK_INSET).unwrap_or((x, y));
            let (side_in, along_in) = mapped(&exit, along);
            let _ = self.tx.send((exit.peer, Msg::Enter { side: side_in, along: along_in }));
            drop(s);
            // Fuera del candado: mover el cursor puede volver a pasar por el gancho.
            crate::sys::hold_cursor(park.0, park.1);
            tracing::info!(along, "el cursor pasa al otro equipo");
            Verdict::Swallow
        };
        if !drag_events.is_empty() {
            if let Some(hook) = self.on_drag_edge.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                for event in &drag_events {
                    hook(*event);
                }
            }
        }
        if local_use {
            self.fire_local_use();
        }
        verdict
    }

    pub fn on_button(&self, button: Button, down: bool) -> Verdict {
        let mut local_use = false;
        let mut drag_event: Option<DragEdge> = None;
        let verdict = {
            let mut s = self.lock();
            if s.remote {
                // Apretado aquí antes de cruzar: se suelta aquí.
                if !down && s.local_buttons.remove(&button) {
                    Verdict::Pass
                } else {
                    let _ = self.tx.send((s.remote_peer, Msg::Button { button, down }));
                    Verdict::Swallow
                }
            } else {
                if s.watch_local {
                    local_use = s.local_use.feed(LocalInput::Button, Instant::now());
                }
                if down {
                    s.local_buttons.insert(button);
                } else {
                    s.local_buttons.remove(&button);
                    if button == Button::Left {
                        // Soltar estando armado (y cerca del borde) concreta
                        // el arrastre; lejos, lo desarma.
                        let last_pos = s.last_pos;
                        drag_event = s.drag.on_release(last_pos);
                    }
                }
                Verdict::Pass
            }
        };
        if let Some(event) = drag_event {
            if let Some(hook) = self.on_drag_edge.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                hook(event);
            }
        }
        if local_use {
            self.fire_local_use();
        }
        verdict
    }

    pub fn on_wheel(&self, dx: f32, dy: f32) -> Verdict {
        let mut s = self.lock();
        if s.remote {
            if dx != 0.0 || dy != 0.0 {
                let _ = self.tx.send((s.remote_peer, Msg::Wheel { dx, dy }));
            }
            return Verdict::Swallow;
        }
        let local_use = s.watch_local && s.local_use.feed(LocalInput::Wheel, Instant::now());
        drop(s);
        if local_use {
            self.fire_local_use();
        }
        Verdict::Pass
    }

    pub fn on_key(&self, hid: u16, down: bool) -> Verdict {
        let mut s = self.lock();
        if s.remote {
            if !down && s.local_keys.remove(&hid) {
                return Verdict::Pass;
            }
            // El atajo de emergencia: Ctrl+Alt+Esc trae el cursor de vuelta.
            let held = |a: u16, b: u16| s.remote_keys.contains(&a) || s.remote_keys.contains(&b);
            if down && hid == keys::ESCAPE && held(keys::LEFT_CTRL, keys::RIGHT_CTRL) && held(keys::LEFT_ALT, keys::RIGHT_ALT) {
                // El Esc tampoco se suelta aquí.
                s.remote_keys.insert(hid);
                let to = self.leave_with(&mut s, ReturnReason::Shortcut);
                drop(s);
                release(to);
                return Verdict::Swallow;
            }
            if down {
                s.remote_keys.insert(hid);
            } else {
                s.remote_keys.remove(&hid);
            }
            let _ = self.tx.send((s.remote_peer, Msg::Key { hid, down }));
            return Verdict::Swallow;
        }
        if let Some(peer) = s.keys_to {
            // Apretada aquí antes de controlar: se suelta aquí.
            if !down && s.local_keys.remove(&hid) {
                return Verdict::Pass;
            }
            let held = |a: u16, b: u16| s.remote_keys.contains(&a) || s.remote_keys.contains(&b);
            if down && hid == keys::ESCAPE && held(keys::LEFT_CTRL, keys::RIGHT_CTRL) && held(keys::LEFT_ALT, keys::RIGHT_ALT) {
                self.release_window_keys(&mut s);
                s.remote_keys.insert(hid);
                return Verdict::Swallow;
            }
            if down {
                s.remote_keys.insert(hid);
            } else {
                s.remote_keys.remove(&hid);
            }
            let _ = self.tx.send((Some(peer), Msg::Key { hid, down }));
            return Verdict::Swallow;
        }
        // Se apretó en el otro: aquí nunca bajó, así que tampoco sube (y no
        // cuenta como uso local: es la subida de una tecla ajena).
        if !down && s.remote_keys.remove(&hid) {
            return Verdict::Swallow;
        }
        let local_use = s.watch_local && s.local_use.feed(LocalInput::Key, Instant::now());
        if down {
            s.local_keys.insert(hid);
        } else {
            s.local_keys.remove(&hid);
        }
        drop(s);
        if local_use {
            self.fire_local_use();
        }
        Verdict::Pass
    }

    /// Trae el cursor de vuelta sin esperar al otro, como Ctrl+Alt+Esc, y
    /// anota el motivo. Lo usa el botón «Volver» de la app
    /// ([`Button`](ReturnReason::Button)) y el servicio cuando el otro lleva
    /// bloqueado demasiado (ver `recall`).
    pub fn recall_with(&self, reason: ReturnReason) {
        let mut s = self.lock();
        let to = if s.remote { self.leave_with(&mut s, reason) } else { None };
        drop(s);
        release(to);
    }

    /// Trae el cursor de vuelta sin esperar al otro, como Ctrl+Alt+Esc. Lo usa
    /// el sistema cuando pierde el gancho (Windows lo quita si tarda): sin él,
    /// el cursor quedaría escondido y el atajo ya no llegaría. Queda anotado
    /// como [`ConnectionLost`](ReturnReason::ConnectionLost).
    pub fn recall(&self) {
        self.recall_with(ReturnReason::ConnectionLost);
    }

    /// Avisa al otro que el cursor se fue, anota por qué, y lo deja de vuelta aquí.
    fn leave_with(&self, s: &mut State, reason: ReturnReason) -> Option<(f64, f64)> {
        tracing::info!(?reason, "kvm: el cursor vuelve a este equipo");
        s.pending_reason = Some(reason);
        let _ = self.tx.send((s.remote_peer, Msg::Leave));
        let along = s.exit_along;
        come_back(s, along)
    }
}

/// La fracción `along` de este lado de la salida, llevada al sistema del
/// destino: primero al lienzo (mapeo lineal por el solape) y después
/// reorientada por la rotación de ese equipo.
fn mapped(exit: &GrabExit, along: f64) -> (Side, f64) {
    let t = if exit.hi > exit.lo { ((along - exit.lo) / (exit.hi - exit.lo)).clamp(0.0, 1.0) } else { 0.5 };
    let along_canvas = exit.to_lo + t * (exit.to_hi - exit.to_lo);
    crate::layout::reorient(exit.to_side, along_canvas, exit.to_rot)
}

/// El cursor vuelve a este equipo: devuelve dónde dejarlo, unos píxeles hacia
/// dentro del borde para que no vuelva a cruzar solo.
fn come_back(s: &mut State, along: f64) -> Option<(f64, f64)> {
    s.remote = false;
    s.remote_peer = None;
    s.shake.reset();
    s.approach_at = None;
    s.approach_lit = false;
    s.approach_peer = None;
    tracing::debug!(along, "el cursor vuelve");
    s.screens.inward(s.exit_side, along, 2.0)
}

/// Se llama sin el candado (ver [`Grab::on_move`]).
fn release(to: Option<(f64, f64)>) {
    if let Some((x, y)) = to {
        crate::sys::release_cursor(x, y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;
    use tokio::sync::mpsc;

    fn grab() -> (Grab, mpsc::UnboundedReceiver<(Option<EndpointId>, Msg)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let g = Grab::new(Some(Side::Right), Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]), tx);
        g.set_connected(true);
        (g, rx)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<(Option<EndpointId>, Msg)>) -> Vec<Msg> {
        std::iter::from_fn(|| rx.try_recv().ok()).map(|(_, msg)| msg).collect()
    }

    fn drain_dest(rx: &mut mpsc::UnboundedReceiver<(Option<EndpointId>, Msg)>) -> Vec<(Option<EndpointId>, Msg)> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn cruza_por_el_borde_y_manda_lo_que_sigue() {
        let (g, mut rx) = grab();
        assert_eq!(g.on_move(1000., 540., 5., 0., true), Verdict::Pass);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert_eq!(g.on_move(1919., 540., -3., 2., true), Verdict::Swallow);
        assert_eq!(g.on_key(0x04, true), Verdict::Swallow);
        let msgs = drain(&mut rx);
        assert!(matches!(msgs[0], Msg::Enter { side: Side::Left, along } if (along - 0.5).abs() < 0.01));
        assert_eq!(msgs[1], Msg::Move { dx: -3, dy: 2 });
        assert_eq!(msgs[2], Msg::Key { hid: 0x04, down: true });
        g.back(0.5);
        assert!(!g.is_remote());
    }

    #[test]
    fn sin_sesion_o_arrastrando_no_cruza() {
        let (g, _rx) = grab();
        g.set_connected(false);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        g.set_connected(true);
        g.on_button(Button::Left, true);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        g.on_button(Button::Left, false);
        // Sin empujar hacia fuera (pegado al borde, moviéndose hacia arriba), no cruza en modo estricto.
        assert_eq!(g.on_move(1919., 540., 0., -4., true), Verdict::Pass);
        assert_eq!(g.on_move(1919., 540., 0., -4., false), Verdict::Swallow);
    }

    #[test]
    fn ninguna_tecla_queda_pegada() {
        let (g, mut rx) = grab();
        // Mayús apretada aquí, cruza, y se suelta allá: el sistema de aquí recibe la subida.
        assert_eq!(g.on_key(0xE1, true), Verdict::Pass);
        g.on_move(1919., 540., 5., 0., true);
        assert_eq!(g.on_key(0xE1, false), Verdict::Pass);
        // ⌘ apretado allá, vuelve, se suelta aquí: no se pasa (aquí nunca bajó).
        assert_eq!(g.on_key(0xE3, true), Verdict::Swallow);
        g.back(0.5);
        assert_eq!(g.on_key(0xE3, false), Verdict::Swallow);
        assert_eq!(g.on_key(0xE3, true), Verdict::Pass);
        drain(&mut rx);
    }

    #[test]
    fn ctrl_alt_esc_trae_el_cursor() {
        let (g, mut rx) = grab();
        g.on_move(1919., 540., 5., 0., true);
        g.on_key(keys::LEFT_CTRL, true);
        g.on_key(keys::LEFT_ALT, true);
        assert_eq!(g.on_key(keys::ESCAPE, true), Verdict::Swallow);
        assert!(!g.is_remote());
        assert!(drain(&mut rx).contains(&Msg::Leave));
        // Las subidas de Ctrl, Alt y Esc tampoco llegan aquí.
        for k in [keys::ESCAPE, keys::LEFT_ALT, keys::LEFT_CTRL] {
            assert_eq!(g.on_key(k, false), Verdict::Swallow);
        }
    }

    #[test]
    fn un_arrastre_contra_el_borde_arma_se_aleja_y_suelta() {
        let (g, _rx) = grab();
        let events = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        g.on_drag_edge(move |event| {
            seen.lock().unwrap().push(event);
        });
        g.on_button(Button::Left, true);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        // Seguir en el borde no repite el aviso.
        assert_eq!(g.on_move(1919., 541., 5., 0., true), Verdict::Pass);
        assert!(!g.is_remote());
        assert_eq!(*events.lock().unwrap(), vec![DragEdge::Armed(None)]);
        // Alejarse más de 48 px desarma.
        assert_eq!(g.on_move(1800., 540., -5., 0., true), Verdict::Pass);
        assert_eq!(*events.lock().unwrap(), vec![DragEdge::Armed(None), DragEdge::Disarmed]);
        // Volver al borde en el mismo arrastre vuelve a armar…
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        assert_eq!(events.lock().unwrap().len(), 3);
        // …y soltar ahí mismo concreta.
        g.on_button(Button::Left, false);
        assert_eq!(
            *events.lock().unwrap(),
            vec![DragEdge::Armed(None), DragEdge::Disarmed, DragEdge::Armed(None), DragEdge::Dropped(None)]
        );
        // Otro arrastre vuelve a armar y a concretar.
        g.on_button(Button::Left, true);
        g.on_move(1919., 540., 5., 0., true);
        g.on_button(Button::Left, false);
        assert_eq!(events.lock().unwrap().len(), 6);
    }

    #[test]
    fn la_maquina_del_arrastre_arma_desaarma_y_suelta_a_los_48_px() {
        let screen = Rect { x: 0., y: 0., w: 1920., h: 1080. };
        let peer = None;
        let mut machine = DragMachine::default();
        // Sin arrastrar no arma, aunque esté en el borde.
        assert!(machine.on_move(false, Some((peer, Side::Right, screen)), 1919., 540.).is_empty());
        // Arma una vez al llegar al borde.
        assert_eq!(machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.), vec![DragEdge::Armed(None)]);
        assert_eq!(machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.), Vec::<DragEdge>::new());
        // A 48 px sigue armado; a 49, se desarma.
        assert!(machine.on_move(true, None, 1871., 540.).is_empty(), "1919 − 1871 = 48 px");
        assert!(machine.is_armed());
        assert_eq!(machine.on_move(true, None, 1870., 540.), vec![DragEdge::Disarmed]);
        assert!(!machine.is_armed());
        // Soltar desarmado no dice nada.
        assert_eq!(machine.on_release(Some((1919., 540.))), None);
        // Vuelve a armar en el mismo arrastre al volver al borde…
        assert_eq!(machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.), vec![DragEdge::Armed(None)]);
        // …y soltar cerca (a 48 px) concreta.
        assert_eq!(machine.on_release(Some((1871., 540.))), Some(DragEdge::Dropped(None)));
        // Soltar lejos desarma en vez de concretar.
        assert_eq!(machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.), vec![DragEdge::Armed(None)]);
        assert_eq!(machine.on_release(Some((1800., 540.))), Some(DragEdge::Disarmed));
        // Terminar el arrastre (deja de arrastrar) estando armado desarma.
        assert_eq!(machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.), vec![DragEdge::Armed(None)]);
        assert_eq!(machine.on_move(false, None, 1919., 540.), vec![DragEdge::Disarmed]);
        // Alejarse y volver al borde en el mismo movimiento: desarma y rearma.
        assert_eq!(machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.), vec![DragEdge::Armed(None)]);
        assert_eq!(
            machine.on_move(true, Some((peer, Side::Right, screen)), 1919., 540.),
            Vec::<DragEdge>::new(),
        );
    }

    #[test]
    fn recall_trae_el_cursor_y_avisa_al_otro() {
        let (g, mut rx) = grab();
        // Aquí no hace nada: el cursor ya está en este equipo.
        g.recall();
        assert!(drain(&mut rx).is_empty());
        g.on_move(1919., 540., 5., 0., true);
        assert!(g.is_remote());
        g.recall();
        assert!(!g.is_remote());
        assert!(drain(&mut rx).contains(&Msg::Leave));
        // Vuelto, el mouse y el teclado son de este equipo otra vez.
        assert_eq!(g.on_move(1000., 540., -5., 0., true), Verdict::Pass);
        assert_eq!(g.on_key(0x04, true), Verdict::Pass);
    }

    #[test]
    fn sin_lado_no_comparte() {
        let (g, _rx) = grab();
        g.set_side(None);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        g.set_side(Some(Side::Left));
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        assert_eq!(g.on_move(0., 540., -5., 0., true), Verdict::Swallow);
    }

    #[test]
    fn si_se_cae_la_sesion_el_cursor_vuelve() {
        let (g, _rx) = grab();
        g.on_move(1919., 540., 5., 0., true);
        assert!(g.is_remote());
        g.set_connected(false);
        assert!(!g.is_remote());
    }

    /// La sacudida: 3 vaivenes rápidos y largos traen el cursor (como el
    /// atajo), y queda anotado el motivo.
    #[test]
    fn sacudir_el_mouse_trae_el_cursor() {
        let (g, mut rx) = grab();
        g.on_move(1919., 540., 5., 0., true);
        assert!(g.is_remote());
        for dx in [40.0, -40.0, 40.0] {
            assert_eq!(g.on_move(1919., 540., dx, 0., true), Verdict::Swallow);
            assert!(g.is_remote(), "todavía no: faltan vaivenes");
        }
        // El cuarto tramo cierra el tercer cambio de dirección.
        assert_eq!(g.on_move(1919., 540., -40., 0., true), Verdict::Swallow);
        assert!(!g.is_remote());
        assert!(drain(&mut rx).contains(&Msg::Leave));
        assert_eq!(g.take_return_reason(), Some(ReturnReason::Shake));
        assert_eq!(g.take_return_reason(), None, "el motivo se lee una vez");
        // La mano sigue sacudiendo contra el borde: no vuelve a cruzar al tiro.
        assert_eq!(g.on_move(1919., 540., 40., 0., true), Verdict::Pass);
        assert!(!g.is_remote());
        // Pasado el enfriamiento, cruza como siempre.
        g.lock().cooldown_until = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert!(g.is_remote());
    }

    #[test]
    fn el_detector_de_sacudida_exige_tramos_largos_y_rapidos() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);

        // 3 vaivenes de 40 px en 300 ms: sí.
        let mut s = Shake::default();
        assert!(!s.feed(40.0, at(0)));
        assert!(!s.feed(-40.0, at(100)));
        assert!(!s.feed(40.0, at(200)));
        assert!(s.feed(-40.0, at(300)), "tres cambios contados en la ventana");

        // Los mismos, pero lentos (cada tramo a los 200 ms): no.
        let mut s = Shake::default();
        assert!(!s.feed(40.0, at(0)));
        assert!(!s.feed(-40.0, at(200)));
        assert!(!s.feed(40.0, at(400)));
        assert!(!s.feed(-40.0, at(600)), "fuera de la ventana de 400 ms no cuenta");

        // Vaivenes cortos (ajustar la mano): no.
        let mut s = Shake::default();
        for (i, ms) in [0u64, 50, 100, 150, 200].iter().enumerate() {
            let dx = if i % 2 == 0 { 20.0 } else { -20.0 };
            assert!(!s.feed(dx, at(*ms)), "tramos de 20 px no cuentan");
        }

        // Un tramo se junta de a poco: 15 + 15 px en una dirección sí llega.
        let mut s = Shake::default();
        assert!(!s.feed(15.0, at(0)));
        assert!(!s.feed(15.0, at(50)));
        assert!(!s.feed(-40.0, at(100)));
        assert!(!s.feed(40.0, at(150)));
        assert!(s.feed(-40.0, at(200)));
    }

    #[test]
    fn cada_vuelta_sin_borde_anota_su_motivo() {
        let (g, _rx) = grab();
        // Volver por el borde (el otro devuelve) no anota nada.
        g.on_move(1919., 540., 5., 0., true);
        g.back(0.5);
        assert_eq!(g.take_return_reason(), None);

        // Ctrl+Alt+Esc: Shortcut.
        g.on_move(1919., 540., 5., 0., true);
        g.on_key(keys::LEFT_CTRL, true);
        g.on_key(keys::LEFT_ALT, true);
        g.on_key(keys::ESCAPE, true);
        assert_eq!(g.take_return_reason(), Some(ReturnReason::Shortcut));

        // «Volver» (y el recall genérico) anotan el suyo.
        g.on_move(1919., 540., 5., 0., true);
        g.recall_with(ReturnReason::Button);
        assert_eq!(g.take_return_reason(), Some(ReturnReason::Button));
        g.on_move(1919., 540., 5., 0., true);
        g.recall();
        assert_eq!(g.take_return_reason(), Some(ReturnReason::ConnectionLost));
    }

    #[test]
    fn tras_un_yield_el_borde_no_reentra_durante_el_enfriamiento() {
        let (g, _rx) = grab();
        g.on_move(1919., 540., 5., 0., true);
        assert!(g.is_remote());
        g.back(g.exit_along());
        g.cool_down();
        // Empujando el borde, no cruza dentro del enfriamiento.
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        assert!(!g.is_remote());
        // Pasado el enfriamiento, cruza como siempre.
        g.lock().cooldown_until = Some(Instant::now() - Duration::from_millis(1));
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert!(g.is_remote());
    }

    /// Con la vigilancia prendida, el gancho avisa cuando alguien usa este
    /// equipo, sin cambiar los veredictos. Lo inyectado por un `Target` no
    /// pasa por `Grab` y no cuenta.
    #[test]
    fn el_uso_local_avisa_y_lo_inyectado_no_cuenta() {
        use crate::target::Target;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (g, _rx) = grab();
        let told = Arc::new(AtomicUsize::new(0));
        let counter = told.clone();
        g.on_local_use(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });

        // Sin vigilancia prendida, ni un clic avisa.
        g.on_button(Button::Left, true);
        g.on_button(Button::Left, false);
        assert_eq!(told.load(Ordering::Relaxed), 0);

        g.set_watch_local(true);
        // Un roce de 3 px no alcanza; un clic sí, y el evento pasa igual.
        assert_eq!(g.on_move(1000., 540., 3., 0., true), Verdict::Pass);
        assert_eq!(told.load(Ordering::Relaxed), 0);
        assert_eq!(g.on_button(Button::Left, true), Verdict::Pass);
        assert_eq!(told.load(Ordering::Relaxed), 1);
        g.on_button(Button::Left, false);
        assert_eq!(g.on_key(0x04, true), Verdict::Pass);
        assert!(told.load(Ordering::Relaxed) >= 2);

        // Lo que inyecta un `Target` (el mouse del otro) no llega a `Grab`:
        // moverlo y apretar botones ahí no dispara el aviso.
        let before = told.load(Ordering::Relaxed);
        let mut t = Target::new(crate::proto::Os::current());
        t.handle(Msg::Enter { side: Side::Right, along: 0.5 });
        t.handle(Msg::Move { dx: 50, dy: 0 });
        t.handle(Msg::Button { button: Button::Left, down: true });
        t.handle(Msg::Key { hid: 0x04, down: true });
        assert_eq!(told.load(Ordering::Relaxed), before, "lo inyectado no debe contar como uso local");

        // Al apagar la vigilancia, deja de avisar.
        g.set_watch_local(false);
        let before = told.load(Ordering::Relaxed);
        g.on_button(Button::Right, true);
        assert_eq!(told.load(Ordering::Relaxed), before);
    }

    /// La zona es de menos de 80 px del borde: pegado vale 1, a 40 px vale
    /// 0,5, a 80 px ya no, y la fracción se mide sobre todo el lado.
    #[test]
    fn la_zona_de_cercania_cubre_el_borde_y_decae_con_la_distancia() {
        let s = Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]);
        let zone = 80.0;

        let (along, near) = approach_near(&s, Side::Right, 1919., 540., zone).unwrap();
        assert!((along - 540.0 / 1079.0).abs() < 1e-9);
        assert_eq!(near, 1.0);
        let (_, near) = approach_near(&s, Side::Right, 1879., 540., zone).unwrap();
        assert!((near - 0.5).abs() < 1e-6, "{near}");
        let (_, near) = approach_near(&s, Side::Right, 1840., 540., zone).unwrap();
        assert!((near - 0.0125).abs() < 1e-6, "{near}");
        assert_eq!(approach_near(&s, Side::Right, 1839., 540., zone), None, "a 80 px ya no es menos de 80");
        assert_eq!(approach_near(&s, Side::Right, 1000., 540., zone), None);

        assert_eq!(approach_near(&s, Side::Left, 0., 540., zone).unwrap().1, 1.0);
        assert_eq!(approach_near(&s, Side::Left, 40., 540., zone).unwrap().1, 0.5);
        assert_eq!(approach_near(&s, Side::Left, 80., 540., zone), None);
        assert_eq!(approach_near(&s, Side::Top, 960., 0., zone).unwrap().1, 1.0);
        assert_eq!(approach_near(&s, Side::Top, 960., 40., zone).unwrap().1, 0.5);
        assert_eq!(approach_near(&s, Side::Top, 960., 80., zone), None);
        assert_eq!(approach_near(&s, Side::Bottom, 960., 1079., zone).unwrap().1, 1.0);
        assert_eq!(approach_near(&s, Side::Bottom, 960., 1039., zone).unwrap().1, 0.5);

        // Las esquinas: pegado a la esquina igual vale 1, con la fracción en
        // el extremo del lado.
        assert_eq!(approach_near(&s, Side::Right, 1919., 0., zone), Some((0.0, 1.0)));
        assert_eq!(approach_near(&s, Side::Right, 1919., 1079., zone).unwrap().0, 1.0);
        let (along, near) = approach_near(&s, Side::Right, 1840., 0., zone).unwrap();
        assert_eq!(along, 0.0);
        assert!((near - 0.0125).abs() < 1e-6, "{near}");

        // Un poco más allá del borde (el gancho de Windows) cuenta como pegado.
        assert_eq!(approach_near(&s, Side::Right, 1925., 540., zone).unwrap().1, 1.0);
        // Sin zona o sin pantallas no hay aviso.
        assert_eq!(approach_near(&s, Side::Right, 1919., 540., 0.0), None);
        assert_eq!(approach_near(&Screens::default(), Side::Right, 1919., 540., zone), None);
    }

    /// Con dos monitores solo cuenta el tramo expuesto: el borde tapado por
    /// el monitor vecino no avisa, aunque el cursor esté pegado a él.
    #[test]
    fn la_zona_solo_cubre_el_tramo_expuesto_con_dos_monitores() {
        // El segundo empieza 500 px más abajo que el primero.
        let s = Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }, Rect { x: 1920., y: 500., w: 1920., h: 1080. }]);
        let zone = 80.0;
        // Derecha del primero: expuesto arriba de los 500, tapado desde ahí.
        let (along, near) = approach_near(&s, Side::Right, 1919., 100., zone).unwrap();
        assert!((along - 100.0 / 1579.0).abs() < 1e-9);
        assert_eq!(near, 1.0);
        let (_, near) = approach_near(&s, Side::Right, 1880., 100., zone).unwrap();
        assert!((near - 0.5125).abs() < 1e-6, "{near}");
        assert_eq!(approach_near(&s, Side::Right, 1919., 700., zone), None);
        assert_eq!(approach_near(&s, Side::Right, 1880., 700., zone), None);
        // Derecha del segundo sí, en todo su alto.
        assert!(approach_near(&s, Side::Right, 3839., 1500., zone).is_some());
        // Izquierda del segundo: tapado donde está el primero, expuesto abajo.
        assert_eq!(approach_near(&s, Side::Left, 1920., 700., zone), None);
        assert!(approach_near(&s, Side::Left, 1920., 1200., zone).is_some());
    }

    /// Acercarse avisa con el lado del otro equipo, a lo más cada tanto; al
    /// salir de la zona va un solo `near` 0, y volver a entrar avisa de nuevo.
    #[test]
    fn acercarse_avisa_con_ritmo_y_alejarse_apaga_una_sola_vez() {
        let (g, mut rx) = grab();
        assert_eq!(g.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        let msgs = drain(&mut rx);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(matches!(&msgs[0], Msg::Approach { side: Side::Left, along, near } if (*along - 540.0 / 1079.0).abs() < 1e-9 && (*near - 0.1375).abs() < 1e-6), "{msgs:?}");

        // Recién entrado, otro movimiento en la zona no repite al tiro (el ritmo).
        assert_eq!(g.on_move(1840., 540., 5., 0., true), Verdict::Pass);
        assert!(drain(&mut rx).is_empty());

        // Pasado el intervalo, sí vuelve a avisar con la cercanía nueva.
        g.lock().approach_at = Some(Instant::now() - Duration::from_millis(100));
        assert_eq!(g.on_move(1845., 540., 5., 0., true), Verdict::Pass);
        let msgs = drain(&mut rx);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(matches!(&msgs[0], Msg::Approach { side: Side::Left, near, .. } if (*near - 0.075).abs() < 1e-6), "{msgs:?}");

        // Al salir de la zona: un solo aviso con near 0.
        assert_eq!(g.on_move(1000., 540., -5., 0., true), Verdict::Pass);
        let msgs = drain(&mut rx);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(matches!(&msgs[0], Msg::Approach { side: Side::Left, near: 0.0, .. }), "{msgs:?}");
        assert_eq!(g.on_move(1000., 540., -5., 0., true), Verdict::Pass);
        assert!(drain(&mut rx).is_empty(), "el apagado va una sola vez");

        // Volver a entrar avisa de nuevo.
        assert_eq!(g.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        let msgs = drain(&mut rx);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(matches!(&msgs[0], Msg::Approach { near, .. } if *near > 0.0), "{msgs:?}");
    }

    /// El movimiento que cruza no manda cercanía (el `Enter` apaga en el otro
    /// equipo); con el cursor afuera o sin sesión tampoco se avisa.
    #[test]
    fn cruzar_no_manda_cercania_en_ese_movimiento_y_sin_sesion_no_avisa() {
        let (g, mut rx) = grab();
        assert_eq!(g.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        assert_eq!(drain(&mut rx).len(), 1);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert!(g.is_remote());
        let msgs = drain(&mut rx);
        assert_eq!(msgs.len(), 1, "solo el Enter, sin Approach: {msgs:?}");
        assert!(matches!(msgs[0], Msg::Enter { side: Side::Left, .. }));

        // Con el cursor en el otro, moverse no avisa cercanía: va el Move.
        assert_eq!(g.on_move(1919., 540., -3., 0., true), Verdict::Swallow);
        assert_eq!(drain(&mut rx), vec![Msg::Move { dx: -3, dy: 0 }]);
        g.back(0.5);

        // Sin sesión, pegado al borde no se manda nada.
        let (g, mut rx) = grab();
        g.set_connected(false);
        assert_eq!(g.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        assert!(drain(&mut rx).is_empty());
        // Sin compartir (sin lado), tampoco.
        g.set_connected(true);
        g.set_side(None);
        assert_eq!(g.on_move(1850., 540., 5., 0., true), Verdict::Pass);
        assert!(drain(&mut rx).is_empty());
    }

    fn salida(peer: EndpointId, side: Side, lo: f64, hi: f64, to_lo: f64, to_hi: f64) -> GrabExit {
        GrabExit { peer: Some(peer), side, lo, hi, to_lo, to_hi, to_side: side.opposite(), gap: 0.0, to_rot: 0, es_virtual: false }
    }

    fn id_falso() -> EndpointId {
        iroh::SecretKey::generate().public()
    }

    fn grab_con_salidas(salidas: Vec<GrabExit>) -> (Grab, mpsc::UnboundedReceiver<(Option<EndpointId>, Msg)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let g = Grab::new(None, Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]), tx);
        g.set_exits(salidas);
        g.set_connected(true);
        (g, rx)
    }

    /// Con dos salidas en lados distintos, cada borde cruza a su equipo, con
    /// el destino marcado en el canal (para que la bomba lo enrute bien).
    #[test]
    fn con_dos_salidas_cruza_a_cada_equipo_por_su_lado() {
        let b = id_falso();
        let c = id_falso();
        let (g, mut rx) = grab_con_salidas(vec![salida(b, Side::Right, 0., 1., 0., 1.), salida(c, Side::Bottom, 0., 1., 0., 1.)]);

        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert_eq!(g.remote_peer(), Some(b));
        // Mientras está afuera, lo que se manda va al equipo donde está el cursor.
        assert_eq!(g.on_move(1919., 540., -3., 2., true), Verdict::Swallow);
        let msgs = drain_dest(&mut rx);
        assert_eq!(msgs[0].0, Some(b));
        assert!(matches!(msgs[0].1, Msg::Enter { side: Side::Left, along } if (along - 0.5).abs() < 0.01), "{msgs:?}");
        assert_eq!(msgs[1], (Some(b), Msg::Move { dx: -3, dy: 2 }));
        g.back(0.5);
        assert_eq!(g.remote_peer(), None);

        assert_eq!(g.on_move(960., 1079., 0., 5., true), Verdict::Swallow);
        assert_eq!(g.remote_peer(), Some(c));
        let msgs = drain_dest(&mut rx);
        assert_eq!(msgs[0].0, Some(c));
        assert!(matches!(msgs[0].1, Msg::Enter { side: Side::Top, along } if (along - 0.5).abs() < 0.01), "{msgs:?}");
    }

    /// Fuera del solape no cruza; dentro, `along` se mapea linealmente a la
    /// franja del destino; y un destino rotado se reorienta.
    #[test]
    fn fuera_del_solape_no_cruza_y_dentro_mapea_along() {
        let b = id_falso();
        let (g, mut rx) = grab_con_salidas(vec![salida(b, Side::Right, 0.5, 1.0, 0.0, 0.25)]);

        // Arriba: el punto está en el borde pero fuera del solape (0,5..1).
        assert_eq!(g.on_move(1919., 100., 5., 0., true), Verdict::Pass);
        assert!(!g.is_remote());
        assert!(!drain(&mut rx).iter().any(|m| matches!(m, Msg::Enter { .. })));

        // A las tres cuartas partes: entra a la mitad de la franja del destino (0,125).
        assert_eq!(g.on_move(1919., 809., 5., 0., true), Verdict::Swallow);
        let msgs = drain_dest(&mut rx);
        let enters: Vec<_> = msgs.iter().filter(|(_, m)| matches!(m, Msg::Enter { .. })).collect();
        assert_eq!(enters.len(), 1, "{msgs:?}");
        assert_eq!(enters[0].0, Some(b));
        assert!(matches!(enters[0].1, Msg::Enter { side: Side::Left, along } if (along - 0.125).abs() < 0.01), "{msgs:?}");
        g.back(0.125);

        // Con el destino rotado 90° en sentido horario, su lado izquierdo del
        // lienzo es su lado inferior nativo, sin invertir la fracción.
        let mut rotada = salida(b, Side::Right, 0., 1., 0., 1.);
        rotada.to_rot = 90;
        let (g, mut rx) = grab_con_salidas(vec![rotada]);
        assert_eq!(g.on_move(1919., 270., 5., 0., true), Verdict::Swallow);
        let msgs = drain(&mut rx);
        assert!(matches!(msgs[0], Msg::Enter { side: Side::Bottom, along } if (along - 0.25).abs() < 0.02), "{msgs:?}");
    }

    /// Hacia un equipo virtual el arrastre al borde no se arma (no hay a quién
    /// mandarle archivos), pero el cursor sí cruza sin arrastrar, y
    /// `drop_edge` lo ignora.
    #[test]
    fn el_arrastre_no_se_arma_hacia_un_virtual_pero_el_cursor_si_cruza() {
        let v = id_falso();
        let mut salida_v = salida(v, Side::Right, 0., 1., 0., 1.);
        salida_v.es_virtual = true;
        let (g, mut rx) = grab_con_salidas(vec![salida_v]);
        let events = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        g.on_drag_edge(move |event| seen.lock().unwrap().push(event));

        assert_eq!(g.drop_edge(), None, "sin salida real no hay borde de arrastre");
        // Arrastrando contra el borde: no cruza (como siempre) y no arma nada.
        g.on_button(Button::Left, true);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass);
        assert!(!g.is_remote());
        g.on_button(Button::Left, false);
        assert!(events.lock().unwrap().is_empty(), "el arrastre no se armó: {:?}", events.lock().unwrap());
        assert!(!drain(&mut rx).iter().any(|m| matches!(m, Msg::Enter { .. })));

        // Sin arrastrar, el cursor cruza al virtual con su destino marcado.
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow);
        assert_eq!(g.remote_peer(), Some(v));
    }

    /// Controlando desde una ventana, el teclado entero va al otro y el cursor no cruza;
    /// Ctrl+Alt+Esc lo devuelve y suelta allá lo apretado.
    #[test]
    fn con_la_ventana_el_teclado_va_al_otro_y_el_cursor_no_cruza() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let g = Grab::new(Some(Side::Right), Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]), tx);
        g.set_connected(true);
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        // ⌘ ya estaba apretada aquí: su subida es de aquí.
        assert_eq!(g.on_key(keys::LEFT_META, true), Verdict::Pass);
        g.pause_crossing(true);
        g.send_keys_to(Some(peer));
        assert_eq!(g.on_key(keys::LEFT_META, false), Verdict::Pass);
        assert!(rx.try_recv().is_err());

        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Pass, "no cruza");
        assert_eq!(g.on_key(keys::LEFT_META, true), Verdict::Swallow);
        assert_eq!(g.on_key(0x2B, true), Verdict::Swallow, "⌘Tab no llega a este equipo");
        assert_eq!(rx.try_recv().unwrap(), (Some(peer), Msg::Key { hid: keys::LEFT_META, down: true }));
        assert_eq!(rx.try_recv().unwrap(), (Some(peer), Msg::Key { hid: 0x2B, down: true }));

        g.on_key(keys::LEFT_CTRL, true);
        g.on_key(keys::LEFT_ALT, true);
        while rx.try_recv().is_ok() {}
        assert_eq!(g.on_key(keys::ESCAPE, true), Verdict::Swallow);
        assert_eq!(g.keys_to(), None);
        let mut up: Vec<u16> = std::iter::from_fn(|| rx.try_recv().ok()).map(|(_, msg)| match msg {
            Msg::Key { hid, down: false } => hid,
            other => panic!("{other:?}"),
        }).collect();
        up.sort();
        let mut held = vec![keys::LEFT_META, 0x2B, keys::LEFT_CTRL, keys::LEFT_ALT];
        held.sort();
        assert_eq!(up, held);
        // Sus subidas no se ven aquí, y después el teclado es de este equipo.
        for hid in held.into_iter().chain([keys::ESCAPE]) {
            assert_eq!(g.on_key(hid, false), Verdict::Swallow);
        }
        assert_eq!(g.on_key(0x04, true), Verdict::Pass);
        g.pause_crossing(false);
        assert_eq!(g.on_move(1919., 540., 5., 0., true), Verdict::Swallow, "vuelve a cruzar");
    }
}
