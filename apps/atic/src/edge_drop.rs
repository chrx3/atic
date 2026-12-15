//! El escudo del borde al soltar un arrastre hacia otro equipo (solo macOS).
//!
//! Arrastrar archivos hasta el borde que da a otro computador los manda al
//! soltarlos (`crates/kvm`: `Event::DragArmed` en `computers.rs`). El gancho
//! de kvm solo escucha, así que en macOS el «soltar» también le llega a la
//! aplicación que está debajo: si ahí está el escritorio, Finder MUEVE los
//! archivos y las rutas que se están mandando dejan de existir (el envío
//! falla y los archivos quedan en otro lado).
//!
//! Mientras el arrastre está armado, este módulo abre una ventana
//! transparente y angosta pegada a ese borde (~64 px hacia adentro, por todo
//! el lado), por encima de las demás y sin tomar el foco. Acepta el drop de
//! archivos sin hacer nada con ellos y declarando la operación como COPIA,
//! para que el origen no los mueva ni los borre. Al desarmarse (que también
//! llega al soltar) se cierra con ~300 ms de gracia para que AppKit alcance
//! a entregar el drop, y sola si pasan 10 s sin señales, si se apaga
//! compartir o al cerrar la app (la ventana muere con el proceso).
//!
//! Por qué copia, sin tocar la plataforma: en GPUI macOS, `draggingEntered`
//! devuelve `NSDragOperation::Copy` para todo arrastre que no nació en la
//! misma ventana (`vendor/gpui_platform_macos/src/window.rs:4073`; igual
//! `dragging_updated`, `:4090`), y toda ventana de GPUI se registra para
//! `NSFilenamesPboardType` al crearse (`:1135-1139`), así que una ventana
//! abierta DURANTE el arrastre queda elegible de inmediato: AppKit vuelve a
//! evaluar el destino en el siguiente movimiento del cursor y le manda
//! `draggingEntered` aunque no esté activa (ser destino de arrastre no pide
//! foco). Con un `on_drop::<ExternalPaths>` cubriendo la ventana, el resto
//! del camino en GPUI también queda del lado de aceptar.
//!
//! A diferencia de `cross_overlay.rs`, `file_fly.rs` y los espejos de
//! `spread.rs`, esta ventana NO deja pasar los clics mientras está armada:
//! con `IgnoresMouseEvents` AppKit la salta como destino y el Finder de
//! abajo se queda con el soltar, que es justo lo que se viene a evitar.
//!
//! Windows no necesita esto: allá kvm ya registra su propio `IDropTarget`
//! en el borde (`crates/kvm/src/sys/windows.rs`, `drop_target`: ventana
//! invisible siempre encima que al entrar lee los archivos y acepta como
//! copia), así que el escudo es cosa de macOS.
//!
//! La señal visual es solo un tinte en la franja: el texto («Suelta para
//! mandar…») ya lo dicen el tab de la pill y el notch (`drag_hint`, las
//! claves `pill.devices.panel.xferDrag*`), y la franja de `cross_overlay`
//! es para el cursor que viene de allá, no para este arrastre. Repetirlo
//! acá sería decir lo mismo dos veces.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use atic_kvm::Side;
use gpui::{
    div, point, prelude::*, px, size, App, Bounds, Context, DragMoveEvent, ExternalPaths, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use crate::computers;
use crate::cross_overlay::Area;

/// Cuánto entra la franja desde el borde, en px.
const DEPTH: f32 = 64.0;
/// La gracia tras desarmarse para que el drop alcance a entregarse.
const GRACE: Duration = Duration::from_millis(300);
/// Sin señales del arrastre por este plazo, la ventana se cierra sola.
const STALE: Duration = Duration::from_secs(10);
/// Cada cuánto se resuelve lado y pantalla de nuevo mientras dura el
/// arrastre (leer el estado cuesta: entre medio solo se refresca el plazo).
const FULL_SYNC_EVERY: Duration = Duration::from_millis(250);

/// La ventana escudo: una franja en un borde de una pantalla, abierta
/// mientras el arrastre está armado.
pub struct EdgeDropView {
    /// El equipo destino (su id): el mismo aviso repetido no reabre nada.
    peer: String,
    side: Side,
    screen: Area,
    /// Última señal del arrastre armado + [`STALE`].
    deadline: Instant,
    /// Desarmado: cuándo se cierra (desarme + [`GRACE`]).
    close_at: Option<Instant>,
}

impl EdgeDropView {
    fn new(peer: String, side: Side, screen: Area, now: Instant) -> Self {
        Self { peer, side, screen, deadline: now + STALE, close_at: None }
    }

    /// Llegó otra señal de que sigue armado: plazo nuevo, sin cierre.
    fn arm(&mut self, now: Instant) {
        self.deadline = now + STALE;
        self.close_at = None;
    }

    /// Se desarmó (también pasa al soltar): se cierra tras la gracia.
    fn disarm(&mut self, now: Instant) {
        if self.close_at.is_none() {
            self.close_at = Some(now + GRACE);
        }
    }

    /// Ya cumplió: sin señales por [`STALE`] o pasada la gracia del desarme.
    fn expired(&self, now: Instant) -> bool {
        now >= self.deadline || self.close_at.is_some_and(|at| now >= at)
    }
}

impl Render for EdgeDropView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut fill = crate::theme::hsla(computers::TAB_BLUE);
        fill.a = 0.16;
        let mut line = crate::theme::hsla(computers::TAB_BLUE);
        line.a = 0.45;
        // La línea brillante va pegada al borde; el resto, un tinte suave.
        let edge_line = match self.side {
            Side::Left => div().absolute().left(px(0.)).top(px(0.)).w(px(4.)).h_full().flex_none().bg(line),
            Side::Right => div().absolute().right(px(0.)).top(px(0.)).w(px(4.)).h_full().flex_none().bg(line),
            Side::Top => div().absolute().left(px(0.)).top(px(0.)).w_full().h(px(4.)).flex_none().bg(line),
            Side::Bottom => div().absolute().left(px(0.)).bottom(px(0.)).w_full().h(px(4.)).flex_none().bg(line),
        };
        div()
            .size_full()
            .bg(fill)
            .child(edge_line)
            // Aceptar el drop sin hacer nada con los archivos: el envío lo
            // hace kvm con las rutas que juntó al armarse, y la operación de
            // AppKit sale como copia (ver el doc del módulo), así el origen
            // no los mueve aunque Finder esté debajo.
            .on_drag_move::<ExternalPaths>(cx.listener(|_view, _event: &DragMoveEvent<ExternalPaths>, _window, _cx| {}))
            .on_drop(cx.listener(|_view, _paths: &ExternalPaths, _window, _cx| {}))
    }
}

