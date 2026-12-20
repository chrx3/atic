//! El registro de acciones de Atic: lo que cada herramienta sabe hacer, con nombre,
//! descripción y esquema, para usarlo desde agentes (por el hub y `atic-mcp`), desde
//! otras herramientas y, más adelante, desde el celular. Ver `docs/PLAN_ATIC_CONECTADO.md`.
//!
//! - **Un dueño por acción:** la herramienta que la implementa la declara en su módulo
//!   (`atic.rs`, y los que se sumen) y `all()` junta las listas. El registro solo la
//!   publica, valida la entrada, mira si está disponible, pide confirmación si es sensible y
//!   anota quién la usó.
//! - **Sin GPUI:** las acciones corren en el hilo de la conexión del hub, no en el de la
//!   interfaz. Si necesitan la interfaz, la llevan allá ellas mismas.
//! - **Riesgos:** `read`, `act` y `send_out` corren directo (el celular emparejado es de
//!   confianza: decisión D3); `sensitive` pregunta al usuario en el PC (`confirm.rs`),
//!   salvo cuando la pide el celular (`Requester::Phone`), que confirma allá mismo antes de mandarla.

// F0 estrena el registro con una sola acción: los riesgos, quienes piden y las ayudas que
// todavía nadie usa las ocupan las acciones del celular (F1) y del escritorio (F2).
#![allow(dead_code)]

mod atic;
mod automations;
mod board;
mod capture;
mod clipboard;
mod confirm;
mod dictation;
mod editor;
mod flip;
mod log;
mod media;
mod meetings;
mod notes;
mod phone;
mod pomodoro;
mod prompts;
mod snippets;
mod system;
mod tasks;

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::code::hub::{Caller, HubFault};

pub use log::{recent_usage, Usage};

/// Cuánto puede hacer daño o salir de la máquina una acción: decide si pregunta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    /// Solo mira: el portapapeles reciente, el estado del celular.
    Read,
    /// Hace algo local y reversible: pausar la música, crear una tarea.
    Act,
    /// Manda algo fuera del PC (al celular emparejado). Corre directo.
    SendOut,
    /// Lee datos privados o usa sensores: avisos, cámara, pantalla. Pregunta en el PC
    /// (salvo si la pide el celular, que confirma en su propia pantalla).
    Sensitive,
}

impl Risk {
    pub fn as_str(self) -> &'static str {
        match self {
            Risk::Read => "read",
            Risk::Act => "act",
            Risk::SendOut => "send_out",
            Risk::Sensitive => "sensitive",
        }
    }
}

/// Quién pide una acción.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Requester {
    /// Una conversación de Atic Code (su clave).
    Session(String),
    /// Un agente de fuera, con el token de `hub.json`.
    External,
    /// Un celular emparejado (id de equipo). Confirma las acciones sensibles en el celular.
    Phone(String),
    /// Otra herramienta de la pill, por su nombre (p. ej. clipboard o meetings).
    Tool(&'static str),
}

impl Requester {
    /// Para el registro de uso y el log: sin tokens, solo claves e ids.
    pub fn label(&self) -> String {
        match self {
            Requester::Session(key) => format!("code:{key}"),
            Requester::External => "external".to_string(),
            Requester::Phone(id) => format!("phone:{id}"),
            Requester::Tool(name) => format!("tool:{name}"),
        }
    }

    /// Cómo se nombra al pedir confirmación.
    fn display(&self) -> String {
        use crate::i18n::t;
        let who = match self {
            Requester::Session(_) => t("pill.actions.whoCode"),
            Requester::External => t("pill.actions.whoExternal"),
            Requester::Phone(_) => t("pill.actions.whoPhone"),
            Requester::Tool(_) => t("pill.actions.whoTool"),
        };
        who.to_string()
    }
}

impl From<&Caller> for Requester {
    fn from(caller: &Caller) -> Self {
        match caller {
            Caller::External => Requester::External,
            Caller::Session(key) => Requester::Session(key.clone()),
        }
    }
}

