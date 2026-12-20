//! Acciones de Dictado (dominio `dictation`): ver en qué va, prender o parar
//! el micrófono y leer lo último dictado (fase F2b de
//! `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! El dictado es el mismo de la pill: al arrancar se registra un clon del
//! `Dictation` en un `OnceLock` y las acciones le hablan directo, sin pasar
//! por el hilo de GPUI (empezar abre el micrófono en otro hilo solo).
//!
//! Lo delicado es el pegado: el dictado normal pega lo transcrito en la app
//! de adelante con un atajo sintético, y eso no se publica a agentes. Por eso
//! `dictation.toggle`, al empezar, usa el modo sin pegar de `Dictation`:
//! dicta, transcribe y deja el texto en `dictation.last`, sin teclear nada
//! en la ventana del usuario. Si el dictado lo había empezado el usuario con
//! su atajo, pararlo con esta acción lo corta como siempre (y ese, el del
//! usuario, sí pega al terminar, como hace siempre).

use std::sync::OnceLock;

use serde_json::{json, Value};

use super::{Action, Requester, Risk};
use crate::dictation::{Dictation, Phase};

static DICTATION: OnceLock<Dictation> = OnceLock::new();

/// Guarda el dictado de la pill para las acciones de Dictado.
pub(super) fn install(dictation: Dictation) {
    let _ = DICTATION.set(dictation);
}

fn handle() -> Result<&'static Dictation, String> {
    DICTATION
        .get()
        .ok_or_else(|| "Dictado todavía no está disponible: la pill no lo registró al arrancar.".to_string())
}

/// Disponible si la pill registró su dictado (lo hace al arrancar).
fn disponible() -> Result<(), String> {
    handle().map(|_| ())
}

/// Para prender el micrófono además hace falta un motor listo: sin él, el
/// motivo se dice en el catálogo en vez de prender nada.
fn toggle_disponible() -> Result<(), String> {
    handle()?;
    crate::dictation::engine_ready()
}

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "dictation.status",
            title: "Estado del dictado",
            description: "Dice en qué va el dictado ahora: «phase» es idle, starting, listening, transcribing, pasted (recién terminó y se pegó o quedó listo) o error; «recording» si el micrófono está abierto o abriendo; «level» el nivel del micrófono de 0 a 1; «confirmed» y «volatile» lo que la voz de macOS va reconociendo en vivo (vacios en reposo y sin ese motor); «local_model_ready» si el modelo local Parakeet está descargado y listo; «text» con lo recién dictado cuando la fase es pasted, y «error» con el motivo cuando es error (en los demás casos, null). Úsala para saber si se está dictando y para esperar, preguntando de nuevo, a que una transcripción termine antes de leer dictation.last. No cambia nada.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: disponible,
            run: status,
        },
        Action {
            id: "dictation.toggle",
            title: "Dictar por voz",
            description: "Prende el micrófono para dictar si está en reposo, o lo para si está escuchando. Es sensible (prende el micrófono): Atic pregunta antes. Lo que dicte esta acción NO se pega en la app de adelante ni se teclea en ninguna ventana: al pararlo se transcribe y el texto queda para leerlo con dictation.last; pregunta con dictation.status en qué va (parar no espera la transcripción: sigue en «transcribing» un rato). Ojo: si el dictado lo empezó el usuario con su atajo, esta acción lo para igual y ese texto sí se pega al terminar, como hace el dictado normal. Sin un motor de transcripción listo, no está disponible y el catálogo dice por qué. Úsala solo cuando el usuario quiere dictar algo en voz alta para después leerlo de dictation.last.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Sensitive,
            available: toggle_disponible,
            run: toggle,
        },
        Action {
            id: "dictation.last",
            title: "Lo último dictado",
            description: "Trae el último texto que se transcribió en esta sesión de la pill, venga de un dictado del usuario (con su atajo, ya pegado) o de uno prendido con dictation.toggle (sin pegar). «text» viene null si todavía no se dictó nada en la sesión. Esto vive solo en la memoria de la pill: se pierde al cerrarla y no se guarda en disco. Úsala después de parar un dictado, cuando dictation.status ya no diga «transcribing», para leer lo que se dijo.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: disponible,
            run: last,
        },
    ]
}

fn status(_: Value, _: &Requester) -> Result<Value, String> {
    let dictation = handle()?;
    let (phase, _) = dictation.phase();
    let live = dictation.live_text();
    Ok(status_json(&phase, dictation.level(), &live.confirmed, &live.volatile, crate::local_stt::ready()))
}

