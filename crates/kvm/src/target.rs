//! El equipo que recibe: inyecta lo que llega y devuelve el cursor cuando
//! cruza de vuelta el borde por el que entró.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::keys;
use crate::layout::{Rect, Screens, Side};
use crate::proto::{Blocked, Button, Msg, Os, YieldReason};

/// Con `ATIC_KVM_TRACE=1` se anota cada movimiento cerca del borde de arriba (ver `Target::handle`).
fn trace_top() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ATIC_KVM_TRACE").is_some())
}

/// Cada cuánto se vuelven a leer las pantallas mientras el cursor está aquí.
const SCREENS_EVERY: Duration = Duration::from_secs(1);
/// Cada cuánto se mira si el sistema deja inyectar (`sys::input_blocked`) mientras llega algo.
const BLOCKED_EVERY: Duration = Duration::from_millis(300);
/// Si hubo uso local hace menos que esto, [`Msg::Enter`] no se acepta: se
/// contesta [`Msg::Yield`] `Busy` (o [`Msg::Back`] a uno viejo). También es
/// lo que dura la pausa del control de pantalla ajena por uso local.
pub(crate) const LOCAL_USE_BUSY: Duration = Duration::from_millis(1500);

/// El punto del monitor compartido (`area`, en coordenadas del cursor de
/// este equipo) que mando quien mira con una fracción (`x`, `y`): se sujetan
/// a 0..1, así que un valor fuera de rango cae en el borde.
pub(crate) fn area_point(area: &Rect, x: f64, y: f64) -> (f64, f64) {
    (area.x + x.clamp(0.0, 1.0) * area.w, area.y + y.clamp(0.0, 1.0) * area.h)
}

/// Una entrada física de este equipo, para el detector de uso local. Lo
/// inyectado ([`Target`]) nunca llega aquí: solo lo ve [`crate::source::Grab`],
/// y ahí solo lo físico (el gancho sella lo inyectado y no lo pasa).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LocalInput {
    Move { dx: f64, dy: f64 },
    Button,
    Key,
    Wheel,
}

/// Detector puro de «alguien está usando este equipo»: acumula el movimiento
/// del mouse en una ventana corta y dice que sí cuando pasa un umbral pensado
/// para no confundir un roce con usar el equipo.
///
/// - Movimiento: vale si dentro de **150 ms** se suman más de **6 px** entre
///   `|dx| + |dy|` (Manhattan, la suma de los dos ejes; es lo que se lee como
///   «se movió» sin importar la dirección). Un roce de 5 px no alcanza; 10 px
///   en 100 ms sí; 10 px repartidos en 1 s, no (la ventana se cierra).
/// - Clic, tecla o rueda: cuentan siempre, en el acto.
///
/// [`feed`](LocalUse::feed) devuelve `true` solo en el evento que cruza el
/// umbral (y guarda cuándo fue en [`last_use`](LocalUse::last_use)); al
/// cruzar, la acumulación parte de cero.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LocalUse {
    moved: f64,
    window_at: Option<Instant>,
    last: Option<Instant>,
}

/// Más de esto (suma de `|dx| + |dy|`) dentro de [`LOCAL_MOVE_WINDOW`] es uso.
const LOCAL_MOVE_PX: f64 = 6.0;
/// La ventana en que se suma el movimiento del mouse.
const LOCAL_MOVE_WINDOW: Duration = Duration::from_millis(150);

impl LocalUse {
    pub(crate) fn feed(&mut self, input: LocalInput, now: Instant) -> bool {
        match input {
            LocalInput::Move { dx, dy } => {
                let expired = self.window_at.is_none_or(|at| now.duration_since(at) > LOCAL_MOVE_WINDOW);
                if expired {
                    self.window_at = Some(now);
                    self.moved = 0.0;
                }
                self.moved += dx.abs() + dy.abs();
                if self.moved > LOCAL_MOVE_PX {
                    self.moved = 0.0;
                    self.window_at = Some(now);
                    self.last = Some(now);
                    true
                } else {
                    false
                }
            }
            LocalInput::Button | LocalInput::Key | LocalInput::Wheel => {
                self.moved = 0.0;
                self.window_at = Some(now);
                self.last = Some(now);
                true
            }
        }
    }

    /// Cuándo fue el último uso que cruzó el umbral.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn last_use(&self) -> Option<Instant> {
        self.last
    }

    /// Parte de cero (al empezar a vigilar): lo de antes no cuenta.
    pub(crate) fn reset(&mut self) {
        self.moved = 0.0;
        self.window_at = None;
        self.last = None;
    }
}

