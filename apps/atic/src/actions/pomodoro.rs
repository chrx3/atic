//! Acciones de Pomodoro (dominio `pomodoro`): ver el temporizador y
//! empezarlo, pausarlo o pararlo (fase F2b de `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! El estado es el mismo de la pill: `Pomodoro` es un mango compartido
//! (`Arc<Mutex<…>>` adentro) y al arrancar se registra un clon en un
//! `OnceLock`, como el reproductor y el hilo de Sistema. Así lo que hace una
//! acción se ve en el panel, el vistazo y el reloj del tab en el próximo
//! sondeo de la pill (que ya corre solo cada tanto y avisa al terminar).
//! Nada de esto toca GPUI: corre en el hilo de la conexión del hub.

use std::sync::OnceLock;
use std::time::Instant;

use serde_json::{json, Value};

use super::{Action, Requester, Risk};
use crate::pomodoro::{Pomodoro, Snapshot, MINUTES};

static POMODORO: OnceLock<Pomodoro> = OnceLock::new();

/// Guarda el Pomodoro de la pill para las acciones de Pomodoro.
pub(super) fn install(pomodoro: Pomodoro) {
    let _ = POMODORO.set(pomodoro);
}

fn handle() -> Result<&'static Pomodoro, String> {
    POMODORO
        .get()
        .ok_or_else(|| "Pomodoro todavía no está disponible: la pill no lo registró al arrancar.".to_string())
}

/// Disponible solo si la pill ya registró su Pomodoro (lo hace al arrancar).
fn disponible() -> Result<(), String> {
    handle().map(|_| ())
}

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "pomodoro.status",
            title: "Estado del Pomodoro",
            description: "Dice cómo va el temporizador de enfoque ahora: el modo («mode»: focus, short o long), si está corriendo o en pausa («running»), si ya empezó («started»), cuánto queda («remaining_secs»), el avance de la ronda (0 a 1), la ronda y cada cuántas toca la pausa larga («round»/«rounds»), lo enfocado hoy (enfoques y segundos) y los ajustes guardados (focus_min, short_min, long_min, auto_start, sound). «remaining_secs» puede no coincidir con el ajuste de su modo si la ronda se empezó con pomodoro.start y «minutes»: en ese caso manda lo pedido para esa ronda. Úsala antes de empezar, pausar o parar, y para saber cuánto queda sin abrir el panel del Pomodoro. No cambia nada.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: disponible,
            run: status,
        },
        Action {
            id: "pomodoro.start",
            title: "Empezar el Pomodoro",
            description: "Empieza el Pomodoro en su modo actual y lo deja corriendo; si estaba en pausa a medias, sigue desde ahí. Pedirla dos veces no lo pausa: si ya está corriendo, queda corriendo. «minutes» es opcional (1 a 120): con él arranca de cero una ronda de esos minutos solo para esta vez, sin cambiar los ajustes guardados (al terminar o al parar, se olvida y vuelve el largo del modo). La ronda que corre se ve en el panel y en el reloj del tab de la pill. Úsala para poner a correr un enfoque de 25 minutos, o uno de 10 para probar o para una tarea corta. Devuelve el estado ya corriendo.",
            input: json!({
                "type": "object",
                "properties": {
                    "minutes": { "type": "integer", "minimum": 1, "maximum": 120, "description": "Duración de esta ronda en minutos, solo esta vez (1 a 120; sin él, sigue o empieza con el ajuste del modo)" },
                },
            }),
            risk: Risk::Act,
            available: disponible,
            run: start,
        },
        Action {
            id: "pomodoro.pause",
            title: "Pausar el Pomodoro",
            description: "Pausa el Pomodoro si está corriendo y guarda lo que quedaba; si ya está en pausa, no hace nada. La pausa se ve en el panel y el reloj del tab queda atenuado. Úsala para frenar el enfoque sin perder el avance: se sigue con pomodoro.start. Devuelve el estado ya en pausa.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Act,
            available: disponible,
            run: pause,
        },
        Action {
            id: "pomodoro.stop",
            title: "Parar el Pomodoro",
            description: "Para el Pomodoro: la ronda vuelve al principio de su modo, en pausa, con el largo de los ajustes (lo pedido una vez con pomodoro.start y «minutes» se olvida). No suma lo enfocado hoy ni pasa al modo siguiente: para eso está el panel de la pill. Úsala para cancelar la ronda en curso y dejar el temporizador listo para empezar de cero. Devuelve el estado ya parado.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Act,
            available: disponible,
            run: stop,
        },
    ]
}

fn status(_: Value, _: &Requester) -> Result<Value, String> {
    Ok(status_json(&handle()?.snapshot(Instant::now())))
}