/// Las ventanas escudo que hay abiertas (a lo más una).
fn shields(cx: &mut App) -> Vec<WindowHandle<EdgeDropView>> {
    cx.windows().into_iter().filter_map(|w| w.downcast::<EdgeDropView>()).collect()
}

/// El arrastre armado, si de verdad hay un botón abajo: sin él nadie arrastra
/// nada, y un «se desarmó» perdido dejaría la franja tapando ese borde.
fn arrastre() -> Option<computers::DragHint> {
    computers::drag_hint_now().filter(|_| crate::win::left_button_down())
}

/// La última resolución completa (lado y pantalla) de `sync`.
static LAST_FULL: Mutex<Option<Instant>> = Mutex::new(None);

/// Pone el escudo al día con el arrastre armado. La pill la llama en cada
/// sondeo solo si hay arrastre (`computers::drag_hint_now`); entre
/// resoluciones completas refresca el plazo sin leer todo el estado.
pub fn sync(cx: &mut App) {
    let Some(hint) = arrastre() else {
        return;
    };
    let now = Instant::now();
    let open = shields(cx);
    if let Some(handle) = open.first() {
        let same_peer = handle.update(cx, |view, _, _| view.peer == hint.id).unwrap_or(false);
        let due = LAST_FULL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none_or(|at| now.duration_since(at) >= FULL_SYNC_EVERY);
        if same_peer && !due {
            let _ = handle.update(cx, |view, _, _| view.arm(now));
            return;
        }
    }
    *LAST_FULL.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
    let status = computers::status();
    if !status.running {
        for handle in shields(cx) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        return;
    }
    let Some((side, screen)) = desired(&status, &hint) else {
        return;
    };
    // Si la ventana abierta ya es la que toca, sigue abierta (y armada).
    let mut keep = false;
    for handle in shields(cx) {
        let matches = handle
            .update(cx, |view, _, _| view.peer == hint.id && view.side == side && view.screen == screen)
            .unwrap_or(false);
        if matches && !keep {
            keep = true;
            let _ = handle.update(cx, |view, _, _| view.arm(now));
        } else {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
    if keep {
        return;
    }
    let rect = rect_borde(side, screen, DEPTH);
    let view = EdgeDropView::new(hint.id.clone(), side, screen, now);
    open_shield(cx, rect, view);
}

/// El sondeo periódico: refresca o desarma el escudo y lo cierra al vencer
/// la gracia, al pasar [`STALE`] sin señales o al apagarse compartir. La
/// pill la llama junto a los demás cierres de ventanas de efecto.
pub fn tick(cx: &mut App) {
    let now = Instant::now();
    let armed = arrastre().is_some();
    let serving = computers::serving();
    for handle in shields(cx) {
        let _ = handle.update(cx, |view, window, _| {
            if !serving {
                window.remove_window();
                return;
            }
            if armed {
                view.arm(now);
            } else {
                view.disarm(now);
            }
            if view.expired(now) {
                window.remove_window();
            }
        });
    }
}

/// El lado y la pantalla del escudo para este arrastre: el lado es el del
/// equipo destino en el documento de equipos (con el guardado de respaldo,
/// como ya viene en `PeerRow.side`) y la pantalla, la del puntero ahora. Sin
/// lado elegido, el borde de esa pantalla más cercano al puntero.
fn desired(status: &computers::Status, hint: &computers::DragHint) -> Option<(Side, Area)> {
    let screens = crate::cross_overlay::screens();
    let cursor = crate::platform::control::cursor_position().map(|(x, y)| (x as f32, y as f32));
    let screen = pantalla_en(&screens, cursor)?;
    let side = status
        .peers
        .iter()
        .find(|peer| peer.id == hint.id)
        .and_then(|peer| peer.side)
        .or_else(|| cursor.map(|at| lado_cercano(screen, at)))
        .unwrap_or(Side::Right);
    Some((side, screen))
}

/// La pantalla del puntero (con 2 px de margen, que está en su borde); sin
/// puntero sobre ninguna, la primera. Nada si no hay pantallas.
fn pantalla_en(screens: &[Area], cursor: Option<(f32, f32)>) -> Option<Area> {
    if let Some((x, y)) = cursor {
        if let Some(screen) = screens.iter().copied().find(|s| contiene(*s, x, y)) {
            return Some(screen);
        }
    }
    screens.first().copied()
}

/// Si el punto cae sobre la pantalla (con 2 px de margen).
fn contiene(screen: Area, x: f32, y: f32) -> bool {
    let margin = 2.0;
    x >= screen.x - margin && x <= screen.x + screen.w + margin && y >= screen.y - margin && y <= screen.y + screen.h + margin
}

/// El borde de la pantalla más cercano al punto.
fn lado_cercano(screen: Area, (x, y): (f32, f32)) -> Side {
    let distances = [
        (Side::Left, x - screen.x),
        (Side::Right, screen.x + screen.w - x),
        (Side::Top, y - screen.y),
        (Side::Bottom, screen.y + screen.h - y),
    ];
    distances
        .into_iter()
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(side, _)| side)
        .unwrap_or(Side::Right)
}

/// La franja del escudo: pegada al `side` de la pantalla, de `depth` px
/// hacia adentro por todo el lado (en puntos, el espacio de las pantallas).
fn rect_borde(side: Side, screen: Area, depth: f32) -> Area {
    match side {
        Side::Left => Area { x: screen.x, y: screen.y, w: depth.min(screen.w), h: screen.h },
        Side::Right => {
            let w = depth.min(screen.w);
            Area { x: screen.x + screen.w - w, y: screen.y, w, h: screen.h }
        }
        Side::Top => Area { x: screen.x, y: screen.y, w: screen.w, h: depth.min(screen.h) },
        Side::Bottom => {
            let h = depth.min(screen.h);
            Area { x: screen.x, y: screen.y + screen.h - h, w: screen.w, h }
        }
    }
}

/// Abre la ventana del escudo en `rect`: `PopUp` transparente, encima de las
/// demás y sin foco, como las de `cross_overlay.rs` — pero SIN
/// `click_through`: los clics (y el soltar) no la atraviesan mientras está
/// armada, o AppKit se los entrega a la ventana de abajo.
fn open_shield(cx: &mut App, rect: Area, view: EdgeDropView) -> Option<WindowHandle<EdgeDropView>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(rect.x), px(rect.y)),
            size(px(rect.w), px(rect.h)),
        ))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    };
    match cx.open_window_sync(options, |window, cx| {
        let target = crate::win::RECT {
            left: rect.x as i32,
            top: rect.y as i32,
            right: (rect.x + rect.w) as i32,
            bottom: (rect.y + rect.h) as i32,
        };
        crate::win::prepare_mirror(window, target);
        cx.new(|_| view)
    }) {
        Ok(handle) => Some(handle),
        Err(error) => {
            tracing::warn!(%error, "computadores: no se pudo abrir el escudo del borde");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Area = Area { x: 100.0, y: 50.0, w: 1000.0, h: 800.0 };

    #[test]
    fn la_franja_va_pegada_al_borde_por_todo_el_lado() {
        assert_eq!(rect_borde(Side::Left, SCREEN, 64.0), Area { x: 100.0, y: 50.0, w: 64.0, h: 800.0 });
        assert_eq!(rect_borde(Side::Right, SCREEN, 64.0), Area { x: 1036.0, y: 50.0, w: 64.0, h: 800.0 });
        assert_eq!(rect_borde(Side::Top, SCREEN, 64.0), Area { x: 100.0, y: 50.0, w: 1000.0, h: 64.0 });
        assert_eq!(rect_borde(Side::Bottom, SCREEN, 64.0), Area { x: 100.0, y: 786.0, w: 1000.0, h: 64.0 });
        // Más ancha que la pantalla: no se sale de ella.
        let tiny = Area { x: 0.0, y: 0.0, w: 40.0, h: 30.0 };
        assert_eq!(rect_borde(Side::Right, tiny, 64.0).w, 40.0);
    }

    #[test]
    fn la_pantalla_es_la_del_puntero_y_el_lado_el_borde_cercano() {
        let screens = [SCREEN, Area { x: -1000.0, y: 50.0, w: 1000.0, h: 800.0 }];
        // Puntero en la segunda pantalla, junto a su borde derecho.
        assert_eq!(pantalla_en(&screens, Some((-5.0, 400.0))).map(|s| s.x), Some(-1000.0));
        assert_eq!(lado_cercano(screens[1], (-5.0, 400.0)), Side::Right);
        assert_eq!(lado_cercano(SCREEN, (101.0, 400.0)), Side::Left);
        assert_eq!(lado_cercano(SCREEN, (600.0, 51.0)), Side::Top);
        assert_eq!(lado_cercano(SCREEN, (600.0, 849.0)), Side::Bottom);
        // Sin puntero sobre ninguna: la primera pantalla.
        assert_eq!(pantalla_en(&screens, Some((5000.0, 5000.0))), Some(SCREEN));
        assert_eq!(pantalla_en(&screens, None), Some(SCREEN));
        assert_eq!(pantalla_en(&[], Some((0.0, 0.0))), None);
    }

    #[test]
    fn la_ventana_se_cierra_tras_la_gracia_o_sin_senales() {
        let now = Instant::now();
        let mut view = EdgeDropView::new("pc".into(), Side::Right, SCREEN, now);
        // Recién abierta y con señales: no vence hasta los 10 s sin ellas.
        assert!(!view.expired(now));
        assert!(!view.expired(now + STALE - Duration::from_millis(1)));
        assert!(view.expired(now + STALE));
        // Desarmada: la gracia para que el drop se entregue.
        view.arm(now);
        view.disarm(now);
        assert!(!view.expired(now + GRACE - Duration::from_millis(1)));
        assert!(view.expired(now + GRACE));
        // Si se arma de nuevo dentro de la gracia, el cierre se cancela.
        view.arm(now);
        assert!(!view.expired(now + GRACE + Duration::from_secs(1)));
        // Y un segundo desarme no alarga la gracia ya corriendo.
        view.disarm(now);
        let first_close = view.close_at;
        view.disarm(now + Duration::from_millis(100));
        assert_eq!(view.close_at, first_close);
    }
}