pub struct Target {
    screens: Screens,
    /// Cuándo se leyeron `screens`. Al volver de la suspensión (o al conectar o quitar un
    /// monitor) cambian con el cursor aquí: con las viejas, el borde por el que entró podía
    /// quedar en una pantalla que ya no está y el cursor no volvía nunca.
    screens_at: Option<Instant>,
    /// Lee las pantallas de este equipo; cambia en los tests.
    read_screens: fn() -> Screens,
    /// Por dónde entró el cursor; `None` mientras el cursor está en el otro.
    entered: Option<Side>,
    /// A qué fracción del borde entró (para devolverlo ahí al ceder, `yield_now`).
    entered_along: f64,
    /// Cuándo se usó este equipo localmente por última vez (lo lleva el
    /// servicio desde el gancho): si fue hace poco, un `Enter` no se acepta.
    last_local_use: Option<Instant>,
    /// El monitor que este equipo comparte con quien lo mira y controla
    /// ([`Msg::PointerAt`]): `Some` solo mientras el control está en `On`.
    /// Con él, botones, rueda y teclas se aceptan aunque el cursor del
    /// mouse compartido no esté aquí (`entered` es `None`).
    screen_area: Option<Rect>,
    /// El otro entiende [`Msg::Yield`]: sin esto, al ceder o rechazar se le
    /// manda [`Msg::Back`] como siempre.
    yield_capable: bool,
    /// El controlador entiende [`Msg::Exit`]: al empujar hacia fuera por
    /// cualquier borde expuesto se le avisa eso (sin soltar el cursor) y él
    /// decide; si no, solo por el de entrada va [`Msg::Back`], como hoy.
    layout3_capable: bool,
    /// Lado por el que ya se avisó `Exit` en este empujón: no se repite hasta
    /// volver a moverse hacia dentro.
    exit_sent: Option<Side>,
    keys: HashSet<u16>,
    buttons: HashSet<Button>,
    /// Ctrl por ⌘ (o Windows) y al revés, entre sistemas distintos.
    swap: bool,
    /// Si este equipo puede inyectar (en macOS, el permiso de Accesibilidad); cambia en los tests.
    can_inject: fn() -> bool,
    /// Un arrastre con el botón izquierdo llegó al borde de vuelta: espera a que el
    /// servicio vea si trae archivos antes de devolver el cursor (`take_edge_drag`).
    edge_drag: Option<(Side, f64)>,
    /// Ya se avisó de este arrastre: no se repite mientras sigue empujando el borde.
    drag_told: bool,
    /// El sistema del otro (para mostrar sus teclas con su nombre, `hud`).
    peer: Os,
    /// Por qué no se puede inyectar ahora, cuándo se miró y si cambió desde que el
    /// servicio lo leyó (`take_blocked`).
    blocked: Option<Blocked>,
    blocked_at: Option<Instant>,
    blocked_changed: bool,
}

impl Target {
    pub fn new(peer: Os) -> Self {
        let mac = |os| os == Os::Macos;
        Self {
            screens: Screens::default(),
            screens_at: None,
            read_screens: crate::sys::screens,
            entered: None,
            entered_along: 0.5,
            last_local_use: None,
            screen_area: None,
            yield_capable: false,
            layout3_capable: false,
            exit_sent: None,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            swap: mac(peer) != mac(Os::current()),
            can_inject: crate::sys::can_inject,
            edge_drag: None,
            drag_told: false,
            peer,
            blocked: None,
            blocked_at: None,
            blocked_changed: false,
        }
    }

    /// Mira (a lo más cada `BLOCKED_EVERY`) si el sistema deja inyectar donde está el cursor.
    fn check_blocked(&mut self) {
        if self.blocked_at.is_some_and(|at| at.elapsed() < BLOCKED_EVERY) {
            return;
        }
        self.blocked_at = Some(Instant::now());
        self.set_blocked(crate::sys::input_blocked());
    }

    fn set_blocked(&mut self, blocked: Option<Blocked>) {
        if blocked != self.blocked {
            self.blocked = blocked;
            self.blocked_changed = true;
        }
    }

    /// Si cambió lo que no deja inyectar, lo nuevo (una vez).
    pub fn take_blocked(&mut self) -> Option<Option<Blocked>> {
        std::mem::take(&mut self.blocked_changed).then_some(self.blocked)
    }

