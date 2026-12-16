//! El contador de usuarios: solo suma quien dijo que sí.
//!
//! Atic no tiene servidor ni telemetría. Para saber cuánta gente la usa, pregunta una
//! vez (una fila del vistazo del notch, `tray.rs`) si quiere sumarse. Con el sí, baja una
//! vez al día un archivo mínimo del release `contador` de GitHub: la cuenta de descargas
//! de ese archivo es la cuenta de usuarios. No se manda ningún dato ni identificador;
//! GitHub ve lo mismo que al buscar actualizaciones. Sin respuesta o con un no, nada.
//!
//! También está, apagado, en el último paso de la bienvenida (`onboarding.rs`): verlo ahí
//! cuenta como la primera pregunta. Se cambia en Ajustes → Acerca de. Los números se leen con `scripts/uso.sh`. Las
//! compilaciones de desarrollo preguntan, pero no suman. `PILL_HEADCOUNT=1` muestra la
//! pregunta al arrancar, para revisarla.

use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const BASE: &str = "https://github.com/chrx3/atic/releases/download/contador";
const PLATFORM: &str = if cfg!(windows) { "windows" } else { "mac" };
const DAY: i64 = 24 * 3600;
/// Lo que se espera desde la primera vez antes de preguntar: que alcance a conocerla.
const FIRST_WAIT: i64 = DAY;
/// Si nadie contesta, se vuelve a preguntar; a la tercera se toma como un no.
const ASK_AGAIN: i64 = 14 * DAY;
const MAX_ASKS: u32 = 3;
const EVERY: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Sin contestar: `None`, y no se cuenta.
    answer: Option<bool>,
    asks: u32,
    /// No preguntar antes de esto (segundos desde 1970).
    next_at: i64,
    /// Ya sumó como usuario nuevo: apagarlo y volver a prenderlo no lo repite.
    joined: bool,
    /// El último día (UTC) que sumó.
    last_day: i64,
}

impl State {
    /// Si toca preguntar; deja agendada la próxima por si no se contesta.
    fn ask(&mut self, now: i64) -> (bool, bool) {
        if self.answer.is_some() || self.asks >= MAX_ASKS {
            return (false, false);
        }
        if self.next_at == 0 {
            self.next_at = now + FIRST_WAIT;
            return (false, true);
        }
        if now < self.next_at {
            return (false, false);
        }
        self.asks += 1;
        self.next_at = now + ASK_AGAIN;
        (true, true)
    }

    /// Lo vio en la bienvenida y no lo prendió: vale como una pregunta sin contestar.
    fn shown(&mut self, now: i64) -> bool {
        if self.answer.is_some() || self.asks > 0 {
            return false;
        }
        self.asks = 1;
        self.next_at = now + ASK_AGAIN;
        true
    }

