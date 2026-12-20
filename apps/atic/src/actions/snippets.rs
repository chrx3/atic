//! Acciones de los fragmentos de Textos (dominio `snippets`): listar los
//! guardados y leer el cuerpo de uno. Los secretos nunca salen por la
//! versión de lectura: `snippets.get` rechaza los fragmentos que parecen
//! guardar uno, y el cuerpo tal cual solo sale por `snippets.get_secret`,
//! que pregunta siempre. Todo lo demás (vista previa, nombres y la
//! búsqueda) pasa por `secrets::mask`, como clipboard.
//!
//! Detrás van `snippets::stored_snippets` (los de Atic más los creados
//! desde el portapapeles en este equipo, sin los de prueba de la pantalla)
//! y los criterios de `snippets.rs` para secreto, variables y vista previa.
//! El cuerpo se devuelve tal cual quedó guardado: las variables (`{fecha}`,
//! `{hora}`…) se expanden al pegar desde Textos, no aquí.

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::secrets;
use crate::snippets::{snippet_has_vars, snippet_preview, snippet_secret, stored_snippets, Stored};

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "snippets.list",
            title: "Listar fragmentos",
            description: "Lista los fragmentos guardados en Textos (los de Atic y los guardados desde el portapapeles en este equipo; los del tablero Flip no salen aquí), del más reciente al más viejo. Cada uno trae id, name (con los secretos enmascarados si los hubiera), aliases, preview (una línea del cuerpo, también enmascarada), secret (si el cuerpo parece guardar una clave o un token) y has_vars (si usa variables como {fecha} o {portapapeles}). «query» filtra por palabras del nombre, los alias o el cuerpo, sin tildes ni mayúsculas; el valor de un secreto no se encuentra buscándolo. Es solo lectura. Úsala para saber qué fragmentos hay y sacar el id que usan snippets.get y snippets.get_secret.",
            input: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Palabras a buscar en nombre, alias y cuerpo (opcional)" },
                },
            }),
            risk: Risk::Read,
            available: always_available,
            run: list,
        },
        Action {
            id: "snippets.get",
            title: "Leer un fragmento",
            description: "Trae el cuerpo tal cual quedó guardado de un fragmento (con «id» de snippets.list), más su nombre, si parece un secreto (secret) y si usa variables (has_vars). Si el fragmento parece contener un secreto, esta acción lo rechaza con un error claro y no entrega nada: para ese caso está snippets.get_secret, que le pide confirmación al usuario. Las variables ({fecha}, {hora}, {portapapeles}) vienen sin expandir, como están guardadas, porque al pegarlas las expande Textos.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id del fragmento (de snippets.list)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Read,
            available: always_available,
            run: get,
        },
        Action {
            id: "snippets.get_secret",
            title: "Leer un fragmento con secreto",
            description: "Igual que snippets.get, pero también entrega los fragmentos que parecen contener un secreto (una clave, un token): el cuerpo sale tal cual, sin enmascarar. Como puede exponer credenciales, esta acción siempre le pide confirmación al usuario antes de correr. Úsala solo cuando el usuario te pide el contenido de un fragmento que snippets.list marcó con secret: true, sabiendo que va a ver la pregunta.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id del fragmento (de snippets.list)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Sensitive,
            available: always_available,
            run: get_secret,
        },
    ]
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la acción
/// no confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// El id de la entrada, recortado y no vacío.
fn id_de(input: &Value) -> Result<String, String> {
    let id = campo(input, "id")?.trim().to_string();
    if id.is_empty() {
        return Err("«id» está vacío: usa el de snippets.list.".to_string());
    }
    Ok(id)
}

/// Si un fragmento coincide con `query`: todas sus palabras (plegadas, sin
/// tildes) en el nombre, algún alias o el cuerpo enmascarado. Sin palabras
/// que buscar, coinciden todos. Puro a propósito.
fn coincide(stored: &Stored, query: &str) -> bool {
    let folded = crate::clipboard::fold(query);
    let tokens: Vec<&str> = folded.split_whitespace().collect();
    if tokens.is_empty() {
        return true;
    }
    // Todo enmascarado, como lo muestra `list_json`: buscar no debe servir para tantear una clave.
    let (masked, _) = secrets::mask(&stored.body);
    let mut hay = crate::clipboard::fold(&secrets::mask(&stored.name).0);
    hay.push(' ');
    hay.push_str(&crate::clipboard::fold(&masked));
    for alias in &stored.aliases {
        hay.push(' ');
        hay.push_str(&crate::clipboard::fold(&secrets::mask(alias).0));
    }
    tokens.iter().all(|token| hay.contains(token))
}