    /// Atiende un mensaje; lo que devuelve va de vuelta al otro.
    pub fn handle(&mut self, msg: Msg) -> Option<Msg> {
        match msg {
            // Sin poder inyectar, aceptar sería mentirle al otro: contesta `Back` (o
            // `Yield { Blocked }` si lo entiende) y el cursor vuelve allá en vez de
            // quedar en un equipo que no lo mueve.
            Msg::Enter { along, .. } if !(self.can_inject)() => {
                tracing::warn!("no se puede controlar este equipo: falta el permiso para mover el mouse y el teclado");
                return Some(if self.yield_capable {
                    Msg::Yield { reason: YieldReason::Blocked }
                } else {
                    Msg::Back { along }
                });
            }
            Msg::Enter { side, along } => {
                // Alguien usó este equipo hace un instante: no se entra. Al que
                // entiende `Yield` se le dice `Busy`; a uno viejo, `Back` como siempre.
                if self.last_local_use.is_some_and(|at| at.elapsed() < LOCAL_USE_BUSY) {
                    tracing::info!("hay uso local en este equipo: no se acepta al otro ahora");
                    return Some(if self.yield_capable {
                        Msg::Yield { reason: YieldReason::Busy }
                    } else {
                        Msg::Back { along }
                    });
                }
                self.screens = (self.read_screens)();
                self.screens_at = Some(Instant::now());
                if let Some((x, y)) = self.screens.entry(side, along) {
                    crate::sys::move_to(x, y, 0.0, 0.0);
                }
                self.entered = Some(side);
                self.entered_along = along;
                self.exit_sent = None;
                self.drag_told = false;
                // Para que un arrastre de archivos aquí pueda salir por este borde hacia el otro.
                crate::sys::set_target_edge(Some((side, self.screens.clone())));
            }
            Msg::Move { dx, dy } => {
                let entered_side = self.entered?;
                self.check_blocked();
                self.refresh_screens();
                let (dx, dy) = (dx as f64, dy as f64);
                // Un `Exit` ya avisado se rearma al volver a moverse hacia dentro.
                if self.exit_sent.is_some_and(|s| s.outward(dx, dy) <= 0.0) {
                    self.exit_sent = None;
                }
                let (x, y) = crate::sys::cursor();
                // Por el borde de entrada primero: es el de vuelta de siempre.
                for side in [entered_side, Side::Left, Side::Right, Side::Top, Side::Bottom] {
                    if !self.layout3_capable && side != entered_side {
                        continue;
                    }
                    if side.outward(dx, dy) <= 0.0 {
                        continue;
                    }
                    let Some(along) = self.screens.at_edge(side, x, y) else { continue };
                    // Con el botón izquierdo apretado puede ser un arrastre de archivos hacia
                    // el otro equipo: el cursor espera en el borde mientras el servicio mira
                    // qué se arrastra, y después se devuelve (con los archivos ya en camino).
                    if self.buttons.contains(&Button::Left) {
                        if !self.drag_told {
                            self.drag_told = true;
                            self.edge_drag = Some((side, along));
                        }
                        return None;
                    }
                    if self.layout3_capable {
                        // Quien manda decide: el cursor no se suelta hasta que llegue un
                        // `Leave` (o no llega nada y el cursor se queda aquí). Un aviso por
                        // empujón: mientras se siga empujando este lado, no se repite.
                        if self.exit_sent == Some(side) {
                            return None;
                        }
                        self.exit_sent = Some(side);
                        return Some(Msg::Exit { side, along });
                    }
                    self.release_all();
                    self.entered = None;
                    return Some(Msg::Back { along });
                }
                let (nx, ny) = self.screens.clamp(x + dx, y + dy);
                crate::sys::move_to(nx, ny, dx, dy);
                if trace_top() && ny < 60.0 {
                    // Para investigar el cursor que se traba contra el borde de arriba: dónde estaba,
                    // cuánto se pidió moverlo, adónde se lo mandó y dónde quedó de verdad.
                    let (rx, ry) = crate::sys::cursor();
                    tracing::info!(x, y, dx, dy, nx, ny, rx, ry, ?entered_side, "kvm trace: movimiento cerca del borde de arriba");
                }
            }
            Msg::PointerAt { x, y } => {
                // Solo con el control en `On` (el servicio pone el área solo
                // entonces): sin área, el puntero de quien mira no hace nada.
                let Some(area) = self.screen_area else { return None };
                let (x, y) = area_point(&area, x, y);
                crate::sys::move_to(x, y, 0.0, 0.0);
            }
            // Botones, rueda y teclas solo con el cursor aquí, igual que el
            // movimiento, o con el control de pantalla ajena en `On` (hay
            // área). Al salir se suelta todo (`release_all`), así que una
            // subida que llega después no deja nada apretado.
            Msg::Button { button, down } => {
                if self.entered.is_none() && self.screen_area.is_none() {
                    return None;
                }
                self.check_blocked();
                if down {
                    self.buttons.insert(button);
                } else if !self.buttons.remove(&button) {
                    return None;
                }
                if !down && button == Button::Left {
                    self.drag_told = false;
                }
                crate::sys::button(button, down);
            }
            Msg::Wheel { dx, dy } => {
                if self.entered.is_none() && self.screen_area.is_none() {
                    return None;
                }
                crate::sys::wheel(dx, dy);
            }
            Msg::Key { hid, down } => {
                if self.entered.is_none() && self.screen_area.is_none() {
                    return None;
                }
                self.check_blocked();
                let sent = hid;
                let hid = if self.swap { keys::swap_ctrl_meta(hid) } else { hid };
                let repeat = down && !self.keys.insert(hid);
                if !down && !self.keys.remove(&hid) {
                    return None;
                }
                crate::sys::key(hid, down, repeat);
                crate::hud::key(sent, hid, down, self.peer);
            }
            Msg::Leave => {
                self.release_all();
                self.entered = None;
            }
            Msg::Hello { .. }
            | Msg::Approach { .. }
            | Msg::Back { .. }
            | Msg::Yield { .. }
            | Msg::ClipText { .. }
            | Msg::ClipImage { .. }
            | Msg::ClipMeta { .. }
            | Msg::ClipAck { .. }
            | Msg::Layout { .. }
            | Msg::Layout3 { .. }
            | Msg::Exit { .. }
            | Msg::Ping
            | Msg::Pong
            | Msg::Held
            | Msg::Control { .. }
            | Msg::Blocked { .. } => {}
        }
        None
    }