    /// Los archivos que toca bajar ahora.
    fn pending(&self, now: i64) -> Vec<&'static str> {
        if self.answer != Some(true) {
            return Vec::new();
        }
        let mut files = Vec::new();
        if !self.joined {
            files.push("primera");
        }
        if self.last_day != now / DAY {
            files.push("dia");
        }
        files
    }

    fn counted(&mut self, file: &str, now: i64) {
        match file {
            "primera" => self.joined = true,
            _ => self.last_day = now / DAY,
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn edit<T>(change: impl FnOnce(&mut State) -> (T, bool)) -> Option<T> {
    let path = crate::paths::file("headcount.json")?;
    let mut slot = STATE.lock().ok()?;
    let state = slot.get_or_insert_with(|| std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default());
    let (out, changed) = change(state);
    if changed {
        if let Err(error) = serde_json::to_vec(state).map_err(|e| e.to_string()).and_then(|body| std::fs::write(&path, body).map_err(|e| e.to_string())) {
            tracing::warn!(%error, "contador: no se pudo guardar la respuesta");
        }
    }
    Some(out)
}

pub fn take_due(now: i64) -> bool {
    if std::env::var_os("PILL_HEADCOUNT").is_some() {
        static SHOWN: std::sync::Once = std::sync::Once::new();
        let mut first = false;
        SHOWN.call_once(|| first = true);
        return first;
    }
    edit(|state| state.ask(now)).unwrap_or(false)
}

/// Terminó la bienvenida con el interruptor a la vista.
pub fn shown() {
    edit(|state| ((), state.shown(crate::agents::now_secs())));
}

/// Si se está contando a esta persona.
pub fn on() -> bool {
    edit(|state| (state.answer == Some(true), false)).unwrap_or(false)
}

/// La respuesta, del aviso o de Ajustes. Con el sí, suma al tiro.
pub fn answer(yes: bool) {
    edit(|state| {
        state.answer = Some(yes);
        ((), true)
    });
    if yes {
        let _ = std::thread::Builder::new().name("contador".into()).spawn(count_now);
    }
}

/// Revisa cada hora si ya toca sumar el día, en un hilo propio.
pub fn spawn() {
    let started = std::thread::Builder::new().name("contador-diario".into()).spawn(|| loop {
        count_now();
        std::thread::sleep(EVERY);
    });
    if let Err(error) = started {
        tracing::warn!(%error, "no arrancó el contador de usuarios");
    }
}

fn count_now() {
    /// De a uno: la respuesta y la revisión de cada hora no suman dos veces.
    static TURN: Mutex<()> = Mutex::new(());
    // Solo lo publicado: las compilaciones de desarrollo inflarían la cuenta.
    if cfg!(debug_assertions) || crate::dev::on() || !crate::updater::supported() {
        return;
    }
    let Ok(_turn) = TURN.lock() else { return };
    let now = crate::agents::now_secs();
    for file in edit(|state| (state.pending(now), false)).unwrap_or_default() {
        match crate::updater::touch(&format!("{BASE}/{file}-{PLATFORM}.txt")) {
            Ok(()) => {
                edit(|state| {
                    state.counted(file, now);
                    ((), true)
                });
            }
            Err(error) => tracing::info!(%error, file, "contador: no se pudo sumar, se intenta en una hora"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sin_un_si_no_se_cuenta_nunca() {
        let mut state = State::default();
        let now = 20_000 * DAY;
        assert!(state.pending(now).is_empty(), "sin contestar no suma");
        state.answer = Some(false);
        assert!(state.pending(now).is_empty());
        assert_eq!(state.ask(now + 100 * DAY), (false, false), "con un no, no se insiste");
    }

    #[test]
    fn con_el_si_suma_una_vez_al_dia_y_una_vez_como_nuevo() {
        let mut state = State { answer: Some(true), ..Default::default() };
        let now = 20_000 * DAY;
        assert_eq!(state.pending(now), ["primera", "dia"]);
        state.counted("primera", now);
        state.counted("dia", now);
        assert!(state.pending(now + DAY - 1).is_empty());
        assert_eq!(state.pending(now + DAY), ["dia"]);
        // Apagarlo y volver a prenderlo el mismo día no suma de nuevo.
        state.answer = Some(false);
        state.answer = Some(true);
        assert!(state.pending(now).is_empty());
    }

    #[test]
    fn verlo_en_la_bienvenida_vale_como_la_primera_pregunta() {
        let now = 20_000 * DAY;
        let mut state = State::default();
        assert!(state.shown(now));
        assert!(state.pending(now).is_empty(), "verlo no es un sí");
        assert_eq!(state.ask(now + FIRST_WAIT), (false, false), "no se repite al día siguiente");
        assert_eq!(state.ask(now + ASK_AGAIN), (true, true));
        assert!(!state.shown(now + ASK_AGAIN), "repetir la bienvenida no corre el plazo");
        let mut yes = State { answer: Some(true), ..Default::default() };
        assert!(!yes.shown(now));
    }

    #[test]
    fn pregunta_al_dia_siguiente_y_a_lo_mas_tres_veces() {
        let mut state = State::default();
        let mut now = 20_000 * DAY;
        assert_eq!(state.ask(now), (false, true));
        assert_eq!(state.ask(now + DAY - 1), (false, false));
        now += DAY;
        for _ in 0..MAX_ASKS {
            assert!(state.ask(now).0);
            assert!(!state.ask(now + 60).0);
            now += ASK_AGAIN;
        }
        assert!(!state.ask(now + 1_000 * DAY).0);
    }
}