fn toggle(_: Value, _: &Requester) -> Result<Value, String> {
    let dictation = handle()?;
    let (phase, _) = dictation.phase();
    let action = match phase {
        Phase::Starting | Phase::Listening => {
            dictation.stop();
            "stopped"
        }
        Phase::Transcribing => {
            return Err(
                "El dictado está transcribiendo ahora: espera a que termine (mira dictation.status) y vuelve a intentarlo.".to_string(),
            );
        }
        _ => {
            // Sin motor listo no se prende el micrófono de gusto.
            crate::dictation::engine_ready()?;
            dictation.start_no_paste();
            "started"
        }
    };
    let (phase, _) = dictation.phase();
    Ok(json!({
        "action": action,
        "phase": phase_name(&phase),
        "recording": dictation.recording(),
        "note": "Lo dictado con esta acción no se pega en ninguna ventana: al terminar, lee el texto con dictation.last.",
    }))
}

fn last(_: Value, _: &Requester) -> Result<Value, String> {
    Ok(json!({ "text": handle()?.last_text() }))
}

/// El nombre de la fase tal como lo lee un agente. Puro a propósito.
fn phase_name(phase: &Phase) -> &'static str {
    match phase {
        Phase::Idle => "idle",
        Phase::Starting => "starting",
        Phase::Listening => "listening",
        Phase::Transcribing => "transcribing",
        Phase::Pasted(_) => "pasted",
        Phase::Error(_) => "error",
    }
}

/// El nivel del micrófono con dos decimales, para no llenar de ruido. Puro.
fn level_json(level: f32) -> f32 {
    (level.clamp(0.0, 1.0) * 100.0).round() / 100.0
}

/// La respuesta de `dictation.status`. Puro a propósito: recibe la fase, el
/// nivel y el texto en vivo ya resueltos. En reposo el texto en vivo va
/// vacío, como publica la pill a Atic Code.
fn status_json(phase: &Phase, level: f32, confirmed: &str, volatile: &str, local_model_ready: bool) -> Value {
    let idle = matches!(phase, Phase::Idle);
    json!({
        "phase": phase_name(phase),
        "recording": matches!(phase, Phase::Starting | Phase::Listening),
        "level": level_json(level),
        "confirmed": if idle { "" } else { confirmed },
        "volatile": if idle { "" } else { volatile },
        "local_model_ready": local_model_ready,
        "text": match phase {
            Phase::Pasted(text) => Some(text.as_str()),
            _ => None,
        },
        "error": match phase {
            Phase::Error(message) => Some(message.as_str()),
            _ => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_tres_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("dictation.status", Risk::Read),
                ("dictation.toggle", Risk::Sensitive),
                ("dictation.last", Risk::Read),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        // El toggle le promete al agente que no pega en ninguna ventana.
        let toggle = actions.iter().find(|action| action.id == "dictation.toggle").unwrap();
        assert!(toggle.description.contains("NO se pega"));
        assert!(toggle.description.contains("dictation.last"));
    }

    #[test]
    fn las_fases_tienen_nombre_y_el_nivel_va_redondeado() {
        assert_eq!(phase_name(&Phase::Idle), "idle");
        assert_eq!(phase_name(&Phase::Starting), "starting");
        assert_eq!(phase_name(&Phase::Listening), "listening");
        assert_eq!(phase_name(&Phase::Transcribing), "transcribing");
        assert_eq!(phase_name(&Phase::Pasted("hola".into())), "pasted");
        assert_eq!(phase_name(&Phase::Error("falló".into())), "error");
        assert_eq!(level_json(0.0), 0.0);
        assert_eq!(level_json(0.456), 0.46);
        assert_eq!(level_json(1.7), 1.0);
        assert_eq!(level_json(-0.2), 0.0);
    }

    #[test]
    fn el_estado_en_reposo_no_muestra_texto_vivo() {
        let idle = status_json(&Phase::Idle, 0.0, "algo", "provisorio", true);
        assert_eq!(idle["phase"], json!("idle"));
        assert_eq!(idle["recording"], json!(false));
        assert_eq!(idle["confirmed"], json!(""));
        assert_eq!(idle["volatile"], json!(""));
        assert_eq!(idle["local_model_ready"], json!(true));
        assert_eq!(idle["text"], Value::Null);
        assert_eq!(idle["error"], Value::Null);

        let listening = status_json(&Phase::Listening, 0.5, "Hola", " mundo", false);
        assert_eq!(listening["recording"], json!(true));
        assert_eq!(listening["level"], json!(0.5_f32));
        assert_eq!(listening["confirmed"], json!("Hola"));
        assert_eq!(listening["volatile"], json!(" mundo"));
        assert_eq!(listening["local_model_ready"], json!(false));

        let pasted = status_json(&Phase::Pasted("hola mundo".into()), 0.0, "", "", false);
        assert_eq!(pasted["phase"], json!("pasted"));
        assert_eq!(pasted["text"], json!("hola mundo"));
        assert_eq!(pasted["error"], Value::Null);

        let error = status_json(&Phase::Error("sin micrófono".into()), 0.0, "", "", false);
        assert_eq!(error["phase"], json!("error"));
        assert_eq!(error["error"], json!("sin micrófono"));
        assert_eq!(error["text"], Value::Null);
    }
}