    fn refresh_screens(&mut self) {
        if self.screens_at.is_some_and(|at| at.elapsed() < SCREENS_EVERY) {
            return;
        }
        self.screens_at = Some(Instant::now());
        let screens = (self.read_screens)();
        // Una lectura vacía (el sistema reconfigurando las pantallas) no borra las que había.
        if !screens.is_empty() && screens != self.screens {
            tracing::info!(antes = ?self.screens, ahora = ?screens, "kvm: cambiaron las pantallas con el cursor aquí");
            self.screens = screens;
        }
    }

    /// Si un arrastre con el botón apretado llegó al borde de vuelta (y a qué altura):
    /// el servicio mira si trae archivos, los manda y devuelve el cursor. Una sola vez.
    pub fn take_edge_drag(&mut self) -> Option<f64> {
        self.edge_drag.take().map(|(_, along)| along)
    }

    /// El arrastre en el borde con su lado y altura (para avisar `Exit` a un
    /// controlador capaz, o `Back` a uno viejo). Una sola vez.
    pub fn take_edge_exit(&mut self) -> Option<(Side, f64)> {
        self.edge_drag.take()
    }

    /// El último uso local de este equipo (lo anota el servicio desde el
    /// gancho): con uso reciente, un `Enter` se rechaza (`Busy`).
    pub fn set_last_local_use(&mut self, at: Option<Instant>) {
        self.last_local_use = at;
    }

    /// El monitor que se comparte con quien mira y controla esta pantalla
    /// (`None` al terminar el control): el servicio lo pone solo mientras el
    /// control está en `On`. Al quitarlo se suelta todo lo apretado por ese
    /// control, para que no queden teclas ni botones pegados; si el cursor
    /// del mouse compartido está aquí (`entered`), lo suyo no se toca.
    pub fn set_screen_area(&mut self, area: Option<Rect>) {
        if self.screen_area == area {
            return;
        }
        self.screen_area = area;
        if area.is_none() && self.entered.is_none() {
            self.release_all();
        }
    }

    /// Si el otro entiende [`Msg::Yield`]: al ceder o rechazar se le manda eso;
    /// si no, [`Msg::Back`] como hasta ahora.
    /// Si este equipo puede inyectar ahora (en macOS, el permiso de Accesibilidad).
    pub fn can_inject_now(&self) -> bool {
        (self.can_inject)()
    }

    pub fn set_yield_capable(&mut self, capable: bool) {
        self.yield_capable = capable;
    }

    /// Si el controlador entiende [`Msg::Exit`]: no se suelta el cursor al
    /// empujar hacia fuera, se le avisa y él decide.
    pub fn set_layout3_capable(&mut self, capable: bool) {
        self.layout3_capable = capable;
    }

    /// Alguien está usando este equipo: soltar todo lo inyectado (botones y
    /// teclas, para que nada quede apretado) y dejar de estar controlado.
    /// Devuelve a qué fracción del borde había entrado el cursor (`None` si
    /// no estaba aquí), para que el servicio le mande `Yield` o `Back` ahí.
    pub fn yield_now(&mut self) -> Option<f64> {
        self.entered.take()?;
        self.release_all();
        Some(self.entered_along)
    }

