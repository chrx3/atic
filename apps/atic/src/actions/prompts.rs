//! Acciones de los prompts propios (dominio `prompts`): listar los de
//! dictado y resumen y crear o cambiar uno. Detrás va `crate::prompts`,
//! que guarda todo en `prompts.json` con escritura atómica y un candado
//! por operación (releer, cambiar, guardar), así una acción y el editor
//! nunca se pisan. Los prompts de Atic no se guardan y no salen aquí: solo
//! los propios, con el `active_dictation` que va elegido para dictar.

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::prompts::{self, Kind, Saved};

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "prompts.list",
            title: "Listar prompts propios",
            description: "Lista los prompts que la persona guardó como propios, cada uno con id, kind, name y text. «kind» filtra por «dictation» (el vocabulario e idioma del dictado) o «summary» (las instrucciones del resumen); sin «kind» vienen los dos grupos, primero los de dictado. La respuesta trae además «active_dictation»: el id del prompt de dictado elegido ahora, o null si se usa el de Atic. Los prompts de Atic no se guardan y no salen en la lista. Es solo lectura.",
            input: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["dictation", "summary"], "description": "Filtra por clase: «dictation» o «summary» (sin esto vienen los dos grupos)" },
                },
            }),
            risk: Risk::Read,
            available: always_available,
            run: list,
        },
        Action {
            id: "prompts.save",
            title: "Guardar un prompt propio",
            description: "Crea un prompt propio nuevo o cambia el nombre y el texto de uno que ya existe. Sin «id» crea uno nuevo de la clase «kind» («dictation» o «summary») y devuelve su id; con «id» (de prompts.list) actualiza ese mismo prompt, y «kind» tiene que coincidir con el suyo. «name» vacío crea con nombre automático («Mi prompt N») y al actualizar deja el nombre que ya tenía. «text» es el prompt tal cual queda. Devuelve id, name y kind de lo que quedó guardado. No cambia cuál prompt va elegido para dictar: eso se elige en el editor de prompts.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de un prompt propio (de prompts.list) para actualizarlo; sin «id» se crea uno nuevo" },
                    "kind": { "type": "string", "enum": ["dictation", "summary"], "description": "La clase del prompt: «dictation» o «summary»" },
                    "name": { "type": "string", "description": "El nombre a mostrar (vacío: uno automático al crear, el mismo al actualizar)" },
                    "text": { "type": "string", "description": "El prompt tal cual quedará guardado" },
                },
                "required": ["kind", "name", "text"],
            }),
            risk: Risk::Act,
            available: hay_datos,
            run: save,
        },
    ]
}

/// Si Atic sabe dónde guardar los prompts: sin su carpeta de datos, una
/// escritura no quedaría en ninguna parte y la acción mentiría.
fn hay_datos() -> Result<(), String> {
    if crate::paths::data_dir().is_some() {
        Ok(())
    } else {
        Err("Atic no encuentra su carpeta de datos en este equipo, así que no puede guardar los prompts.".to_string())
    }
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la acción
/// no confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// La clase pedida en la entrada, si viene. Puro a propósito.
fn kind_de(input: &Value) -> Result<Option<Kind>, String> {
    match input.get("kind").and_then(Value::as_str) {
        None => Ok(None),
        Some("dictation") => Ok(Some(Kind::Dictation)),
        Some("summary") => Ok(Some(Kind::Summary)),
        Some(other) => Err(format!("«kind» debe ser «dictation» o «summary» (llegó «{other}»).")),
    }
}

/// La clase como texto para la respuesta. Puro a propósito.
fn kind_str(kind: Kind) -> &'static str {
    match kind {
        Kind::Dictation => "dictation",
        Kind::Summary => "summary",
    }
}

/// Un prompt propio como JSON. Puro a propósito.
fn prompt_json(prompt: &Saved) -> Value {
    json!({
        "id": prompt.id,
        "kind": kind_str(prompt.kind),
        "name": prompt.name,
        "text": prompt.text,
    })
}

