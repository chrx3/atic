//! Acciones de Ahora suena: qué suena y controlar la música (fase F2 de `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! El reproductor (`media::Media`) se crea en `main.rs` al arrancar la pill y aquí
//! queda registrado en un `OnceLock` para que las acciones lo usen desde el hilo del hub.

use std::sync::OnceLock;

use serde_json::{json, Value};

use super::{Action, Requester, Risk};
use crate::media::{Control, Media, Track};

static MEDIA: OnceLock<Media> = OnceLock::new();

/// Guarda el reproductor de la pill para las acciones de Ahora suena.
pub(super) fn install(media: Media) {
    let _ = MEDIA.set(media);
}

fn handle() -> Result<&'static Media, String> {
    MEDIA
        .get()
        .ok_or_else(|| "Ahora suena todavía no está disponible: la pill no registró su reproductor.".to_string())
}

fn disponible() -> Result<(), String> {
    handle().map(|_| ())
}

fn hay_pista() -> Result<(), String> {
    let media = handle()?;
    if media.track().is_some() {
        Ok(())
    } else {
        Err("No hay nada sonando ni en pausa ahora en este PC.".to_string())
    }
}

pub fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "media.now_playing",
            title: "Qué está sonando",
            description: "Dice qué pista suena ahora en el PC (o en el celular vinculado si en el PC no suena nada): título, artista, álbum, la app que la reproduce, si está sonando o en pausa, y la posición y duración en segundos cuando la app las informa. Si no hay nada sonando devuelve «playing»: false y los campos vacíos (null). Úsala para saber qué música o video se está reproduciendo antes de controlarlo; es solo lectura y no cambia nada.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: disponible,
            run: now_playing,
        },
        Action {
            id: "media.control",
            title: "Controlar la música",
            description: "Manda un control a lo que está sonando ahora en el PC (o al celular vinculado si la reproducción es suya): «play_pause» para pausar o seguir, «next» para pasar a la siguiente pista y «previous» para volver a la anterior. Devuelve «ok» y si quedó sonando («playing»), además de la pista que muestra ahora la pill. Es para pausar o cambiar de canción sin usar las teclas multimedia; no sirve si no hay nada sonando ni en pausa (la acción aparece no disponible con ese motivo).",
            input: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["play_pause", "next", "previous"],
                        "description": "«play_pause» alterna pausa y reproducción; «next» y «previous» cambian de pista",
                    },
                },
                "required": ["action"],
            }),
            risk: Risk::Act,
            available: hay_pista,
            run: controlar,
        },
    ]
}

fn now_playing(_: Value, _: &Requester) -> Result<Value, String> {
    let media = handle()?;
    Ok(now_playing_json(media.track().as_ref()))
}

/// Los metadatos de la pista (sin carátulas) para `media.now_playing`. Puro a propósito.
fn now_playing_json(track: Option<&Track>) -> Value {
    let position = track.and_then(Track::position_now);
    json!({
        "playing": track.is_some_and(|track| track.playing),
        "paused": track.map(|track| !track.playing),
        "title": track.map(|track| track.title.as_str()),
        "artist": track.map(|track| track.artist.as_str()),
        "album": track.map(|track| track.album.as_str()),
        "app": track.map(|track| app_name(&track.source)),
        "source": track.map(|track| track.source.as_str()),
        "position_secs": position.map(|(pos, _)| (pos * 10.0).round() / 10.0),
        "duration_secs": position.map(|(_, end)| (end * 10.0).round() / 10.0),
    })
}

/// El nombre legible de la app que reproduce; si no se conoce, su identificador.
fn app_name(source: &str) -> String {
    let label = crate::media::source_label(source);
    if label.is_empty() {
        source.to_string()
    } else {
        label
    }
}

fn controlar(input: Value, _: &Requester) -> Result<Value, String> {
    let media = handle()?;
    let action = campo(&input, "action")?;
    let control = match action.as_str() {
        "play_pause" => Control::Toggle,
        "next" => Control::Next,
        "previous" => Control::Previous,
        _ => return Err("«action» debe ser \"play_pause\", \"next\" o \"previous\".".to_string()),
    };
    if media.track().is_none() {
        return Err("No hay nada sonando ni en pausa ahora en este PC.".to_string());
    }
    media.control(control);
    let track = media.track();
    Ok(json!({
        "ok": true,
        "action": action,
        "playing": track.as_ref().map(|track| track.playing),
        "title": track.as_ref().map(|track| track.title.as_str()),
        "artist": track.as_ref().map(|track| track.artist.as_str()),
    }))
}

fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input
        .get(nombre)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("falta «{nombre}»"))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn pista(playing: bool) -> Track {
        Track {
            id: "Spotify.exe".into(),
            title: "Luz de neón".into(),
            artist: "Marea Alta".into(),
            album: "Marea Alta".into(),
            source: "Spotify.exe".into(),
            playing,
            position: Some((84.0, 222.0)),
            read_at: Some(Instant::now()),
            ..Default::default()
        }
    }

    #[test]
    fn las_dos_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(ids, vec![("media.now_playing", Risk::Read), ("media.control", Risk::Act)]);
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        let control = &actions[1];
        assert_eq!(control.input["required"], json!(["action"]));
        assert_eq!(control.input["properties"]["action"]["enum"], json!(["play_pause", "next", "previous"]));
    }

    #[test]
    fn sin_pista_lo_dice_sin_inventar_titulo() {
        let value = now_playing_json(None);
        assert_eq!(value["playing"], json!(false));
        assert_eq!(value["paused"], Value::Null);
        assert_eq!(value["title"], Value::Null);
        assert_eq!(value["app"], Value::Null);
        assert_eq!(value["position_secs"], Value::Null);
        assert_eq!(value["duration_secs"], Value::Null);
    }

    #[test]
    fn con_pista_da_sus_metadatos_y_estado() {
        let track = pista(true);
        let value = now_playing_json(Some(&track));
        assert_eq!(value["playing"], json!(true));
        assert_eq!(value["paused"], json!(false));
        assert_eq!(value["title"], json!("Luz de neón"));
        assert_eq!(value["artist"], json!("Marea Alta"));
        assert_eq!(value["album"], json!("Marea Alta"));
        assert_eq!(value["app"], json!("Spotify"));
        assert_eq!(value["source"], json!("Spotify.exe"));
        assert_eq!(value["duration_secs"], json!(222.0));
        let pos = value["position_secs"].as_f64().unwrap();
        assert!(pos >= 84.0 && pos < 90.0, "{pos}");

        let paused = now_playing_json(Some(&pista(false)));
        assert_eq!(paused["playing"], json!(false));
        assert_eq!(paused["paused"], json!(true));
    }

    #[test]
    fn una_accion_desconocida_no_cambia_nada() {
        assert!(controlar(json!({ "action": "stop" }), &Requester::External).is_err());
        assert!(controlar(json!({}), &Requester::External).is_err());
    }
}
