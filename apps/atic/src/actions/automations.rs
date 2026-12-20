//! Acciones de Automatizaciones (dominio `automations`): ver, crear, apagar y borrar las reglas
//! «cuando pase X, haz Y» de `automations.json`, y ver los eventos que existen. El motor y el
//! archivo viven en `crate::automations`; aquí solo se nombra, se valida la entrada y se
//! devuelve JSON. Ver `docs/PLAN_ATIC_CONECTADO.md` (F5).

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::automations::{self, NewRule, Rule};
use crate::events;

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "automations.list",
            title: "Listar automatizaciones",
            description: "Lista las automatizaciones («cuando pase X, haz Y») que hay en Atic. Cada una trae id, name, enabled, when (el evento que la dispara), filter (campo → texto que debe contener; null si no tiene), then (action y su input, con plantillas {{payload.campo}}) y last_run (cuándo corrió por última vez, si salió bien y el motivo si falló; null si aún no corre en esta sesión). Los ids de aquí son los que usan automations.set_enabled y automations.remove. Úsala antes de crear una para no repetir una que ya existe.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: always_available,
            run: list,
        },
        Action {
            id: "automations.events",
            title: "Eventos para automatizaciones",
            description: "Lista los eventos que pueden disparar una automatización, con cuándo ocurre cada uno y los campos de su payload (siempre texto). Esos campos sirven para filtrar (automations.add «filter») y para las plantillas {{payload.campo}} del input de la acción. Úsala antes de automations.add para saber qué eventos y campos hay.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: always_available,
            run: events_list,
        },
        Action {
            id: "automations.add",
            title: "Crear una automatización",
            description: "Crea una automatización «cuando pase X, haz Y»: cuando ocurre el evento «when» (ver automations.events) y su payload calza con «filter» (opcional: campo → texto que debe contener, sin importar mayúsculas; todos deben calzar), corre la acción «action» (cualquier acción del catálogo salvo las de automations) con «input». En los textos de «input» se pueden usar plantillas {{payload.campo}} (y {{event}}) que se llenan con el evento, por ejemplo {\"text\": \"{{payload.title}}\\n\\n{{payload.summary}}\"} para phone.send_text. Queda encendida. Corre con los mismos permisos que un agente: una acción sensible pregunta al usuario cada vez, y si la acción falla Atic avisa. Una regla no se dispara con lo que ella misma provoca ni más de 10 veces por minuto. Ejemplo: when «meeting.summarized», action «phone.send_text» para mandar cada resumen al celular. Devuelve la regla creada con su id.",
            input: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Un nombre corto para reconocerla en Ajustes (hasta 80 caracteres)" },
                    "when": { "type": "string", "enum": events::names(), "description": "El evento que la dispara (ver automations.events)" },
                    "filter": { "type": "object", "description": "Opcional: campo del payload → texto que debe contener, p. ej. {\"text\": \"urgente\"}" },
                    "action": { "type": "string", "description": "El id de la acción a correr, p. ej. phone.send_text" },
                    "input": { "type": "object", "description": "La entrada de la acción; los textos admiten plantillas {{payload.campo}}" },
                },
                "required": ["name", "when", "action"],
            }),
            risk: Risk::Act,
            available: automations::storage_ready,
            run: add,
        },
        Action {
            id: "automations.set_enabled",
            title: "Encender o apagar una automatización",
            description: "Enciende («enabled»: true) o apaga («enabled»: false) una automatización sin borrarla. «id» es el de automations.list. Devuelve la regla ya actualizada. Úsala para pausar una regla que molesta o volver a activarla.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de la automatización (de automations.list)" },
                    "enabled": { "type": "boolean", "description": "true para encenderla, false para apagarla" },
                },
                "required": ["id", "enabled"],
            }),
            risk: Risk::Act,
            available: automations::storage_ready,
            run: set_enabled,
        },
        Action {
            id: "automations.remove",
            title: "Borrar una automatización",
            description: "Borra una automatización para siempre. «id» es el de automations.list. Devuelve la regla borrada. Úsala solo cuando el usuario lo pide o la regla ya no aplica; para pausarla, automations.set_enabled.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de la automatización (de automations.list)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Act,
            available: automations::storage_ready,
            run: remove,
        },
    ]
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la acción no
/// confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// El filtro de la entrada: un objeto de campo → texto. Puro a propósito.
fn parse_filter(filter: Option<&Value>) -> Result<BTreeMap<String, String>, String> {
    let Some(filter) = filter.filter(|filter| !filter.is_null()) else {
        return Ok(BTreeMap::new());
    };
    let object = filter.as_object().ok_or("«filter» debe ser un objeto: campo → texto que debe contener.")?;
    object
        .iter()
        .map(|(field, text)| {
            text.as_str()
                .map(|text| (field.clone(), text.to_string()))
                .ok_or_else(|| format!("El filtro de «{field}» debe ser un texto."))
        })
        .collect()
}