/// Una acción. Se declara con un literal y funciones sueltas (sin cierres), así que
/// `Action` es barata de clonar.
#[derive(Clone)]
pub struct Action {
    /// `dominio.verbo`: `phone.send_file`. El dominio es lo que filtra `?domain=`.
    pub id: &'static str,
    /// En español, para la interfaz (Ajustes, la pregunta de confirmación).
    pub title: &'static str,
    /// Lo que lee el modelo: qué hace y cuándo usarla.
    pub description: &'static str,
    /// JSON Schema de la entrada (un objeto). El registro revisa `required` y el `type` de
    /// cada propiedad (y `enum`) antes de correr: no es un validador completo.
    pub input: Value,
    pub risk: Risk,
    /// `Ok(())` si se puede ahora; si no, el motivo en una frase («no hay celular
    /// conectado»). Se muestra en el catálogo y es el mensaje de `unavailable`.
    pub available: fn() -> Result<(), String>,
    /// Corre la acción. La entrada ya viene validada como objeto. El `Err` es el motivo
    /// que lee el agente (`failed`): sin datos sensibles. Corre en el hilo de la conexión del
    /// hub y puede tardar (el cliente espera hasta ~30 s).
    pub run: fn(Value, &Requester) -> Result<Value, String>,
}

/// Para las acciones que siempre se pueden usar.
pub fn always_available() -> Result<(), String> {
    Ok(())
}

/// El catálogo y quien las corre. El de verdad es `registry()`; las pruebas arman el suyo.
pub struct Registry {
    actions: Vec<Action>,
    /// Pregunta al usuario por una acción sensible: `Err` con el motivo si no la permite.
    ask: fn(&Action, &Requester) -> Result<(), String>,
}

/// Guarda el reproductor de la pill para las acciones de Ahora suena.
pub(crate) fn install_media(player: crate::media::Media) {
    media::install(player);
}

/// Guarda el hilo de Sistema de la pill para las acciones de Sistema.
pub(crate) fn install_system(backend: crate::system::os::Backend) {
    system::install(backend);
}

/// Guarda el Pomodoro de la pill para sus acciones (el mismo mango).
pub(crate) fn install_pomodoro(pomodoro: crate::pomodoro::Pomodoro) {
    pomodoro::install(pomodoro);
}

/// Guarda el dictado de la pill para sus acciones (el mismo mango).
pub(crate) fn install_dictation(dictation: crate::dictation::Dictation) {
    dictation::install(dictation);
}

/// Todas las acciones de Atic, una lista por dominio. Cada herramienta suma la suya aquí.
fn all() -> Vec<Action> {
    let mut all = Vec::new();
    all.extend(atic::actions());
    // F1: las acciones del celular (`actions/phone.rs`).
    all.extend(phone::actions());
    // F2: las herramientas del escritorio, una por archivo.
    all.extend(meetings::actions());
    all.extend(tasks::actions());
    all.extend(clipboard::actions());
    all.extend(capture::actions());
    all.extend(media::actions());
    all.extend(system::actions());
    all.extend(editor::actions());
    // F2b: el resto de las herramientas.
    all.extend(notes::actions());
    all.extend(snippets::actions());
    all.extend(prompts::actions());
    all.extend(pomodoro::actions());
    all.extend(flip::actions());
    all.extend(dictation::actions());
    all.extend(board::actions());
    // F5: las automatizaciones también se manejan como acciones.
    all.extend(automations::actions());
    all
}

/// El registro de este proceso, armado una vez.
/// Corre una acción desde otra parte de Atic (un botón, una automatización, el celular) con los
/// mismos permisos, confirmación y registro de uso que un agente. En Atic Code (otro proceso en
/// macOS) se la pide a la pill, donde viven el celular y las demás herramientas. Bloquea hasta
/// ~45 s si la acción pide confirmación: no llamar desde el hilo de la UI.
pub fn run(id: &str, input: Value, who: &Requester) -> Result<Value, HubFault> {
    if let Some(reply) = crate::code::hub::run_action_in_pill(id, &input) {
        return reply;
    }
    registry().run(id, input, who)
}

pub fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Registry::new(all()))
}

impl Registry {
    pub fn new(actions: Vec<Action>) -> Self {
        let mut unique: Vec<Action> = Vec::with_capacity(actions.len());
        for action in actions {
            if unique.iter().any(|known| known.id == action.id) {
                tracing::warn!(id = action.id, "acciones: id repetido; se ignora la segunda");
                continue;
            }
            unique.push(action);
        }
        Self { actions: unique, ask: confirm::ask }
    }