/// Un fragmento como JSON para la lista, con el texto enmascarado. Puro a propósito.
fn list_json(stored: &Stored) -> Value {
    json!({
        "id": stored.id,
        "name": secrets::mask(&stored.name).0,
        "aliases": stored.aliases.iter().map(|alias| secrets::mask(alias).0).collect::<Vec<_>>(),
        "preview": snippet_preview(&stored.body),
        "secret": snippet_secret(&stored.body),
        "has_vars": snippet_has_vars(&stored.body),
    })
}

fn list(input: Value, _: &Requester) -> Result<Value, String> {
    let query = input.get("query").and_then(Value::as_str).unwrap_or("");
    let items: Vec<Value> = stored_snippets().iter().filter(|stored| coincide(stored, query)).map(list_json).collect();
    Ok(json!({ "items": items, "total": items.len() }))
}

/// El fragmento pedido como JSON. Con `secreto_permitido` en false (la
/// acción de lectura), un cuerpo con secreto se rechaza sin entregar nada.
fn obtener(input: &Value, secreto_permitido: bool) -> Result<Value, String> {
    let id = id_de(input)?;
    let Some(stored) = stored_snippets().into_iter().find(|stored| stored.id == id) else {
        return Err(format!("No hay un fragmento con id «{id}»: pide snippets.list para ver los que hay y sus ids."));
    };
    let secret = snippet_secret(&stored.body);
    if secret && !secreto_permitido {
        return Err(format!(
            "El fragmento «{id}» parece contener un secreto y no se entrega por snippets.get: usa snippets.get_secret, que le pide confirmación al usuario."
        ));
    }
    Ok(json!({
        "id": stored.id,
        "name": secrets::mask(&stored.name).0,
        "body": stored.body,
        "secret": secret,
        "has_vars": snippet_has_vars(&stored.body),
    }))
}

fn get(input: Value, _: &Requester) -> Result<Value, String> {
    obtener(&input, false)
}

fn get_secret(input: Value, _: &Requester) -> Result<Value, String> {
    obtener(&input, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(id: &str, name: &str, body: &str, aliases: &[&str]) -> Stored {
        Stored {
            id: id.into(),
            name: name.into(),
            body: body.into(),
            aliases: aliases.iter().map(|alias| alias.to_string()).collect(),
            updated_at_ms: 0,
        }
    }

    #[test]
    fn las_tres_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![("snippets.list", Risk::Read), ("snippets.get", Risk::Read), ("snippets.get_secret", Risk::Sensitive)]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[1].input["required"], json!(["id"]));
        assert_eq!(actions[2].input["required"], json!(["id"]));
    }

    #[test]
    fn la_lista_enmascara_y_marca_los_secretos() {
        let plain = stored("saludo", "Saludo", "Hola, ¿cómo están?", &["hola"]);
        let out = list_json(&plain);
        assert_eq!(out["id"], json!("saludo"));
        assert_eq!(out["name"], json!("Saludo"));
        assert_eq!(out["preview"], json!("Hola, ¿cómo están?"));
        assert_eq!(out["secret"], json!(false));
        assert_eq!(out["has_vars"], json!(false));

        let secret = stored("clave", "Llave API_KEY=Xk29fj2Lq0", "API_KEY=Xk29fj2Lq0 y {portapapeles}", &[]);
        let out = list_json(&secret);
        assert_eq!(out["secret"], json!(true));
        assert_eq!(out["has_vars"], json!(true));
        assert!(!out["name"].as_str().unwrap().contains("Xk29fj2Lq0"), "{out}");
        assert!(!out["preview"].as_str().unwrap().contains("Xk29fj2Lq0"), "{out}");
    }

    #[test]
    fn la_busqueda_ignora_tildes_y_no_encuentra_secretos() {
        let reunion = stored("r1", "Reunión semanal", "El correo va el jueves {fecha}", &["acta"]);
        let secreto = stored("s1", "Credenciales", "API_KEY=Xk29fj2Lq0", &[]);
        assert!(coincide(&reunion, ""));
        assert!(coincide(&reunion, "reunion"));
        assert!(coincide(&reunion, "CORREO jueves"));
        assert!(coincide(&reunion, "acta"));
        assert!(!coincide(&reunion, "proveedor"));
        // El valor del secreto está enmascarado: no se encuentra; el nombre de la clave sí.
        assert!(!coincide(&secreto, "Xk29fj2Lq0"));
        assert!(coincide(&secreto, "api_key"));
    }
}
