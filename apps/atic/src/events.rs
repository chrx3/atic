//! Los eventos de Atic: avisos de que pasó algo (terminó un resumen, se guardó una captura,
//! llegó un aviso del celular…) para que las automatizaciones (`automations.rs`) reaccionen.
//!
//! - **Quien emite no espera:** [`emit`] solo deja el evento en un canal; un hilo propio lo
//!   reparte a las reglas. Se puede llamar desde cualquier hilo, también el de la interfaz.
//! - **Solo en la pill:** los eventos ocurren donde viven las herramientas (la pill). En macOS
//!   Atic Code es otro proceso y no emite ninguno.
//! - **Sin secretos de más:** el texto del portapapeles sale enmascarado (`secrets::mask`).

use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;

use serde_json::Value;

/// Un evento que se puede emitir: su nombre, qué significa y los campos de su `payload`.
pub struct EventSpec {
    pub name: &'static str,
    /// Para quien arma una regla (un agente o la persona): cuándo ocurre.
    pub description: &'static str,
    /// Cada campo del `payload` (siempre texto) con lo que trae.
    pub fields: &'static [(&'static str, &'static str)],
}

impl EventSpec {
    pub fn has_field(&self, field: &str) -> bool {
        self.fields.iter().any(|(name, _)| *name == field)
    }
}

pub const EVENTS: &[EventSpec] = &[
    EventSpec {
        name: "meeting.summarized",
        description: "Terminó el resumen de una reunión (el que arma Reuniones al resumir; no los que se editan a mano).",
        fields: &[
            ("id", "El id de la reunión (el de meetings.list)"),
            ("title", "El título de la reunión"),
            ("summary", "El texto del resumen"),
        ],
    },
    EventSpec {
        name: "capture.saved",
        description: "Se guardó una captura de pantalla en la carpeta de capturas de Atic.",
        fields: &[
            ("path", "La ruta absoluta del PNG guardado"),
            ("kind", "Qué se guardó; por ahora siempre «screenshot»"),
        ],
    },
    EventSpec {
        name: "clipboard.copied",
        description: "Algo nuevo entró al historial del portapapeles de este PC (lo que gestores de contraseñas marcan como sensible no entra).",
        fields: &[
            ("kind", "«text» o «image»"),
            ("text", "El texto copiado, con lo que parece una clave tapado y recortado a 2000 caracteres (vacío si es una imagen)"),
            ("path", "La ruta absoluta del PNG de una imagen copiada (vacío si es texto)"),
        ],
    },
    EventSpec {
        name: "phone.notice",
        description: "Llegó al PC un aviso de un celular vinculado (solo los de las apps que no se silenciaron en Ajustes → Celular).",
        fields: &[
            ("device", "El id del celular"),
            ("app", "El nombre de la app que lo mandó"),
            ("title", "El título del aviso"),
            ("text", "El texto del aviso"),
        ],
    },
    EventSpec {
        name: "phone.file_received",
        description: "Un celular vinculado mandó un archivo y ya quedó guardado en este PC.",
        fields: &[
            ("device", "El id del celular"),
            ("path", "La ruta absoluta donde quedó el archivo"),
        ],
    },
];

pub fn spec(name: &str) -> Option<&'static EventSpec> {
    EVENTS.iter().find(|event| event.name == name)
}

pub fn names() -> Vec<&'static str> {
    EVENTS.iter().map(|event| event.name).collect()
}

/// Un evento ya emitido.
#[derive(Clone, Debug)]
pub struct Event {
    pub name: &'static str,
    pub payload: Value,
    /// La regla cuya acción lo emitió (si salió de una automatización): esa regla no se
    /// dispara con él.
    pub cause: Option<String>,
}

static SENDER: OnceLock<Sender<Event>> = OnceLock::new();

/// Avisa que pasó `name` con su `payload` (un objeto con los campos de `EVENTS`). No espera
/// a nadie: si no hay reglas que lo escuchen, no pasa nada.
pub fn emit(name: &'static str, payload: Value) {
    emit_caused(name, payload, None);
}

/// Como `emit`, pero con la regla que lo causó cuando se sabe desde otro hilo (si no, la del
/// hilo actual).
pub fn emit_caused(name: &'static str, payload: Value, cause: Option<String>) {
    // Las pruebas no deben disparar reglas con los datos de verdad.
    if cfg!(test) {
        return;
    }
    debug_assert!(spec(name).is_some(), "evento desconocido: {name}");
    let event = Event { name, payload, cause: cause.or_else(crate::automations::current_cause) };
    let _ = SENDER.get_or_init(start).send(event);
}

/// El hilo que reparte los eventos a las reglas, uno tras otro.
fn start() -> Sender<Event> {
    let (sender, receiver) = mpsc::channel::<Event>();
    let spawned = std::thread::Builder::new().name("atic-events".into()).spawn(move || {
        for event in receiver {
            // Un fallo repartiendo un evento no debe dejar a los siguientes sin reglas.
            let delivered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::automations::dispatch(&event)));
            if delivered.is_err() {
                tracing::warn!(evento = event.name, "eventos: falló el reparto a las automatizaciones");
            }
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "eventos: no se pudo iniciar el hilo; las automatizaciones no se dispararán");
    }
    sender
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_eventos_tienen_nombre_unico_y_campos() {
        let mut seen = std::collections::HashSet::new();
        for event in EVENTS {
            assert!(seen.insert(event.name), "repetido: {}", event.name);
            assert!(event.name.contains('.'), "{}", event.name);
            assert!(!event.description.is_empty(), "{}", event.name);
            assert!(!event.fields.is_empty(), "{}", event.name);
        }
    }

    #[test]
    fn spec_encuentra_por_nombre_y_revisa_campos() {
        let summarized = spec("meeting.summarized").unwrap();
        assert!(summarized.has_field("summary"));
        assert!(!summarized.has_field("texto"));
        assert!(spec("no.existe").is_none());
        assert_eq!(names().len(), EVENTS.len());
    }
}