    /// El catálogo, con la disponibilidad de ahora. `domain` filtra por prefijo del id y `query`
    /// por palabras (todas deben aparecer en el id, el título o la descripción).
    /// El título de una acción, sin preguntar si está disponible (eso puede tardar).
    pub fn title(&self, id: &str) -> Option<&'static str> {
        self.actions.iter().find(|action| action.id == id).map(|action| action.title)
    }

    pub fn catalog(&self, domain: Option<&str>, query: Option<&str>) -> Value {
        let domain = domain.map(str::trim).filter(|d| !d.is_empty()).map(str::to_lowercase);
        let words: Vec<String> = query.unwrap_or("").split_whitespace().map(str::to_lowercase).collect();
        let list: Vec<Value> = self
            .actions
            .iter()
            .filter(|action| domain.as_ref().map_or(true, |domain| action.id.to_lowercase().starts_with(domain.as_str())))
            .filter(|action| {
                let text = format!("{} {} {}", action.id, action.title, action.description).to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .map(|action| {
                let state = (action.available)();
                json!({
                    "id": action.id,
                    "title": action.title,
                    "description": action.description,
                    "input": action.input,
                    "risk": action.risk.as_str(),
                    "available": state.is_ok(),
                    "reason": state.err(),
                })
            })
            .collect();
        json!({ "actions": list })
    }

    /// Corre la acción `id` con `input` (un objeto; `null` cuenta como `{}`) y anota el uso.
    pub fn run(&self, id: &str, input: Value, who: &Requester) -> Result<Value, HubFault> {
        let Some(action) = self.actions.iter().find(|action| action.id == id) else {
            // Un id desconocido no se anota: puede ser cualquier texto.
            return Err(HubFault::new("not_found", format!("no existe la acción {id}: lista las que hay con GET /v1/actions")));
        };
        let outcome = self.run_known(action, input, who);
        log::record(action.id, who, &outcome);
        outcome.map(|result| json!({ "id": action.id, "ok": true, "result": result }))
    }

    fn run_known(&self, action: &Action, input: Value, who: &Requester) -> Result<Value, HubFault> {
        let input = if input.is_null() { json!({}) } else { input };
        validate_input(&action.input, &input).map_err(|message| HubFault::new("bad_request", format!("{}: {message}", action.id)))?;
        (action.available)().map_err(|reason| HubFault::new("unavailable", reason))?;
        // El celular emparejado es de confianza (D3) y confirma las sensibles en su propia
        // pantalla: no abrimos otro aviso en el PC.
        if action.risk == Risk::Sensitive && !matches!(who, Requester::Phone(_)) {
            (self.ask)(action, who).map_err(|reason| HubFault::new("denied", reason))?;
        }
        // Una acción que se cae no debe cortar la conexión sin contestar.
        let run = action.run;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(input, who)))
            .unwrap_or_else(|_| Err("la acción falló de forma inesperada".to_string()))
            .map_err(|message| HubFault::new("failed", message))
    }
}

/// Revisa la entrada contra lo básico del esquema: que sea un objeto, que estén las
/// propiedades `required`, y el `type` y el `enum` de las que vengan.
fn validate_input(schema: &Value, input: &Value) -> Result<(), String> {
    let Some(object) = input.as_object() else {
        return Err("la entrada debe ser un objeto JSON".to_string());
    };
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                return Err(format!("falta «{name}»"));
            }
        }
    }
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    for (name, value) in object {
        let Some(property) = properties.get(name) else { continue };
        if let Some(kind) = property.get("type").and_then(Value::as_str) {
            let fits = match kind {
                "string" => value.is_string(),
                "integer" => value.is_i64() || value.is_u64(),
                "number" => value.is_number(),
                "boolean" => value.is_boolean(),
                "array" => value.is_array(),
                "object" => value.is_object(),
                "null" => value.is_null(),
                _ => true,
            };
            if !fits {
                return Err(format!("«{name}» debe ser de tipo {kind}"));
            }
        }
        if let Some(options) = property.get("enum").and_then(Value::as_array) {
            if !options.contains(value) {
                return Err(format!("«{name}» no es uno de los valores permitidos"));
            }
        }
    }
    Ok(())
}