    /// Suelta todo lo que quedó apretado (al devolver el cursor o al cortarse la sesión).
    pub fn release_all(&mut self) {
        self.edge_drag = None;
        self.exit_sent = None;
        self.drag_told = false;
        crate::sys::set_target_edge(None);
        for hid in std::mem::take(&mut self.keys) {
            crate::sys::key(hid, false, false);
        }
        crate::hud::clear();
        // Sin el cursor aquí no hay nada que avisar.
        self.set_blocked(None);
        self.blocked_at = None;
        for button in std::mem::take(&mut self.buttons) {
            crate::sys::button(button, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        // El mismo sistema en los dos lados: las teclas no se cambian.
        Target::new(Os::current())
    }

    /// Entró por la izquierda, donde había un monitor externo a la izquierda del de la
    /// laptop. Al volver de la suspensión el externo ya no está: con las pantallas viejas,
    /// el borde de la laptop no era borde (al lado «había» otra pantalla) y el cursor no
    /// volvía nunca.
    #[test]
    fn si_cambian_las_pantallas_el_cursor_igual_vuelve_por_el_borde() {
        use crate::layout::Rect;
        let mut t = target();
        // El cursor de los tests está en (0, 0): el borde izquierdo de la laptop.
        t.screens = Screens(vec![Rect { x: -1920.0, y: 0.0, w: 1920.0, h: 1080.0 }, Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 }]);
        t.entered = Some(Side::Left);
        t.read_screens = || Screens(vec![Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 }]);
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Back { .. })));
        assert!(t.entered.is_none());
    }

    #[test]
    fn una_lectura_vacia_no_borra_las_pantallas() {
        use crate::layout::Rect;
        let mut t = target();
        let laptop = Screens(vec![Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 }]);
        t.screens = laptop.clone();
        t.entered = Some(Side::Left);
        t.read_screens = Screens::default;
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Back { .. })));
        assert_eq!(t.screens, laptop);
    }

    #[test]
    fn sin_permiso_para_inyectar_no_acepta_el_cursor() {
        let mut t = target();
        t.can_inject = || false;
        assert_eq!(t.handle(Msg::Enter { side: Side::Right, along: 0.3 }), Some(Msg::Back { along: 0.3 }));
        assert!(t.entered.is_none());
        // Y lo que llegue después no se inyecta.
        assert_eq!(t.handle(Msg::Move { dx: 5, dy: 0 }), None);
    }

    #[test]
    fn sin_el_cursor_aqui_no_se_inyectan_teclas_ni_botones() {
        let mut t = target();
        t.handle(Msg::Key { hid: 0x04, down: true });
        t.handle(Msg::Button { button: Button::Left, down: true });
        assert!(t.keys.is_empty() && t.buttons.is_empty());

        t.handle(Msg::Enter { side: Side::Left, along: 0.5 });
        t.handle(Msg::Key { hid: 0x04, down: true });
        t.handle(Msg::Button { button: Button::Left, down: true });
        assert!(t.keys.contains(&0x04) && t.buttons.contains(&Button::Left));
    }

    #[test]
    fn un_arrastre_que_llega_al_borde_de_vuelta_espera_antes_de_devolver_el_cursor() {
        use crate::layout::Rect;
        let mut t = target();
        // Una pantalla; el cursor (que en los tests está en 0,0) en su borde izquierdo.
        t.screens = Screens(vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 }]);
        t.entered = Some(Side::Left);
        t.handle(Msg::Button { button: Button::Left, down: true });
        // Empujar hacia afuera con el botón apretado no devuelve el cursor: avisa.
        assert_eq!(t.handle(Msg::Move { dx: -5, dy: 0 }), None);
        assert!(t.entered.is_some());
        let along = t.take_edge_drag().expect("debe pedir mirar el arrastre");
        assert!((0.0..=1.0).contains(&along));
        // Una sola vez, aunque siga empujando.
        assert_eq!(t.handle(Msg::Move { dx: -5, dy: 0 }), None);
        assert!(t.take_edge_drag().is_none());
        // Soltar el botón y volver a empujar devuelve el cursor como siempre.
        t.handle(Msg::Button { button: Button::Left, down: false });
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Back { .. })));
        assert!(t.entered.is_none());
    }

    /// El cursor espera en el borde con el botón apretado; cuando el otro confirma que ya
    /// lo recuperó (`Leave`), se suelta el botón y termina el arrastre: si no, el archivo
    /// quedaba pegado al mouse y volvía a mandarse al entrar de nuevo.
    #[test]
    fn el_leave_tras_un_arrastre_en_el_borde_suelta_el_boton() {
        use crate::layout::Rect;
        let mut t = target();
        t.screens = Screens(vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 }]);
        t.entered = Some(Side::Left);
        t.handle(Msg::Button { button: Button::Left, down: true });
        t.handle(Msg::Move { dx: -5, dy: 0 });
        assert!(t.take_edge_drag().is_some());
        assert!(t.buttons.contains(&Button::Left));
        // El otro recuperó el cursor y lo confirma.
        assert_eq!(t.handle(Msg::Leave), None);
        assert!(t.entered.is_none());
        assert!(t.buttons.is_empty(), "el botón izquierdo debe soltarse");
        // Al volver a entrar, un empujón al borde sin botón devuelve el cursor sin esperar.
        t.handle(Msg::Enter { side: Side::Left, along: 0.5 });
        // `Enter` vuelve a leer las pantallas (en los tests, ninguna): se ponen otra vez.
        t.screens = Screens(vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 }]);
        assert!(t.take_edge_drag().is_none());
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Back { .. })));
    }

    #[test]
    fn sin_el_boton_apretado_el_borde_devuelve_el_cursor_al_tiro() {
        use crate::layout::Rect;
        let mut t = target();
        t.screens = Screens(vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 }]);
        t.entered = Some(Side::Left);
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Back { .. })));
        assert!(t.take_edge_drag().is_none());
    }

    /// Lo que quedó apretado se suelta al irse el cursor; las subidas que
    /// llegan después se ignoran, y lo que se apriete ya no entra.
    #[test]
    fn al_irse_el_cursor_se_suelta_todo_y_no_entra_nada_mas() {
        let mut t = target();
        t.handle(Msg::Enter { side: Side::Right, along: 0.2 });
        t.handle(Msg::Key { hid: 0x04, down: true });
        t.handle(Msg::Button { button: Button::Right, down: true });
        t.handle(Msg::Leave);
        assert!(t.entered.is_none());
        assert!(t.keys.is_empty() && t.buttons.is_empty());

        t.handle(Msg::Key { hid: 0x04, down: false });
        t.handle(Msg::Button { button: Button::Right, down: false });
        t.handle(Msg::Key { hid: 0x05, down: true });
        t.handle(Msg::Button { button: Button::Middle, down: true });
        assert!(t.keys.is_empty() && t.buttons.is_empty());

        // Al volver a entrar, todo como siempre.
        t.handle(Msg::Enter { side: Side::Right, along: 0.2 });
        t.handle(Msg::Key { hid: 0x05, down: true });
        t.handle(Msg::Key { hid: 0x05, down: false });
        assert!(t.keys.is_empty());
    }

    /// El umbral de roce: 5 px dentro de la ventana no alcanzan; 10 px en
    /// 100 ms sí; 10 px repartidos en 1 s no (la ventana de 150 ms se cierra).
    #[test]
    fn el_detector_de_uso_local_exige_mover_de_verdad() {
        use LocalInput::*;
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);

        let mut d = LocalUse::default();
        assert!(!d.feed(Move { dx: 3.0, dy: 0.0 }, at(0)));
        assert!(!d.feed(Move { dx: 2.0, dy: 0.0 }, at(50)), "5 px no deben bastar");
        assert_eq!(d.last_use(), None);
        assert!(d.feed(Move { dx: 5.0, dy: 0.0 }, at(100)), "10 px en 100 ms sí es uso");
        assert_eq!(d.last_use(), Some(at(100)));
        // Al cruzar parte de cero: otro roce chico no repite al tiro.
        assert!(!d.feed(Move { dx: 3.0, dy: 0.0 }, at(120)));

        // Los dos ejes suman (|dx| + |dy|).
        let mut d = LocalUse::default();
        assert!(!d.feed(Move { dx: 2.0, dy: 2.0 }, at(0)));
        assert!(d.feed(Move { dx: 2.0, dy: 1.0 }, at(50)), "4 + 3 px entre los dos ejes sí");

        // Repartido en 1 s: nunca se junta lo suficiente en una ventana.
        let mut d = LocalUse::default();
        for ms in [0u64, 400, 800] {
            assert!(!d.feed(Move { dx: 4.0, dy: 0.0 }, at(ms)), "a los {ms} ms no debe contar");
        }
        assert_eq!(d.last_use(), None);

        // Un solo movimiento grande cuenta en el acto.
        let mut d = LocalUse::default();
        assert!(d.feed(Move { dx: -10.0, dy: 0.0 }, at(0)));
    }

    #[test]
    fn clic_tecla_y_rueda_cuentan_siempre() {
        use LocalInput::*;
        let t0 = Instant::now();
        for input in [Button, Key, Wheel] {
            let mut d = LocalUse::default();
            assert!(d.feed(input, t0), "{input:?} debe contar al tiro");
            assert_eq!(d.last_use(), Some(t0));
        }
    }

    /// Al ceder por uso local se suelta todo lo inyectado y se deja de estar
    /// controlado, y se devuelve por dónde se entró.
    #[test]
    fn al_ceder_se_suelta_todo_lo_inyectado() {
        let mut t = target();
        assert_eq!(t.yield_now(), None, "sin cursor aquí no hay nada que ceder");
        t.handle(Msg::Enter { side: Side::Left, along: 0.3 });
        t.handle(Msg::Key { hid: 0x04, down: true });
        t.handle(Msg::Button { button: Button::Left, down: true });
        assert_eq!(t.yield_now(), Some(0.3));
        assert!(t.entered.is_none());
        assert!(t.keys.is_empty() && t.buttons.is_empty(), "nada queda apretado");
        assert_eq!(t.yield_now(), None);
        // Y lo que llegue del otro ya no se inyecta.
        t.handle(Msg::Key { hid: 0x05, down: true });
        assert!(t.keys.is_empty());
    }

    #[test]
    fn con_uso_local_reciente_no_deja_entrar_y_despues_de_1_5_s_si() {
        let mut t = target();
        t.yield_capable = true;
        t.last_local_use = Some(Instant::now());
        assert_eq!(
            t.handle(Msg::Enter { side: Side::Right, along: 0.4 }),
            Some(Msg::Yield { reason: YieldReason::Busy })
        );
        assert!(t.entered.is_none(), "no debe quedar controlado");

        // Pasados los 1,5 s, entra como siempre.
        t.last_local_use = Some(Instant::now() - Duration::from_millis(1600));
        assert_eq!(t.handle(Msg::Enter { side: Side::Right, along: 0.4 }), None);
        assert_eq!(t.entered, Some(Side::Right));

        // Sin uso reciente o sin uso nunca, también entra.
        let mut t = target();
        assert_eq!(t.handle(Msg::Enter { side: Side::Right, along: 0.4 }), None);
        assert!(t.entered.is_some());
    }

    #[test]
    fn a_un_equipo_viejo_se_le_devuelve_back_en_vez_de_yield() {
        // `yield_capable` queda en `false` (como con un equipo viejo).
        let mut t = target();
        t.last_local_use = Some(Instant::now());
        assert_eq!(t.handle(Msg::Enter { side: Side::Right, along: 0.4 }), Some(Msg::Back { along: 0.4 }));
        assert!(t.entered.is_none());

        let mut t = target();
        t.can_inject = || false;
        assert_eq!(t.handle(Msg::Enter { side: Side::Right, along: 0.4 }), Some(Msg::Back { along: 0.4 }));

        // Y a uno que sí entiende `yield`, sin permiso de inyección es `Blocked`.
        let mut t = target();
        t.can_inject = || false;
        t.yield_capable = true;
        assert_eq!(
            t.handle(Msg::Enter { side: Side::Right, along: 0.4 }),
            Some(Msg::Yield { reason: YieldReason::Blocked })
        );
    }

    /// La fracción que manda quien mira cae en el punto correcto del monitor
    /// compartido, y fuera de 0..1 se sujeta al borde.
    #[test]
    fn el_punto_del_area_se_calcula_y_se_sujeta() {
        let area = Rect { x: 100.0, y: 200.0, w: 800.0, h: 600.0 };
        assert_eq!(area_point(&area, 0.0, 0.0), (100.0, 200.0));
        assert_eq!(area_point(&area, 0.5, 0.5), (500.0, 500.0));
        assert_eq!(area_point(&area, 1.0, 1.0), (900.0, 800.0));
        assert_eq!(area_point(&area, -0.5, 2.0), (100.0, 800.0));
        assert_eq!(area_point(&area, 1.5, -1.0), (900.0, 200.0));
    }

    /// Sin área (control apagado o en pausa) el puntero de quien mira no hace
    /// nada; con área, botones y teclas se aceptan sin que el cursor del
    /// mouse compartido esté aquí, y al quitar el área se suelta lo apretado.
    #[test]
    fn sin_area_no_acepta_el_puntero_y_con_area_si_acepta_botones_y_teclas() {
        let area = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let mut t = target();
        assert_eq!(t.handle(Msg::PointerAt { x: 0.5, y: 0.5 }), None);
        t.handle(Msg::Button { button: Button::Left, down: true });
        t.handle(Msg::Key { hid: 0x04, down: true });
        assert!(t.keys.is_empty() && t.buttons.is_empty(), "sin área no se inyecta nada");

        t.set_screen_area(Some(area));
        assert_eq!(t.handle(Msg::PointerAt { x: 0.5, y: 0.5 }), None);
        t.handle(Msg::Button { button: Button::Left, down: true });
        t.handle(Msg::Key { hid: 0x04, down: true });
        t.handle(Msg::Wheel { dx: 0.0, dy: 1.0 });
        assert!(t.keys.contains(&0x04) && t.buttons.contains(&Button::Left), "con área se acepta sin entered");
        assert!(t.entered.is_none());

        // Al quitar el área (pasa a pausa o se apaga) nada queda apretado.
        t.set_screen_area(None);
        assert!(t.keys.is_empty() && t.buttons.is_empty(), "sin área se suelta lo apretado");
        // Y lo que llegue después ya no se acepta.
        t.handle(Msg::Key { hid: 0x05, down: true });
        t.handle(Msg::Button { button: Button::Right, down: true });
        assert!(t.keys.is_empty() && t.buttons.is_empty());
    }

    /// Quitar el área mientras el cursor del mouse compartido está aquí no
    /// suelta lo que ese cursor tiene apretado.
    #[test]
    fn quitar_el_area_con_el_cursor_aqui_no_suelta_lo_del_mouse_compartido() {
        let area = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let mut t = target();
        t.handle(Msg::Enter { side: Side::Left, along: 0.5 });
        t.handle(Msg::Key { hid: 0x04, down: true });
        t.set_screen_area(Some(area));
        t.set_screen_area(None);
        assert!(t.entered.is_some());
        assert!(t.keys.contains(&0x04), "lo del mouse compartido sigue apretado");
    }

    /// Con un controlador capaz, empujar hacia fuera por cualquier borde
    /// expuesto avisa `Exit` una vez por empujón y no suelta el cursor: recién
    /// el `Leave` lo suelta. Al volver a moverse hacia dentro se rearma.
    #[test]
    fn con_controlador_capaz_el_exit_avisa_sin_soltar_y_se_rearma_hacia_dentro() {
        use crate::layout::Rect;
        let mut t = target();
        t.layout3_capable = true;
        // El cursor de los tests está en (0, 0): esquina de izquierda y arriba.
        t.screens = Screens(vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 }]);
        t.entered = Some(Side::Left);
        t.handle(Msg::Key { hid: 0x04, down: true });

        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Exit { side: Side::Left, .. })));
        assert!(t.entered.is_some(), "no suelta el cursor al avisar");
        assert!(t.keys.contains(&0x04), "nada queda apretado: sigue controlado");
        // Seguir empujando el mismo lado no repite el aviso.
        assert_eq!(t.handle(Msg::Move { dx: -5, dy: 0 }), None);
        // Hacia dentro se rearma, y el próximo empujón avisa de nuevo.
        assert_eq!(t.handle(Msg::Move { dx: 2, dy: 0 }), None);
        // Con el backend simulado el cursor se movió de verdad a (2, 0): se
        // lo devuelve a la esquina, como si el usuario empujara hasta el borde.
        // (En el backend `none` de los tests esto no hace nada.)
        crate::sys::move_to(0.0, 0.0, 0.0, 0.0);
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Exit { side: Side::Left, .. })));
        // Por cualquier otro borde expuesto (arriba), también.
        assert!(matches!(t.handle(Msg::Move { dx: 0, dy: -5 }), Some(Msg::Exit { side: Side::Top, .. })));
        assert!(t.entered.is_some());
        // Recién el `Leave` del controlador suelta todo.
        t.handle(Msg::Leave);
        assert!(t.entered.is_none());
        assert!(t.keys.is_empty());
    }

    /// Con un controlador viejo, por un lado que no es el de entrada no pasa
    /// nada, y por el de entrada devuelve el cursor como hoy.
    #[test]
    fn con_controlador_viejo_solo_devuelve_por_el_lado_de_entrada() {
        use crate::layout::Rect;
        let mut t = target();
        t.screens = Screens(vec![Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 }]);
        t.entered = Some(Side::Left);
        assert_eq!(t.handle(Msg::Move { dx: 0, dy: -5 }), None, "arriba no es el lado de entrada");
        assert!(t.entered.is_some());
        assert!(matches!(t.handle(Msg::Move { dx: -5, dy: 0 }), Some(Msg::Back { .. })));
        assert!(t.entered.is_none());
    }
}
