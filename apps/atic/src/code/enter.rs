//! Entradas de Atic Code en Expressive: un elemento sube (o se desliza) y se funde con el
//! resorte espacial de M3, con un retardo para escalonar listas. Es el `m3-rise`, `m3-row-in`,
//! `m3-part-in` y `m3-panel` de la referencia (`motion.css`); gpui-m3 solo trae las entradas de sus
//! propios componentes, así que lo demás se hace aquí con `motion::entrance` y `motion::replay`.
//!
//! GPUI no escala un elemento, así que se aproxima con desplazamiento y opacidad. El estado de
//! la entrada vive solo mientras el elemento se dibuja: al volver a mostrarse, entra de nuevo
//! (salvo con `since`, que la ata a la hora de un evento).
//! Con movimiento reducido no anima (lo resuelve `motion`).

use gpui::{App, ElementId, Styled, Window, px};
use gpui_m3::Spring;
use gpui_m3::motion::{entrance, entrance_since, replay};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Enter {
    id: ElementId,
    delay: f32,
    dx: f32,
    dy: f32,
    spring: Spring,
    /// Con una generación, entra cada vez que cambia (no al montarse): el cambio de conversación.
    generation: Option<u64>,
    /// Con una hora, entra desde ella (cuando llegó la parte), no desde que se dibujó.
    since: Option<Instant>,
}

impl Enter {
    /// `id` debe ser único dentro de la vista; uno nuevo hace entrar de nuevo al elemento.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), delay: 0., dx: 0., dy: 12., spring: Spring::SPATIAL, generation: None, since: None }
    }

    /// Segundos de espera antes de empezar.
    pub fn delay(mut self, delay: f32) -> Self {
        self.delay = delay;
        self
    }

    /// De cuántos píxeles viene (`dx` positivo: desde la derecha; `dy` positivo: desde abajo).
    pub fn from(mut self, dx: f32, dy: f32) -> Self {
        self.dx = dx;
        self.dy = dy;
        self
    }

    pub fn spring(mut self, spring: Spring) -> Self {
        self.spring = spring;
        self
    }

    /// Entra cada vez que `generation` cambia, en vez de al aparecer.
    pub fn on_change(mut self, generation: u64) -> Self {
        self.generation = Some(generation);
        self
    }

    /// Entra desde `at` (la llegada de un mensaje): volver a dibujar el elemento, como una fila
    /// de una lista virtual que vuelve a la vista, no repite la entrada, y ya terminada no pide
    /// cuadros (`motion::entrance_since`).
    pub fn since(mut self, at: Instant) -> Self {
        self.since = Some(at);
        self
    }

    /// Avance de la entrada, de 0 a 1 (con el rebote del resorte); exactamente 1 al terminar.
    fn progress(self, window: &mut Window, cx: &mut App) -> f32 {
        if let Some(at) = self.since {
            return entrance_since(at, self.spring, self.delay, window, cx);
        }
        match self.generation {
            None => entrance(self.id, self.spring, self.delay, window, cx),
            Some(generation) => {
                let duration = self.spring.settle_time().as_secs_f32() + self.delay;
                match replay(self.id, generation, duration, window, cx) {
                    Some(t) => self.spring.step((t - self.delay).max(0.)),
                    None => 1.,
                }
            }
        }
    }

    /// Aplica la entrada al elemento. Si ya terminó lo devuelve intacto.
    pub fn apply<E: Styled>(self, el: E, window: &mut Window, cx: &mut App) -> E {
        let (dx, dy) = (self.dx, self.dy);
        let p = self.progress(window, cx);
        if p == 1. {
            return el;
        }
        el.relative().left(px((1. - p) * dx)).top(px((1. - p) * dy)).opacity(p.clamp(0., 1.))
    }
}

/// Retardo de la fila `index` de una lista: `step` segundos entre filas, con un tope de
/// `max` filas para que una lista larga no tarde en terminar de entrar.
pub fn stagger(index: usize, step: f32, max: usize) -> f32 {
    index.min(max) as f32 * step
}