/// La lista pedida con el dictado elegido ahora. Puro a propósito.
fn list_json(lista: &[Saved], active: Option<&str>) -> Value {
    json!({
        "prompts": lista.iter().map(prompt_json).collect::<Vec<_>>(),
        "active_dictation": active,
    })
}

fn list(input: Value, _: &Requester) -> Result<Value, String> {
    let kind = kind_de(&input)?;
    let lista = match kind {
        Some(kind) => prompts::saved(kind),
        None => {
            let mut todos = prompts::saved(Kind::Dictation);
            todos.extend(prompts::saved(Kind::Summary));
            todos
        }
    };
    let active = prompts::active_dictation().map(|prompt| prompt.id);
    Ok(list_json(&lista, active.as_deref()))
}

fn save(input: Value, _: &Requester) -> Result<Value, String> {
    let kind = kind_de(&input)?.ok_or_else(|| "falta «kind» («dictation» o «summary»).".to_string())?;
    let name = campo(&input, "name")?.trim().to_string();
    let text = campo(&input, "text")?;
    if text.trim().is_empty() {
        return Err("El texto del prompt está vacío: escribe las instrucciones que debe recibir.".to_string());
    }
    let id = input.get("id").and_then(Value::as_str).map(str::trim).filter(|id| !id.is_empty());
    let guardado = match id {
        Some(id) => {
            let existing = prompts::get(id).ok_or_else(|| {
                format!("No hay un prompt propio con id «{id}»: pide prompts.list para ver los que hay y sus ids.")
            })?;
            if existing.kind != kind {
                return Err(format!(
                    "El prompt «{id}» es de tipo «{}», no «{}»: manda el «kind» que ya tiene o créalo sin «id».",
                    kind_str(existing.kind),
                    kind_str(kind)
                ));
            }
            prompts::update(id, &name, &text);
            prompts::get(id).ok_or_else(|| "El prompt se guardó, pero no se pudo releer.".to_string())?
        }
        None => prompts::add(kind, &name, &text),
    };
    Ok(json!({ "id": guardado.id, "name": guardado.name, "kind": kind_str(guardado.kind) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(id: &str, kind: Kind, name: &str, text: &str) -> Saved {
        Saved { id: id.into(), kind, name: name.into(), text: text.into() }
    }

    #[test]
    fn las_dos_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(ids, vec![("prompts.list", Risk::Read), ("prompts.save", Risk::Act)]);
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[0].input["properties"]["kind"]["enum"], json!(["dictation", "summary"]));
        assert_eq!(actions[1].input["required"], json!(["kind", "name", "text"]));
    }

    #[test]
    fn la_clase_se_lee_y_se_nombra() {
        assert_eq!(kind_de(&json!({})).unwrap(), None);
        assert_eq!(kind_de(&json!({ "kind": "dictation" })).unwrap(), Some(Kind::Dictation));
        assert_eq!(kind_de(&json!({ "kind": "summary" })).unwrap(), Some(Kind::Summary));
        assert!(kind_de(&json!({ "kind": "resumen" })).is_err());
        assert_eq!(kind_str(Kind::Dictation), "dictation");
        assert_eq!(kind_str(Kind::Summary), "summary");
    }

    #[test]
    fn la_lista_lleva_el_dictado_activo() {
        let lista = vec![
            saved("dict-1", Kind::Dictation, "Con nombres", "Nombres: Ana, Jorge."),
            saved("sum-1", Kind::Summary, "Corto", "Resume en tres líneas."),
        ];
        let out = list_json(&lista, Some("dict-1"));
        assert_eq!(out["active_dictation"], json!("dict-1"));
        let prompts = out["prompts"].as_array().unwrap();
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0]["kind"], json!("dictation"));
        assert_eq!(prompts[1]["kind"], json!("summary"));
        assert_eq!(prompts[1]["text"], json!("Resume en tres líneas."));
        // Sin dictado propio elegido: null, no un texto vacío.
        assert_eq!(list_json(&lista, None)["active_dictation"], Value::Null);
    }
}
