//! El backend del sistema en memoria, para el equipo simulado (feature
//! `simulado`) y para sus pruebas: una pantalla virtual por defecto de
//! 1920×1080, un cursor virtual que [`move_to`] mueve, los botones y las
//! teclas apretados como estado observable, y los `Grab` registrados en una
//! lista (puede haber varios servicios en un mismo proceso de prueba).
//!
//! Nunca instala ganchos, inyecta entrada, captura la pantalla real ni
//! toca el portapapeles real: no hace nada de eso porque no llama a ningún
//! sistema. Con la feature activa reemplaza en compilación a `macos.rs` y
//! `windows.rs`, que ni se compilan.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::layout::{Rect, Screens};
use crate::proto::Button;
use crate::source::Grab;

pub const PARK_INSET: f64 = 0.0;

/// El tamaño por defecto de la pantalla virtual, en el origen.
const DEFAULT_W: f64 = 1920.0;
const DEFAULT_H: f64 = 1080.0;

struct State {
    width: f64,
    height: f64,
    cursor: (f64, f64),
    buttons: HashSet<Button>,
    keys: HashSet<u16>,
    grabs: Vec<Arc<Grab>>,
    /// Cuántos `move_to` van: sirve para el resumen de movimiento en la terminal.
    moves: u64,
}

impl State {
    fn nueva() -> Self {
        Self {
            width: DEFAULT_W,
            height: DEFAULT_H,
            cursor: cursor_inicial(),
            buttons: HashSet::new(),
            keys: HashSet::new(),
            grabs: Vec::new(),
            moves: 0,
        }
    }
}

/// Dónde parte el cursor virtual: al centro en el binario simulado; en los
/// tests parte en (0, 0), como suponen las pruebas de `target` escritas para
/// el backend `none`, y el estado es por hilo para que las pruebas en
/// paralelo no se pisen el cursor unas a otras.
fn cursor_inicial() -> (f64, f64) {
    if cfg!(test) {
        (0.0, 0.0)
    } else {
        (DEFAULT_W / 2.0, DEFAULT_H / 2.0)
    }
}

#[cfg(test)]
std::thread_local! {
    static LOCAL: std::cell::RefCell<State> = std::cell::RefCell::new(State::nueva());
}