// --- Fondo del inicio -----------------------------------------------------------
///
/// Las formas decorativas del inicio (`Shape::breathe`/`spin`/`drift` con
/// `ambient(true)`) piden un cuadro nuevo a cada temporizador mientras se ven:
/// en reposo eso es redibujar la ventana entera ~30 veces por segundo sin que
/// nadie mire. Así que el inicio solo respira un rato tras interactuar con él
/// (`HERO_AMBIENT`) y quieto del todo en segundo plano o con movimiento
/// reducido. La pose se congela donde estaba (el reloj ambiental retoma sin
/// saltar) y la composición no cambia: solo deja de moverse.
///
/// `hero_should_animate` decide CUÁNDO animar sin tocar GPUI (pura y con
/// pruebas); `view.rs` (`hero`) la alimenta con la última interacción y le pasa
/// el resultado a `Shape::ambient`.

/// Tras este tiempo sin interactuar, el fondo del inicio se queda quieto.
pub const HERO_AMBIENT: Duration = Duration::from_secs(10);
/// Mientras respira, basta un cuadro cada ~66 ms: ~15 por segundo (lento y sutil).
pub const HERO_FRAME_INTERVAL: Duration = Duration::from_millis(66);

/// Si el fondo del inicio anima ahora, con cada cuántos ms pide el próximo
/// cuadro; `None` si se queda quieto (y no pide ninguno). Pura: sin ventana.
pub fn hero_should_animate(
    now: Instant,
    last_input: Instant,
    window_active: bool,
    reduced: bool,
) -> Option<Duration> {
    if reduced || !window_active {
        return None;
    }
    if now.saturating_duration_since(last_input) < HERO_AMBIENT {
        Some(HERO_FRAME_INTERVAL)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_escalonado_tiene_tope() {
        assert_eq!(stagger(0, 0.03, 6), 0.);
        assert!((stagger(2, 0.03, 6) - 0.06).abs() < 1e-6);
        assert!((stagger(40, 0.03, 6) - 0.18).abs() < 1e-6);
    }

    #[test]
    fn el_fondo_respira_al_interactuar() {
        let now = Instant::now();
        assert_eq!(hero_should_animate(now, now, true, false), Some(HERO_FRAME_INTERVAL));
    }

    #[test]
    fn el_fondo_sigue_un_rato_tras_interactuar() {
        let now = Instant::now();
        let almost = now - HERO_AMBIENT + Duration::from_secs(1);
        assert!(hero_should_animate(now, almost, true, false).is_some());
    }

    #[test]
    fn el_fondo_se_queda_quieto_en_reposo() {
        let now = Instant::now();
        assert_eq!(hero_should_animate(now, now - HERO_AMBIENT, true, false), None);
        assert_eq!(hero_should_animate(now, now - HERO_AMBIENT - Duration::from_secs(60), true, false), None);
    }

    #[test]
    fn el_fondo_no_gasta_en_segundo_plano_ni_con_movimiento_reducido() {
        let now = Instant::now();
        assert_eq!(hero_should_animate(now, now, false, false), None);
        assert_eq!(hero_should_animate(now, now, true, true), None);
        assert_eq!(hero_should_animate(now, now, false, true), None);
    }

    #[test]
    fn una_hora_futura_no_reanima_el_fondo() {
        let now = Instant::now();
        assert!(hero_should_animate(now, now + Duration::from_secs(5), true, false).is_some());
    }

    #[test]
    fn el_cursor_quieto_no_mantiene_vivo_el_fondo() {
        // `hero` ya no suma `hovered`: pasar por las formas reinicia `last_input` y, 10 s
        // después, aunque el cursor siga encima, el inicio no pide más cuadros.
        let now = Instant::now();
        let entered = now - HERO_AMBIENT - Duration::from_millis(1);
        assert_eq!(hero_should_animate(now, entered, true, false), None);
    }

    #[test]
    fn el_fondo_animado_no_pasa_de_15_cuadros() {
        assert!(HERO_FRAME_INTERVAL.as_millis() >= 66, "a 15 cuadros por segundo o menos");
    }
}
