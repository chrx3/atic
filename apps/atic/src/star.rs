//! «Dale una estrella a Atic»: cuándo se pide, para que se note sin cansar.
//!
//! Sale como una fila del vistazo del notch (`tray.rs`), como la actualización. La
//! primera vez, después de usar Atic `MIN_DAYS` días distintos; si se deja para
//! «Luego» (o nadie la toca), vuelve cada vez más espaciada (`WAITS`), hasta `MAX_ASKS`
//! veces. Con la estrella dada o la ×, no vuelve. Se guarda en `star.json`; nada sale
//! del equipo.
//!
//! Para volver a pedirla en una versión nueva, sube `ROUND` en uno: parte otra ronda
//! para todos, menos para quien ya tocó el botón de la estrella.
//!
//! `PILL_STAR=1` la muestra al arrancar, sin anotar nada, para revisarla.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const REPO: &str = "https://github.com/chrx3/atic";
const DAY: i64 = 24 * 3600;
/// Días distintos con Atic abierta antes de pedirla.
const MIN_DAYS: u32 = 5;
/// Cuántas veces se pide en cada ronda.
const MAX_ASKS: u32 = 4;
/// Cuántos días pasan hasta volver a pedirla; la última espera se repite.
const WAITS: [i64; 3] = [14, 30, 60];
/// La ronda de esta versión. Subirla en uno vuelve a activar el aviso.
const ROUND: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Días distintos en que se abrió Atic, y el último que se contó.
    days: u32,
    last_day: i64,
    asked: u32,
    /// No antes de esto (segundos desde 1970).
    next_at: i64,
    /// Ya dio la estrella o la cerró con la ×: no se pide más en esta ronda.
    done: bool,
    /// Tocó el botón de la estrella: no se pide más, ni en otra ronda.
    starred: bool,
    /// La última ronda que se empezó.
    round: u32,
}

impl State {
    /// Con una versión que trae otra ronda, se vuelve a pedir desde cero; los días de
    /// uso se conservan. `true` si cambió.
    fn start_round(&mut self, round: u32) -> bool {
        if self.round >= round {
            return false;
        }
        self.round = round;
        self.asked = 0;
        self.next_at = 0;
        self.done = self.starred;
        true
    }

    /// Cuenta el día de hoy. `true` si cambió.
    fn count_day(&mut self, now: i64) -> bool {
        let today = now / DAY;
        if self.done || today == self.last_day {
            return false;
        }
        self.last_day = today;
        self.days = self.days.saturating_add(1);
        true
    }

    fn due(&self, now: i64) -> bool {
        !self.done && self.asked < MAX_ASKS && self.days >= MIN_DAYS && now >= self.next_at
    }

    /// Se mostró: la próxima queda agendada, la contesten o no.
    fn asked_now(&mut self, now: i64) {
        let wait = WAITS[(self.asked as usize).min(WAITS.len() - 1)];
        self.asked = self.asked.saturating_add(1);
        self.next_at = now + wait * DAY;
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn edit<T>(change: impl FnOnce(&mut State) -> (T, bool)) -> Option<T> {
    let path = crate::paths::file("star.json")?;
    let mut slot = STATE.lock().ok()?;
    let state = slot.get_or_insert_with(|| std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default());
    let (out, changed) = change(state);
    if changed {
        if let Ok(body) = serde_json::to_vec(state) {
            if let Err(error) = std::fs::write(&path, body) {
                tracing::warn!(%error, "estrella: no se pudo guardar cuándo volver a pedirla");
            }
        }
    }
    Some(out)
}

fn forced() -> bool {
    std::env::var_os("PILL_STAR").is_some()
}

/// Si toca pedirla ahora. Al decir que sí, deja agendada la próxima.
pub fn take_due(now: i64) -> bool {
    if forced() {
        static SHOWN: std::sync::Once = std::sync::Once::new();
        let mut first = false;
        SHOWN.call_once(|| first = true);
        return first;
    }
    edit(|state| {
        let started = state.start_round(ROUND);
        let counted = state.count_day(now);
        let due = state.due(now);
        if due {
            state.asked_now(now);
        }
        (due, started || counted || due)
    })
    .unwrap_or(false)
}

/// La estrella (`starred`) o la ×: no se pide más en esta ronda.
pub fn done(starred: bool) {
    if !forced() {
        edit(|state| {
            state.done = true;
            state.starred |= starred;
            ((), true)
        });
    }
}

pub fn open(cx: &mut gpui::App) {
    cx.open_url(REPO);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn se_pide_tras_varios_dias_de_uso_y_despues_se_espacia() {
        let mut state = State::default();
        let start = 1_000 * DAY;
        for day in 0..MIN_DAYS as i64 {
            assert!(!state.due(start + day * DAY), "todavía no se usó lo suficiente");
            assert!(state.count_day(start + day * DAY));
            assert!(!state.count_day(start + day * DAY + 60), "el mismo día cuenta una vez");
        }
        let mut now = start + MIN_DAYS as i64 * DAY;
        for wait in [14, 30, 60, 60] {
            assert!(state.due(now));
            state.asked_now(now);
            assert!(!state.due(now + wait * DAY - 1));
            now += wait * DAY;
        }
        assert!(!state.due(now + 1_000 * DAY), "a la cuarta no se insiste más");
    }

    #[test]
    fn otra_ronda_la_vuelve_a_pedir_menos_a_quien_ya_la_dio() {
        let now = 1_000 * DAY;
        let used_up = State { days: MIN_DAYS, asked: MAX_ASKS, next_at: now + 60 * DAY, round: 1, ..Default::default() };
        let closed = State { days: MIN_DAYS, asked: 1, done: true, round: 1, ..Default::default() };
        for mut state in [used_up, closed.clone()] {
            assert!(!state.start_round(1), "la misma ronda no parte de nuevo");
            assert!(!state.due(now));
            assert!(state.start_round(2));
            assert!(state.due(now));
        }
        let mut starred = State { starred: true, ..closed };
        assert!(starred.start_round(2));
        assert!(!starred.due(now));
    }
}