/// Una regla como JSON, con cómo le fue la última vez. Puro a propósito.
fn rule_json(rule: &Rule, last_run: Option<&automations::RunNote>) -> Value {
    let filter = if rule.filter.is_empty() { Value::Null } else { json!(rule.filter) };
    let last_run = match last_run {
        Some(note) => {
            let error = if note.ok { Value::Null } else { json!(note.message) };
            json!({ "at_ms": note.at_ms, "ok": note.ok, "error": error })
        }
        None => Value::Null,
    };
    json!({
        "id": rule.id,
        "name": rule.name,
        "enabled": rule.enabled,
        "when": rule.when,
        "filter": filter,
        "then": { "action": rule.then.action, "input": rule.then.input },
        "last_run": last_run,
    })
}

fn list(_: Value, _: &Requester) -> Result<Value, String> {
    let runs = automations::last_runs();
    let rules = automations::list();
    let items: Vec<Value> = rules.iter().map(|rule| rule_json(rule, runs.get(&rule.id))).collect();
    Ok(json!({ "rules": items, "count": items.len() }))
}

fn events_list(_: Value, _: &Requester) -> Result<Value, String> {
    let items: Vec<Value> = events::EVENTS
        .iter()
        .map(|event| {
            let fields: Vec<Value> = event.fields.iter().map(|(name, description)| json!({ "name": name, "description": description })).collect();
            json!({ "name": event.name, "description": event.description, "fields": fields })
        })
        .collect();
    Ok(json!({
        "events": items,
        "templates": "En el input de la acción, escribe {{payload.campo}} (o {{event}}) dentro de un texto y se llena con el evento.",
    }))
}

fn add(input: Value, _: &Requester) -> Result<Value, String> {
    let new = NewRule {
        name: campo(&input, "name")?,
        when: campo(&input, "when")?,
        filter: parse_filter(input.get("filter"))?,
        action: campo(&input, "action")?,
        input: input.get("input").cloned().unwrap_or(Value::Null),
    };
    let rule = automations::add(new)?;
    Ok(rule_json(&rule, None))
}

fn set_enabled(input: Value, _: &Requester) -> Result<Value, String> {
    let enabled = input.get("enabled").and_then(Value::as_bool).ok_or("falta «enabled» (true o false)")?;
    let rule = automations::set_enabled(&campo(&input, "id")?, enabled)?;
    Ok(rule_json(&rule, automations::last_runs().get(&rule.id)))
}

fn remove(input: Value, _: &Requester) -> Result<Value, String> {
    let rule = automations::remove(&campo(&input, "id")?)?;
    Ok(json!({ "id": rule.id, "removed": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_cinco_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("automations.list", Risk::Read),
                ("automations.events", Risk::Read),
                ("automations.add", Risk::Act),
                ("automations.set_enabled", Risk::Act),
                ("automations.remove", Risk::Act),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[2].input["required"], json!(["name", "when", "action"]));
        assert_eq!(actions[2].input["properties"]["when"]["enum"], json!(events::names()));
        assert_eq!(actions[3].input["required"], json!(["id", "enabled"]));
        assert_eq!(actions[4].input["required"], json!(["id"]));
    }

    #[test]
    fn el_filtro_de_la_entrada_es_un_objeto_de_textos() {
        assert!(parse_filter(None).unwrap().is_empty());
        assert!(parse_filter(Some(&Value::Null)).unwrap().is_empty());
        let parsed = parse_filter(Some(&json!({ "text": "urgente", "app": "WhatsApp" }))).unwrap();
        assert_eq!(parsed["text"], "urgente");
        assert_eq!(parsed.len(), 2);
        assert!(parse_filter(Some(&json!("urgente"))).is_err());
        assert!(parse_filter(Some(&json!({ "text": 3 }))).is_err());
    }

    #[test]
    fn una_regla_sale_como_json_con_su_ultimo_resultado() {
        use crate::automations::Then;
        let mut rule = Rule {
            id: "r1".into(),
            name: "Resumen al celular".into(),
            enabled: true,
            when: "meeting.summarized".into(),
            filter: BTreeMap::new(),
            then: Then { action: "phone.send_text".into(), input: json!({ "text": "{{payload.summary}}" }) },
        };
        let plain = rule_json(&rule, None);
        assert_eq!(plain["filter"], Value::Null);
        assert_eq!(plain["last_run"], Value::Null);
        assert_eq!(plain["then"]["action"], json!("phone.send_text"));

        rule.filter.insert("title".into(), "Q4".into());
        let failed = automations::RunNote { at_ms: 5, ok: false, message: "no hay celular conectado".into() };
        let with_run = rule_json(&rule, Some(&failed));
        assert_eq!(with_run["filter"], json!({ "title": "Q4" }));
        assert_eq!(with_run["last_run"], json!({ "at_ms": 5, "ok": false, "error": "no hay celular conectado" }));
        let worked = automations::RunNote { at_ms: 6, ok: true, message: String::new() };
        assert_eq!(rule_json(&rule, Some(&worked))["last_run"]["error"], Value::Null);
    }

    #[test]
    fn los_eventos_salen_con_sus_campos() {
        let out = events_list(json!({}), &Requester::External).unwrap();
        let listed = out["events"].as_array().unwrap();
        assert_eq!(listed.len(), events::EVENTS.len());
        let summarized = listed.iter().find(|event| event["name"] == "meeting.summarized").unwrap();
        assert!(summarized["fields"].as_array().unwrap().iter().any(|field| field["name"] == "summary"));
    }
}
