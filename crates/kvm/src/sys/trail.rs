//! Por dónde va el cursor que mueve el otro equipo, aunque el sistema venga atrasado.
//!
//! Cada movimiento es relativo: se lee dónde está el cursor y se le suma. Pero lo
//! inyectado no se aplica en el acto, y con el equipo cargado (o con varios movimientos
//! que llegan juntos por la red) la lectura todavía da una posición anterior: se perdía
//! ese avance y el mouse se sentía lento. Aquí se recuerda adónde se mandó: si la lectura
//! es uno de esos puntos, viene atrasada y vale el último; si es otro, algo más movió el
//! cursor (quien usa el equipo, o una app) y vale la lectura.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Cuánto se le cree a lo mandado sin verlo aplicado. Corto: una app que devuelve el
/// cursor a su lugar (un juego) se confunde con un atraso mientras dura.
const PENDING: Duration = Duration::from_millis(250);
/// El sistema puede redondear la posición.
const SAME_PX: f64 = 1.0;

#[derive(Default)]
pub struct Trail {
    points: VecDeque<((f64, f64), Instant)>,
}

impl Trail {
    /// Dónde va el cursor, si el sistema dice que está en `real`.
    pub fn resolve(&mut self, real: (f64, f64), now: Instant) -> (f64, f64) {
        while self.points.front().is_some_and(|(_, at)| now.duration_since(*at) > PENDING) {
            self.points.pop_front();
        }
        let seen = self.points.iter().rposition(|((x, y), _)| (x - real.0).abs() <= SAME_PX && (y - real.1).abs() <= SAME_PX);
        match (seen, self.points.back().copied()) {
            (Some(ix), Some((last, _))) => {
                // Lo anterior a lo ya aplicado no vuelve a leerse.
                self.points.drain(..ix);
                last
            }
            _ => {
                self.points.clear();
                real
            }
        }
    }

    /// Se lo manda de `from` a `to`.
    pub fn sent(&mut self, from: (f64, f64), to: (f64, f64), now: Instant) {
        if self.points.is_empty() {
            self.points.push_back((from, now));
        }
        self.points.push_back((to, now));
    }
}

// Todo lo inyectado sale del hilo que atiende al otro equipo, pero ese puede cambiar
// entre mensajes (tokio): uno para todo el proceso. En los tests, uno por hilo.
#[cfg(not(test))]
static TRAIL: std::sync::Mutex<Trail> = std::sync::Mutex::new(Trail { points: VecDeque::new() });
#[cfg(test)]
std::thread_local! {
    static TRAIL: std::cell::RefCell<Trail> = std::cell::RefCell::default();
}

fn with<R>(f: impl FnOnce(&mut Trail) -> R) -> R {
    #[cfg(not(test))]
    let out = f(&mut TRAIL.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    let out = TRAIL.with(|t| f(&mut t.borrow_mut()));
    out
}

/// Dónde está el cursor contando lo que se mandó y el sistema todavía no aplica.
pub fn aim() -> (f64, f64) {
    let real = super::cursor();
    with(|t| t.resolve(real, Instant::now()))
}

/// [`super::move_to`], recordando adónde se mandó.
pub fn aim_to(x: f64, y: f64, dx: f64, dy: f64) {
    let from = aim();
    with(|t| t.sent(from, (x, y), Instant::now()));
    super::move_to(x, y, dx, dy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn con_el_sistema_atrasado_no_se_pierde_avance() {
        let (mut trail, now) = (Trail::default(), Instant::now());
        // Diez movimientos de 10 px y el sistema sigue diciendo el punto de partida.
        for _ in 0..10 {
            let at = trail.resolve((100.0, 50.0), now);
            trail.sent(at, (at.0 + 10.0, at.1), now);
        }
        assert_eq!(trail.resolve((100.0, 50.0), now), (200.0, 50.0));
        // Va aplicando de a poco, y al final quedan iguales.
        assert_eq!(trail.resolve((150.4, 50.0), now), (200.0, 50.0));
        assert_eq!(trail.resolve((200.0, 50.0), now), (200.0, 50.0));
    }

    #[test]
    fn si_otro_mueve_el_cursor_vale_donde_esta() {
        let (mut trail, now) = (Trail::default(), Instant::now());
        trail.sent((100.0, 50.0), (110.0, 50.0), now);
        assert_eq!(trail.resolve((400.0, 300.0), now), (400.0, 300.0));
        // Y lo anterior se olvida.
        assert_eq!(trail.resolve((100.0, 50.0), now), (100.0, 50.0));
    }

    #[test]
    fn lo_que_nunca_se_aplico_caduca() {
        let (mut trail, now) = (Trail::default(), Instant::now());
        trail.sent((100.0, 50.0), (110.0, 50.0), now);
        assert_eq!(trail.resolve((100.0, 50.0), now + PENDING * 2), (100.0, 50.0));
    }
}