/// Atiende `GET /v1/actions` y `POST /v1/actions/run` (las rutas ya vienen validadas por
/// `hub::route`). Corre en el hilo de la conexión, sin pasar por Atic Code.
pub fn serve(registry: &Registry, path: &str, query: &HashMap<String, String>, body: &Value, who: &Requester) -> Result<Value, HubFault> {
    match path {
        "/v1/actions" => Ok(registry.catalog(query.get("domain").map(String::as_str), query.get("q").map(String::as_str))),
        "/v1/actions/run" => {
            let Some(id) = body.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
                return Err(HubFault::new("bad_request", "falta «id» (la acción a correr, p. ej. \"atic.status\")"));
            };
            registry.run(id, body.get("input").cloned().unwrap_or(Value::Null), who)
        }
        _ => Err(HubFault::new("not_found", format!("no existe la ruta {path}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lo que el celular muestra de cada acción sale de las traducciones (`phone::for_people`):
    /// una acción nueva sin su título, resumen o nombres de campo se vería con el texto largo
    /// de los agentes. Las `phone.*` no se ofrecen al celular.
    #[test]
    fn cada_accion_tiene_su_texto_para_el_celular() {
        let keys = |lang: &str| -> std::collections::HashSet<String> {
            let raw = match lang {
                "es" => include_str!("../../assets/i18n/pill.es.json"),
                _ => include_str!("../../assets/i18n/pill.en.json"),
            };
            serde_json::from_str::<serde_json::Map<String, Value>>(raw).unwrap().keys().cloned().collect()
        };
        let (es, en) = (keys("es"), keys("en"));
        let mut missing = Vec::new();
        for action in all().iter().filter(|action| !action.id.starts_with("phone.")) {
            let mut wanted = vec![format!("pill.actions.title.{}", action.id), format!("pill.actions.summary.{}", action.id)];
            if let Some(props) = action.input.get("properties").and_then(Value::as_object) {
                for (name, prop) in props {
                    wanted.push(format!("pill.actions.field.{}.{name}", action.id));
                    wanted.push(format!("pill.actions.hint.{}.{name}", action.id));
                    for value in prop.get("enum").and_then(Value::as_array).into_iter().flatten() {
                        wanted.push(format!("pill.actions.option.{name}.{}", value.as_str().unwrap_or_default()));
                    }
                }
            }
            missing.extend(wanted.into_iter().filter(|key| !es.contains(key) || !en.contains(key)));
        }
        assert!(missing.is_empty(), "faltan textos para el celular: {missing:?}");
    }

    fn ok_now() -> Result<(), String> {
        Ok(())
    }

    fn not_now() -> Result<(), String> {
        Err("no hay celular conectado".to_string())
    }

    fn echo(input: Value, _: &Requester) -> Result<Value, String> {
        Ok(input)
    }

    fn breaks(_: Value, _: &Requester) -> Result<Value, String> {
        Err("se rompió".to_string())
    }

    fn panics(_: Value, _: &Requester) -> Result<Value, String> {
        panic!("a propósito")
    }

    fn action(id: &'static str, risk: Risk, available: fn() -> Result<(), String>, run: fn(Value, &Requester) -> Result<Value, String>) -> Action {
        Action {
            id,
            title: "Un título",
            description: "Lo que hace y cuándo usarla",
            input: json!({
                "type": "object",
                "properties": { "text": { "type": "string" }, "times": { "type": "integer" }, "mode": { "type": "string", "enum": ["a", "b"] } },
                "required": ["text"],
            }),
            risk,
            available,
            run,
        }
    }

    fn allow(_: &Action, _: &Requester) -> Result<(), String> {
        Ok(())
    }

    fn refuse(_: &Action, _: &Requester) -> Result<(), String> {
        Err("no lo permitiste".to_string())
    }

    fn registry_for_tests() -> Registry {
        let mut registry = Registry::new(vec![
            action("prueba_a.eco", Risk::Read, ok_now, echo),
            action("prueba_a.apagada", Risk::Act, not_now, echo),
            action("prueba_b.manda", Risk::SendOut, ok_now, echo),
            action("prueba_b.falla", Risk::Act, ok_now, breaks),
            action("prueba_b.cae", Risk::Act, ok_now, panics),
            action("prueba_c.secreta", Risk::Sensitive, ok_now, echo),
        ]);
        registry.ask = allow;
        registry
    }

    fn ids(catalog: &Value) -> Vec<&str> {
        catalog["actions"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect()
    }

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn el_catalogo_se_filtra_por_dominio_y_por_texto() {
        let registry = registry_for_tests();
        assert_eq!(ids(&registry.catalog(None, None)).len(), 6);
        assert_eq!(ids(&registry.catalog(Some("prueba_a"), None)), ["prueba_a.eco", "prueba_a.apagada"]);
        assert_eq!(ids(&registry.catalog(Some("PRUEBA_B."), None)), ["prueba_b.manda", "prueba_b.falla", "prueba_b.cae"]);
        // Vacío y espacios no filtran.
        assert_eq!(ids(&registry.catalog(Some("  "), Some(" "))).len(), 6);
        assert!(ids(&registry.catalog(Some("nada"), None)).is_empty());
        // Todas las palabras, en el id, el título o la descripción.
        assert_eq!(ids(&registry.catalog(None, Some("secreta"))), ["prueba_c.secreta"]);
        assert_eq!(ids(&registry.catalog(Some("prueba_c"), Some("cuándo título"))), ["prueba_c.secreta"]);
        assert!(ids(&registry.catalog(Some("prueba_c"), Some("secreta zzz"))).is_empty());
    }

    #[test]
    fn el_catalogo_dice_si_se_puede_y_por_que_no() {
        let catalog = registry_for_tests().catalog(Some("prueba_a"), None);
        let list = catalog["actions"].as_array().unwrap();
        assert_eq!(list[0]["available"], json!(true));
        assert_eq!(list[0]["reason"], Value::Null);
        assert_eq!(list[0]["risk"], json!("read"));
        assert_eq!(list[0]["input"]["required"], json!(["text"]));
        assert_eq!(list[1]["available"], json!(false));
        assert_eq!(list[1]["reason"], json!("no hay celular conectado"));
    }

    #[test]
    fn un_id_repetido_no_entra_dos_veces() {
        let registry = Registry::new(vec![action("prueba_d.uno", Risk::Read, ok_now, echo), action("prueba_d.uno", Risk::Act, ok_now, breaks)]);
        assert_eq!(ids(&registry.catalog(None, None)), ["prueba_d.uno"]);
    }

    #[test]
    fn correr_una_accion_devuelve_su_resultado() {
        let registry = registry_for_tests();
        let who = Requester::Session("c1".into());
        let reply = serve(&registry, "/v1/actions/run", &query(&[]), &json!({ "id": "prueba_a.eco", "input": { "text": "hola" } }), &who).unwrap();
        assert_eq!(reply, json!({ "id": "prueba_a.eco", "ok": true, "result": { "text": "hola" } }));
    }

    #[test]
    fn correr_pide_un_id_y_conoce_las_acciones() {
        let registry = registry_for_tests();
        let who = Requester::External;
        let run = |body: Value| serve(&registry, "/v1/actions/run", &query(&[]), &body, &who);
        assert_eq!(run(json!({})).unwrap_err().code, "bad_request");
        assert_eq!(run(json!({ "id": 7 })).unwrap_err().code, "bad_request");
        assert_eq!(run(json!({ "id": "" })).unwrap_err().code, "bad_request");
        assert_eq!(run(json!({ "id": "prueba_a.no_existe" })).unwrap_err().code, "not_found");
    }

    #[test]
    fn la_entrada_debe_ser_un_objeto_valido() {
        let registry = registry_for_tests();
        let who = Requester::External;
        let run = |input: Value| registry.run("prueba_a.eco", input, &who);
        assert_eq!(run(json!("hola")).unwrap_err().code, "bad_request");
        assert_eq!(run(json!([1])).unwrap_err().code, "bad_request");
        // Sin entrada o vacía: falta lo requerido.
        assert_eq!(run(Value::Null).unwrap_err().code, "bad_request");
        assert!(run(json!({})).unwrap_err().message.contains("falta «text»"));
        assert!(run(json!({ "text": 3 })).unwrap_err().message.contains("tipo string"));
        assert!(run(json!({ "text": "x", "times": 1.5 })).unwrap_err().message.contains("tipo integer"));
        assert!(run(json!({ "text": "x", "mode": "c" })).unwrap_err().message.contains("valores permitidos"));
        assert!(run(json!({ "text": "x", "times": 2, "mode": "a", "extra": true })).is_ok());
    }

    #[test]
    fn una_accion_no_disponible_dice_por_que() {
        let fault = registry_for_tests().run("prueba_a.apagada", json!({ "text": "x" }), &Requester::External).unwrap_err();
        assert_eq!(fault.code, "unavailable");
        assert_eq!(fault.message, "no hay celular conectado");
    }

    #[test]
    fn lo_que_falla_o_se_cae_contesta_failed() {
        let registry = registry_for_tests();
        let who = Requester::Tool("prueba");
        let broken = registry.run("prueba_b.falla", json!({ "text": "x" }), &who).unwrap_err();
        assert_eq!((broken.code, broken.message.as_str()), ("failed", "se rompió"));
        let fell = registry.run("prueba_b.cae", json!({ "text": "x" }), &who).unwrap_err();
        assert_eq!(fell.code, "failed");
    }

    #[test]
    fn lo_sensible_pregunta_y_lo_demas_corre_directo() {
        fn never_phone(_: &Action, _: &Requester) -> Result<(), String> {
            panic!("el celular confirma en su pantalla: no debe preguntar en el PC");
        }
        let mut registry = registry_for_tests();
        let who = Requester::External;
        let input = json!({ "text": "x" });
        // Si el usuario no lo permite, no corre.
        registry.ask = refuse;
        let denied = registry.run("prueba_c.secreta", input.clone(), &who).unwrap_err();
        assert_eq!((denied.code, denied.message.as_str()), ("denied", "no lo permitiste"));
        // Las que mandan fuera o actúan no preguntan (D3).
        assert!(registry.run("prueba_b.manda", input.clone(), &who).is_ok());
        assert!(registry.run("prueba_a.eco", input.clone(), &who).is_ok());
        registry.ask = allow;
        assert!(registry.run("prueba_c.secreta", input.clone(), &who).is_ok());
        // Desde el celular emparejado, las sensibles no abren aviso en el PC (confirma allá).
        registry.ask = never_phone;
        let phone = Requester::Phone("equipo-1".into());
        assert!(registry.run("prueba_c.secreta", input, &phone).is_ok());
    }

    #[test]
    fn una_accion_no_disponible_no_pregunta() {
        fn never(_: &Action, _: &Requester) -> Result<(), String> {
            panic!("no debía preguntar");
        }
        let mut registry = Registry::new(vec![action("prueba_e.apagada", Risk::Sensitive, not_now, echo)]);
        registry.ask = never;
        let fault = registry.run("prueba_e.apagada", json!({ "text": "x" }), &Requester::External).unwrap_err();
        assert_eq!(fault.code, "unavailable");
    }

    #[test]
    fn cada_uso_queda_anotado_sin_la_entrada() {
        let registry = registry_for_tests();
        let who = Requester::Session("prueba-uso".into());
        let _ = registry.run("prueba_a.eco", json!({ "text": "dato-privado-123" }), &who);
        let _ = registry.run("prueba_b.falla", json!({ "text": "dato-privado-123" }), &who);
        let _ = registry.run("prueba_a.eco", json!({}), &who);
        let mine: Vec<Usage> = recent_usage().into_iter().filter(|usage| usage.who == "code:prueba-uso").collect();
        // Del más nuevo al más viejo.
        let outcomes: Vec<(&str, &str)> = mine.iter().map(|usage| (usage.id.as_str(), usage.outcome)).collect();
        assert_eq!(outcomes, [("prueba_a.eco", "bad_request"), ("prueba_b.falla", "failed"), ("prueba_a.eco", "ok")]);
        assert!(mine.iter().all(|usage| !format!("{usage:?}").contains("dato-privado-123")));
    }

    #[test]
    fn el_catalogo_responde_por_la_ruta() {
        let registry = registry_for_tests();
        let who = Requester::External;
        let reply = serve(&registry, "/v1/actions", &query(&[("domain", "prueba_c"), ("q", "secreta")]), &Value::Null, &who).unwrap();
        assert_eq!(ids(&reply), ["prueba_c.secreta"]);
        assert_eq!(serve(&registry, "/v1/otra", &query(&[]), &Value::Null, &who).unwrap_err().code, "not_found");
    }

    #[test]
    fn el_registro_de_verdad_trae_atic_status() {
        let catalog = registry().catalog(Some("atic"), None);
        assert!(ids(&catalog).contains(&"atic.status"));
    }
}