#[cfg(not(test))]
fn estado_global() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::nueva()))
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    #[cfg(test)]
    {
        LOCAL.with(|local| f(&mut local.borrow_mut()))
    }
    #[cfg(not(test))]
    {
        f(&mut estado_global().lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Candado para serializar las pruebas que comparten este estado global.
pub fn candado() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Deja todo como al partir: pantalla 1920×1080, cursor al centro, nada
/// apretado y sin ganchos registrados. Para las pruebas.
pub fn reiniciar() {
    with_state(|s| {
        s.width = DEFAULT_W;
        s.height = DEFAULT_H;
        s.cursor = cursor_inicial();
        s.buttons.clear();
        s.keys.clear();
        s.grabs.clear();
        s.moves = 0;
    });
}

/// Cambia el tamaño de la pantalla virtual (la que ve el otro equipo).
pub fn set_virtual_screen(width: u32, height: u32) {
    let (w, h) = ((width.max(2)) as f64, (height.max(2)) as f64);
    with_state(|s| {
        s.width = w;
        s.height = h;
        s.cursor = (s.cursor.0.clamp(0.0, w - 1.0), s.cursor.1.clamp(0.0, h - 1.0));
    });
}

/// El tamaño de la pantalla virtual, en píxeles.
pub fn virtual_screen() -> (u32, u32) {
    with_state(|s| (s.width as u32, s.height as u32))
}

/// Los ganchos registrados con [`start_capture`], en orden de registro.
pub fn grabs() -> Vec<Arc<Grab>> {
    with_state(|s| s.grabs.clone())
}

/// El estado observable del cursor virtual: su posición, si está «aquí»
/// (ningún gancho lo tiene afuera) y qué botones y teclas están apretados.
pub fn estado_cursor() -> ((f64, f64), bool, Vec<Button>, Vec<u16>) {
    with_state(|s| {
        let here = s.grabs.iter().all(|g| !g.is_remote());
        let mut buttons: Vec<_> = s.buttons.iter().copied().collect();
        buttons.sort_by_key(|b| *b as i32);
        let mut keys: Vec<_> = s.keys.iter().copied().collect();
        keys.sort_unstable();
        (s.cursor, here, buttons, keys)
    })
}

/// Cuántos `move_to` van desde el principio (o desde [`reiniciar`]).
pub fn movimientos() -> u64 {
    with_state(|s| s.moves)
}

/// Simula que el dueño usa su equipo: alimenta [`Grab::on_move`] de cada
/// gancho registrado con deltas de 7 px cada 20 ms durante `duracion`.
/// Cada delta supera el umbral de `LocalUse` (más de 6 px en 150 ms), así
/// que el `Yield` sale por el camino normal del servicio. La dirección se
/// invierte despacio (cada 800 ms), para no parecer una sacudida.
pub fn simular_uso_local(duracion: Duration) {
    let grabs = grabs();
    if grabs.is_empty() || duracion.is_zero() {
        return;
    }
    let started = Instant::now();
    let (mut x, mut y) = cursor();
    let mut dir = 1.0f64;
    let mut leg_at = started;
    loop {
        let now = Instant::now();
        if now.duration_since(started) >= duracion {
            return;
        }
        if now.duration_since(leg_at) >= Duration::from_millis(800) {
            dir = -dir;
            leg_at = now;
        }
        let (w, h) = virtual_screen();
        let dx = 7.0 * dir;
        x = (x + dx).clamp(40.0, (w as f64 - 41.0).max(40.0));
        y = y.clamp(0.0, (h as f64 - 1.0).max(0.0));
        for grab in &grabs {
            grab.on_move(x, y, dx, 0.0, true);
        }
        with_state(|s| s.cursor = (x, y));
        if let Some(rest) = Duration::from_millis(20).checked_sub(now.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

pub fn prepare() {
    with_state(|_| {});
}

pub fn screens() -> Screens {
    with_state(|s| Screens(vec![Rect { x: 0.0, y: 0.0, w: s.width, h: s.height }]))
}

pub fn cursor() -> (f64, f64) {
    with_state(|s| s.cursor)
}

pub fn move_to(x: f64, y: f64, _dx: f64, _dy: f64) {
    with_state(|s| {
        s.cursor = (x.clamp(0.0, (s.width - 1.0).max(0.0)), y.clamp(0.0, (s.height - 1.0).max(0.0)));
        s.moves = s.moves.wrapping_add(1);
    });
}

pub fn button(button: Button, down: bool) {
    with_state(|s| {
        if down {
            s.buttons.insert(button);
        } else {
            s.buttons.remove(&button);
        }
    });
}

pub fn wheel(_dx: f32, _dy: f32) {}

pub fn key(hid: u16, down: bool, _repeat: bool) {
    with_state(|s| {
        if down {
            s.keys.insert(hid);
        } else {
            s.keys.remove(&hid);
        }
    });
}

pub fn input_blocked() -> Option<crate::proto::Blocked> {
    None
}

pub fn can_inject() -> bool {
    true
}

pub fn start_capture(grab: Arc<Grab>) -> anyhow::Result<()> {
    // No instala nada: solo anota el gancho, para que `simular_uso_local`
    // pueda alimentarlo y las pruebas puedan encontrarlo.
    with_state(|s| s.grabs.push(grab));
    Ok(())
}

pub fn dragged_files() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// El borde por donde un arrastre de archivos de este equipo puede salir hacia el que lo controla.
pub fn set_target_edge(_edge: Option<(crate::layout::Side, Screens)>) {}

pub fn hold_cursor(x: f64, y: f64) {
    move_to(x, y, 0.0, 0.0);
}

pub fn release_cursor(x: f64, y: f64) {
    move_to(x, y, 0.0, 0.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Side;
    use crate::source::Verdict;
    use tokio::sync::mpsc;

    fn grab_schema(side: Side) -> (Arc<Grab>, mpsc::UnboundedReceiver<(Option<iroh::EndpointId>, crate::proto::Msg)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let g = Arc::new(Grab::new(Some(side), screens(), tx));
        (g, rx)
    }

    #[test]
    fn la_pantalla_virtual_es_1920x1080_por_defecto_y_cambia() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        assert_eq!(virtual_screen(), (1920, 1080));
        assert_eq!(screens(), Screens(vec![Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 }]));
        assert_eq!(cursor(), (0.0, 0.0), "en los tests el cursor parte en la esquina, como en el backend `none`");

        move_to(960.0, 540.0, 0.0, 0.0);
        set_virtual_screen(1280, 720);
        assert_eq!(virtual_screen(), (1280, 720));
        assert_eq!(screens().0[0].w, 1280.0);
        assert_eq!(cursor(), (960.0, 540.0), "adentro: no se mueve");

        set_virtual_screen(320, 240);
        assert_eq!(cursor(), (319.0, 239.0), "fuera: se sujeta al borde");
    }

    #[test]
    fn el_cursor_virtual_se_mueve_y_se_sujeta() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        move_to(100.0, 200.0, 0.0, 0.0);
        assert_eq!(cursor(), (100.0, 200.0));
        move_to(5000.0, -10.0, 0.0, 0.0);
        assert_eq!(cursor(), (1919.0, 0.0));
        assert_eq!(movimientos(), 2);
    }

    #[test]
    fn los_botones_y_las_teclas_quedan_como_estado_observable() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        button(Button::Left, true);
        key(0x04, true, false);
        key(0x04, true, true);
        let (_, here, buttons, keys) = estado_cursor();
        assert!(here);
        assert_eq!(buttons, vec![Button::Left]);
        assert_eq!(keys, vec![0x04]);

        button(Button::Left, false);
        key(0x04, false, false);
        let (_, _, buttons, keys) = estado_cursor();
        assert!(buttons.is_empty() && keys.is_empty());
    }

    #[test]
    fn start_capture_registra_varios_ganchos() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        let (a, _rx_a) = grab_schema(Side::Right);
        let (b, _rx_b) = grab_schema(Side::Left);
        start_capture(a.clone()).unwrap();
        start_capture(b.clone()).unwrap();
        assert_eq!(grabs().len(), 2);
        assert!(Arc::ptr_eq(&grabs()[0], &a));
    }

    /// «El dueño usa su equipo»: con la vigilancia prendida, el gancho avisa.
    #[test]
    fn el_uso_local_simulado_avisa_al_gancho() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        use std::sync::atomic::{AtomicUsize, Ordering};
        let told = Arc::new(AtomicUsize::new(0));
        let counter = told.clone();
        let (g, _rx) = grab_schema(Side::Right);
        g.on_local_use(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        g.set_watch_local(true);
        start_capture(g.clone()).unwrap();

        let antes = cursor();
        simular_uso_local(Duration::from_millis(300));
        assert!(told.load(Ordering::Relaxed) >= 1, "el uso local simulado debe avisar");
        // Y el cursor virtual se movió con el dueño.
        assert_ne!(cursor(), antes);
    }

    /// Sin vigilancia prendida, el uso simulado no avisa (es el gancho el que decide).
    #[test]
    fn sin_vigilancia_el_uso_local_simulado_no_avisa() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        use std::sync::atomic::{AtomicUsize, Ordering};
        let told = Arc::new(AtomicUsize::new(0));
        let counter = told.clone();
        let (g, _rx) = grab_schema(Side::Right);
        g.on_local_use(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        start_capture(g).unwrap();
        simular_uso_local(Duration::from_millis(150));
        assert_eq!(told.load(Ordering::Relaxed), 0);
    }

    /// El cursor está «aquí» mientras ningún gancho lo tenga afuera.
    #[test]
    fn el_cursor_esta_aqui_hasta_que_un_gancho_lo_saca() {
        let _lock = candado().lock().unwrap_or_else(|e| e.into_inner());
        reiniciar();
        let (g, _rx) = grab_schema(Side::Right);
        g.set_connected(true);
        start_capture(g.clone()).unwrap();
        assert!(estado_cursor().1);

        assert_eq!(g.on_move(1919.0, 540.0, 5.0, 0.0, true), Verdict::Swallow);
        assert!(!estado_cursor().1, "el cursor salió con este gancho");
        g.back(0.5);
        assert!(estado_cursor().1);
    }
}
