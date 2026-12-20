//! Acciones del bloc de Textos (dominio `notes`): leer y escribir la nota
//! que se guarda sola (`scratchpad.json`, el mismo archivo que usa Atic).
//! Detrás van `crate::snippets::load_pad`/`save_pad`, que escriben a un lado
//! y renombran, y el panel de Textos relee lo externo en su próximo dibujo
//! (ver `pad_version` en `snippets.rs`), así que una acción nunca queda
//! pisada por el panel abierto ni al revés, salvo que el panel tenga el
//! bloc sucio a medio teclear en ese instante.

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::snippets::{load_pad, update_pad};

/// Hasta dónde puede crecer el bloc desde una acción: el panel de Textos lo carga entero.
const MAX_PAD_CHARS: usize = 200_000;

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "notes.get",
            title: "Leer el bloc",
            description: "Lee el bloc de Textos tal como quedó guardado: una sola nota larga (el `scratchpad.json` que comparte con Atic) en «body». Si el bloc nunca se escribió, «body» viene vacío. Es solo lectura: no cambia nada. Úsala para ver qué anotó el usuario en el bloc o antes de agregarle texto con notes.set en modo append.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: always_available,
            run: get,
        },
        Action {
            id: "notes.set",
            title: "Escribir el bloc",
            description: "Escribe el bloc de Textos. Con «mode»: «replace» (el defecto) «body» queda tal cual, tal como se manda; con «append» se suma al final de lo que ya hay, con un salto de línea si el texto guardado no termina en uno. Un «body» vacío con «replace» deja el bloc vacío. Devuelve «ok», el modo aplicado y «len» en caracteres de lo que quedó guardado. Úsala para anotar algo en el bloc cuando el usuario te lo pide; ojo: también lo ve Atic, porque es el mismo archivo.",
            input: json!({
                "type": "object",
                "properties": {
                    "body": { "type": "string", "description": "El texto a guardar en el bloc (tal cual, o a agregar al final con mode append)" },
                    "mode": { "type": "string", "enum": ["replace", "append"], "description": "«replace» para reemplazar el bloc entero (por defecto); «append» para agregar al final" },
                },
                "required": ["body"],
            }),
            risk: Risk::Act,
            available: hay_datos,
            run: set,
        },
    ]
}

/// Si Atic sabe dónde guardar el bloc: sin su carpeta de datos, una
/// escritura no quedaría en ninguna parte y la acción mentiría.
fn hay_datos() -> Result<(), String> {
    if crate::paths::atic_data_dir().is_some() {
        Ok(())
    } else {
        Err("Atic no encuentra su carpeta de datos en este equipo, así que no puede guardar el bloc.".to_string())
    }
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la
/// acción no confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// El modo pedido: «replace» si no viene, «append» si así se pidió. Puro a propósito.
fn mode_de(input: &Value) -> Result<&'static str, String> {
    match input.get("mode") {
        None | Some(Value::Null) => Ok("replace"),
        Some(Value::String(mode)) if mode == "replace" => Ok("replace"),
        Some(Value::String(mode)) if mode == "append" => Ok("append"),
        Some(other) => Err(format!("«mode» debe ser «replace» o «append» (llegó {other}).")),
    }
}

/// El bloc ya con `body` aplicado según `mode`. Puro a propósito, para
/// probarlo sin tocar el archivo: en `append` el texto nuevo va en su propia
/// línea cuando lo guardado no termina en salto.
fn nuevo_cuerpo(actual: &str, body: &str, mode: &str) -> Result<String, String> {
    match mode {
        "replace" => Ok(body.to_string()),
        "append" => {
            if actual.is_empty() || actual.ends_with('\n') {
                Ok(format!("{actual}{body}"))
            } else {
                Ok(format!("{actual}\n{body}"))
            }
        }
        other => Err(format!("«mode» debe ser «replace» o «append» (llegó «{other}»).")),
    }
}

fn get(_: Value, _: &Requester) -> Result<Value, String> {
    Ok(json!({ "body": load_pad() }))
}

fn set(input: Value, _: &Requester) -> Result<Value, String> {
    let body = campo(&input, "body")?;
    let mode = mode_de(&input)?;
    let nuevo = update_pad(|actual| {
        let nuevo = nuevo_cuerpo(actual, &body, mode)?;
        if nuevo.chars().count() > MAX_PAD_CHARS {
            return Err(format!(
                "El bloc quedaría con más de {MAX_PAD_CHARS} caracteres: acórtalo o usa «mode»: «replace»."
            ));
        }
        Ok(nuevo)
    })?;
    Ok(json!({ "ok": true, "mode": mode, "len": nuevo.chars().count() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_dos_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(ids, vec![("notes.get", Risk::Read), ("notes.set", Risk::Act)]);
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[1].input["required"], json!(["body"]));
        assert_eq!(actions[1].input["properties"]["mode"]["enum"], json!(["replace", "append"]));
    }

    #[test]
    fn el_modo_es_replace_por_defecto_o_append() {
        assert_eq!(mode_de(&json!({})).unwrap(), "replace");
        assert_eq!(mode_de(&json!({ "mode": "replace" })).unwrap(), "replace");
        assert_eq!(mode_de(&json!({ "mode": "append" })).unwrap(), "append");
        assert!(mode_de(&json!({ "mode": "insert" })).is_err());
        assert!(mode_de(&json!({ "mode": 3 })).is_err());
    }

    #[test]
    fn append_suma_en_su_propia_linea_y_replace_manda() {
        assert_eq!(nuevo_cuerpo("linea uno", "linea dos", "append").unwrap(), "linea uno\nlinea dos");
        assert_eq!(nuevo_cuerpo("linea uno\n", "linea dos", "append").unwrap(), "linea uno\nlinea dos");
        assert_eq!(nuevo_cuerpo("", "linea uno", "append").unwrap(), "linea uno");
        assert_eq!(nuevo_cuerpo("viejo", "", "replace").unwrap(), "");
        assert_eq!(nuevo_cuerpo("viejo", "nuevo", "replace").unwrap(), "nuevo");
        assert_eq!(nuevo_cuerpo("con tildes: contraseña", "", "append").unwrap(), "con tildes: contraseña\n");
        assert!(nuevo_cuerpo("x", "y", "insert").is_err());
    }
}
