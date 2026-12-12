//! El equipo que recibe: inyecta lo que llega y devuelve el cursor cuando
//! cruza de vuelta el borde por el que entró.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::keys;
use crate::layout::{Screens, Side};
use crate::proto::{Blocked, Button, Msg, Os};

/// Con `ATIC_KVM_TRACE=1` se anota cada movimiento cerca del borde de arriba (ver `Target::handle`).
fn trace_top() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ATIC_KVM_TRACE").is_some())
}

/// Cada cuánto se vuelven a leer las pantallas mientras el cursor está aquí.
const SCREENS_EVERY: Duration = Duration::from_secs(1);
/// Cada cuánto se mira si el sistema deja inyectar (`sys::input_blocked`) mientras llega algo.
const BLOCKED_EVERY: Duration = Duration::from_millis(300);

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
    keys: HashSet<u16>,
    buttons: HashSet<Button>,
    /// Ctrl por ⌘ (o Windows) y al revés, entre sistemas distintos.
    swap: bool,
    /// Si este equipo puede inyectar (en macOS, el permiso de Accesibilidad); cambia en los tests.
    can_inject: fn() -> bool,
    /// Un arrastre con el botón izquierdo llegó al borde de vuelta: espera a que el
    /// servicio vea si trae archivos antes de devolver el cursor (`take_edge_drag`).
    edge_drag: Option<f64>,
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
            // Sin poder inyectar, aceptar sería mentirle al otro: contesta `Back` y el cursor
            // vuelve allá en vez de quedar en un equipo que no lo mueve.
            Msg::Enter { along, .. } if !(self.can_inject)() => {
                tracing::warn!("no se puede controlar este equipo: falta el permiso para mover el mouse y el teclado");
                return Some(Msg::Back { along });
            }
            Msg::Enter { side, along } => {
                self.screens = (self.read_screens)();
                self.screens_at = Some(Instant::now());
                if let Some((x, y)) = self.screens.entry(side, along) {
                    crate::sys::move_to(x, y, 0.0, 0.0);
                }
                self.entered = Some(side);
                self.drag_told = false;
                // Para que un arrastre de archivos aquí pueda salir por este borde hacia el otro.
                crate::sys::set_target_edge(Some((side, self.screens.clone())));
            }
            Msg::Move { dx, dy } => {
                let side = self.entered?;
                self.check_blocked();
                self.refresh_screens();
                let (dx, dy) = (dx as f64, dy as f64);
                let (x, y) = crate::sys::cursor();
                if side.outward(dx, dy) > 0.0 {
                    if let Some(along) = self.screens.at_edge(side, x, y) {
                        // Con el botón izquierdo apretado puede ser un arrastre de archivos hacia
                        // el otro equipo: el cursor espera en el borde mientras el servicio mira
                        // qué se arrastra, y después se devuelve (con los archivos ya en camino).
                        if self.buttons.contains(&Button::Left) {
                            if !self.drag_told {
                                self.drag_told = true;
                                self.edge_drag = Some(along);
                            }
                            return None;
                        }
                        self.release_all();
                        self.entered = None;
                        return Some(Msg::Back { along });
                    }
                }
                let (nx, ny) = self.screens.clamp(x + dx, y + dy);
                crate::sys::move_to(nx, ny, dx, dy);
                if trace_top() && ny < 60.0 {
                    // Para investigar el cursor que se traba contra el borde de arriba: dónde estaba,
                    // cuánto se pidió moverlo, adónde se lo mandó y dónde quedó de verdad.
                    let (rx, ry) = crate::sys::cursor();
                    tracing::info!(x, y, dx, dy, nx, ny, rx, ry, ?side, "kvm trace: movimiento cerca del borde de arriba");
                }
            }
            // Botones, rueda y teclas solo con el cursor aquí, igual que el
            // movimiento. Al salir se suelta todo (`release_all`), así que una
            // subida que llega después no deja nada apretado.
            Msg::Button { button, down } => {
                self.entered?;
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
                self.entered?;
                crate::sys::wheel(dx, dy);
            }
            Msg::Key { hid, down } => {
                self.entered?;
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
            | Msg::Back { .. }
            | Msg::ClipText { .. }
            | Msg::ClipImage { .. }
            | Msg::Layout { .. }
            | Msg::Ping
            | Msg::Pong
            | Msg::Held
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
        self.edge_drag.take()
    }

    /// Suelta todo lo que quedó apretado (al devolver el cursor o al cortarse la sesión).
    pub fn release_all(&mut self) {
        self.edge_drag = None;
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
}