fn start(input: Value, _: &Requester) -> Result<Value, String> {
    let pomodoro = handle()?;
    let now = Instant::now();
    match minutes_de(&input)? {
        Some(minutes) => pomodoro.start_minutes(now, minutes),
        None => pomodoro.start(now),
    }
    Ok(status_json(&pomodoro.snapshot(now)))
}

fn pause(_: Value, _: &Requester) -> Result<Value, String> {
    let pomodoro = handle()?;
    let now = Instant::now();
    pomodoro.pause(now);
    Ok(status_json(&pomodoro.snapshot(now)))
}

fn stop(_: Value, _: &Requester) -> Result<Value, String> {
    let pomodoro = handle()?;
    pomodoro.stop();
    Ok(status_json(&pomodoro.snapshot(Instant::now())))
}

/// El estado para las cuatro acciones. Puro a propósito, para probarlo sin
/// la pill de verdad.
fn status_json(s: &Snapshot) -> Value {
    let settings = &s.settings;
    json!({
        "mode": s.mode.key(),
        "running": s.running,
        "started": s.started,
        "remaining_secs": s.remaining.as_secs(),
        "progress": s.progress,
        "round": s.round,
        "rounds": s.rounds,
        "today_done": s.today_done,
        "today_secs": s.today_secs,
        "settings": {
            "focus_min": settings.focus_min,
            "short_min": settings.short_min,
            "long_min": settings.long_min,
            "rounds": settings.rounds,
            "auto_start": settings.auto_start,
            "sound": settings.sound,
        },
    })
}

/// «minutes» si viene (1 a 120, los topes de los ajustes del Pomodoro); si no
/// viene, `None`. Puro a propósito.
fn minutes_de(input: &Value) -> Result<Option<u32>, String> {
    let Some(raw) = input.get("minutes") else {
        return Ok(None);
    };
    let Some(minutes) = raw.as_i64() else {
        return Err(format!("«minutes» debe ser un número entero entre {} y {}.", MINUTES.0, MINUTES.1));
    };
    if !(i64::from(MINUTES.0)..=i64::from(MINUTES.1)).contains(&minutes) {
        return Err(format!("«minutes» debe estar entre {} y {} (llegó {minutes}).", MINUTES.0, MINUTES.1));
    }
    Ok(Some(minutes as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pomodoro::{Mode, Settings};

    fn snapshot() -> Snapshot {
        Snapshot {
            mode: Mode::Focus,
            running: true,
            started: true,
            remaining: std::time::Duration::from_secs(24 * 60 + 13),
            progress: 0.03,
            round: 2,
            rounds: 4,
            today_done: 3,
            today_secs: 75 * 60,
            settings: Settings::default(),
        }
    }

    #[test]
    fn las_cuatro_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("pomodoro.status", Risk::Read),
                ("pomodoro.start", Risk::Act),
                ("pomodoro.pause", Risk::Act),
                ("pomodoro.stop", Risk::Act),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
    }

    #[test]
    fn el_estado_sale_completo_y_con_sus_topes() {
        let value = status_json(&snapshot());
        assert_eq!(value["mode"], json!("focus"));
        assert_eq!(value["running"], json!(true));
        assert_eq!(value["started"], json!(true));
        assert_eq!(value["remaining_secs"], json!(24 * 60 + 13));
        assert_eq!(value["progress"], json!(0.03_f32));
        assert_eq!(value["round"], json!(2));
        assert_eq!(value["rounds"], json!(4));
        assert_eq!(value["today_done"], json!(3));
        assert_eq!(value["today_secs"], json!(75 * 60));
        assert_eq!(value["settings"]["focus_min"], json!(25));
        assert_eq!(value["settings"]["short_min"], json!(5));
        assert_eq!(value["settings"]["long_min"], json!(15));
        assert_eq!(value["settings"]["auto_start"], json!(false));
        assert_eq!(value["settings"]["sound"], json!(true));
        assert_eq!(Mode::Short.key(), "short");
        assert_eq!(Mode::Long.key(), "long");
    }

    #[test]
    fn los_minutes_son_opcionales_y_con_rango() {
        assert_eq!(minutes_de(&json!({})).unwrap(), None);
        assert_eq!(minutes_de(&json!({ "minutes": 1 })).unwrap(), Some(1));
        assert_eq!(minutes_de(&json!({ "minutes": 120 })).unwrap(), Some(120));
        assert!(minutes_de(&json!({ "minutes": 0 })).is_err());
        assert!(minutes_de(&json!({ "minutes": 121 })).is_err());
        assert!(minutes_de(&json!({ "minutes": -5 })).is_err());
        assert!(minutes_de(&json!({ "minutes": "10" })).is_err());
        assert!(minutes_de(&json!({ "minutes": 1.5 })).is_err());
    }
}
