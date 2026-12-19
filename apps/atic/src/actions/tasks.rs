//! Acciones de Tareas de Textos (dominio `tasks`): ver, agregar, marcar y
//! borrar las tareas de `tasks.json`, las que se escriben a mano y las que
//! llegan solas desde los resúmenes de Reuniones. Detrás va `crate::tasks`,
//! que relee el archivo bajo un candado antes de cada escritura: una acción
//! nunca pisa lo que el panel de Textos (o al revés) haya guardado, y el
//! panel relee lo que una acción agregó en su próximo dibujo.

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::tasks::{Task, Tasks};

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "tasks.list",
            title: "Listar tareas",
            description: "Lista las tareas de Textos (las que se escriben a mano y las que llegan solas desde los resúmenes de Reuniones), pendientes primero y después las hechas. «filter» es «all» (por defecto), «pending» o «done». Cada tarea trae id, text, done, created_ms, done_ms (cuándo se marcó hecha; null si no) y meeting (id y título de la reunión de la que salió; null si se escribió a mano). La respuesta trae además pending (cuántas quedan), done_today y total_today (las de hoy). Úsala para saber qué hay pendiente antes de agregar o cerrar tareas; los ids de aquí son los que usan tasks.toggle y tasks.remove.",
            input: json!({
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "enum": ["all", "pending", "done"], "description": "Qué tareas traer: todas, solo las pendientes o solo las hechas (por defecto «all»)" },
                },
            }),
            risk: Risk::Read,
            available: always_available,
            run: list,
        },
        Action {
            id: "tasks.add",
            title: "Agregar una tarea",
            description: "Agrega una tarea nueva a Textos. «text» es lo que hay que hacer, tal cual quedará en la lista (hasta 1000 caracteres). Devuelve la tarea creada con su id, si quedó pendiente y cuántas pendientes hay en total. Úsala cuando el usuario te pide anotar algo o cuando de una reunión o un resumen sale un pendiente claro.",
            input: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "La tarea, tal como quedará en la lista" },
                },
                "required": ["text"],
            }),
            risk: Risk::Act,
            available: hay_datos,
            run: add,
        },
        Action {
            id: "tasks.toggle",
            title: "Marcar o desmarcar una tarea",
            description: "Marca una tarea como hecha, o la desmarca si ya estaba hecha. «id» es el de tasks.list. Devuelve la tarea ya actualizada, con done y done_ms (cuándo quedó hecha; null si se desmarcó). Úsala para cerrar un pendiente terminado o reabrir uno marcado por error.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "El id de la tarea (de tasks.list)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Act,
            available: hay_datos,
            run: toggle,
        },
        Action {
            id: "tasks.remove",
            title: "Borrar una tarea",
            description: "Borra una tarea de Textos para siempre. «id» es el de tasks.list. Devuelve removed en true y cuántas pendientes quedan. Úsala solo cuando el usuario lo pide o la tarea ya no aplica: desde aquí no se puede deshacer.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "El id de la tarea (de tasks.list)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Act,
            available: hay_datos,
            run: remove,
        },
    ]
}

/// Si Atic sabe dónde guardar las tareas: sin carpeta de datos, una
/// escritura no quedaría en ninguna parte y la acción mentiría.
fn hay_datos() -> Result<(), String> {
    if crate::paths::file("tasks.json").is_some() {
        Ok(())
    } else {
        Err("Atic no encuentra su carpeta de datos en este equipo, así que no puede guardar las tareas.".to_string())
    }
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la acción
/// no confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// El texto de una tarea nueva, tal como quedará: recortado, no vacío y sin
/// pasarse de largo. Puro a propósito, para probarlo sin tocar el archivo.
fn validate_task_text(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("El texto de la tarea está vacío: escribe qué hay que hacer.".to_string());
    }
    if text.chars().count() > 1000 {
        return Err("El texto de la tarea es demasiado largo (hasta 1000 caracteres).".to_string());
    }
    Ok(text.to_string())
}

/// El id de la entrada: el entero de una tarea, nunca negativo. Puro a propósito.
fn id_de(input: &Value) -> Result<u64, String> {
    match input.get("id").and_then(Value::as_i64) {
        Some(n) if n >= 0 => Ok(n as u64),
        _ => Err("«id» debe ser el número de una tarea, de tasks.list.".to_string()),
    }
}

fn no_existe(id: u64) -> String {
    format!("No hay una tarea con id {id}: pide tasks.list para ver las que hay y sus ids.")
}

/// Una tarea como JSON. Puro a propósito.
fn task_json(task: &Task) -> Value {
    json!({
        "id": task.id,
        "text": task.text,
        "done": task.done,
        "created_ms": task.created_ms,
        "done_ms": task.done_ms.map(Value::from).unwrap_or(Value::Null),
        "meeting": match &task.meeting {
            Some((id, title)) => json!({ "id": id, "title": title }),
            None => Value::Null,
        },
    })
}

/// Las tareas pedidas por `filter` como JSON, con sus conteos. Puro a
/// propósito: recibe las tareas ya cargadas.
fn list_json(tasks: &Tasks, filter: &str) -> Value {
    let items: Vec<Value> = tasks
        .ordered()
        .into_iter()
        .filter(|task| match filter {
            "pending" => !task.done,
            "done" => task.done,
            _ => true,
        })
        .map(task_json)
        .collect();
    let (done_today, total_today) = tasks.today();
    json!({
        "items": items,
        "filter": filter,
        "pending": tasks.pending(),
        "done_today": done_today,
        "total_today": total_today,
        "total": tasks.items.len(),
    })
}

fn list(input: Value, _: &Requester) -> Result<Value, String> {
    let filter = input.get("filter").and_then(Value::as_str).unwrap_or("all");
    if !matches!(filter, "all" | "pending" | "done") {
        return Err(format!("«filter» no es «all», «pending» ni «done»: «{filter}»."));
    }
    Ok(list_json(&Tasks::load(), filter))
}

fn add(input: Value, _: &Requester) -> Result<Value, String> {
    let text = validate_task_text(&campo(&input, "text")?)?;
    let mut tasks = Tasks::load();
    let created = tasks.add(&text).ok_or_else(|| "El texto de la tarea está vacío: escribe qué hay que hacer.".to_string())?;
    Ok(json!({
        "id": created.id,
        "text": created.text,
        "done": created.done,
        "pending": tasks.pending(),
    }))
}

fn toggle(input: Value, _: &Requester) -> Result<Value, String> {
    let id = id_de(&input)?;
    let mut tasks = Tasks::load();
    let toggled = tasks.toggle(id).ok_or_else(|| no_existe(id))?;
    Ok(json!({
        "id": toggled.id,
        "text": toggled.text,
        "done": toggled.done,
        "done_ms": toggled.done_ms.map(Value::from).unwrap_or(Value::Null),
        "pending": tasks.pending(),
    }))
}

fn remove(input: Value, _: &Requester) -> Result<Value, String> {
    let id = id_de(&input)?;
    let mut tasks = Tasks::load();
    if !tasks.remove(id) {
        return Err(no_existe(id));
    }
    Ok(json!({ "id": id, "removed": true, "pending": tasks.pending() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, text: &str, done: bool) -> Task {
        let now = chrono::Utc::now().timestamp_millis();
        Task {
            id,
            text: text.into(),
            done,
            created_ms: now,
            meeting: None,
            done_ms: done.then_some(now),
        }
    }

    #[test]
    fn las_cuatro_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("tasks.list", Risk::Read),
                ("tasks.add", Risk::Act),
                ("tasks.toggle", Risk::Act),
                ("tasks.remove", Risk::Act),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[0].input["properties"]["filter"]["enum"], json!(["all", "pending", "done"]));
        assert_eq!(actions[1].input["required"], json!(["text"]));
        assert_eq!(actions[2].input["required"], json!(["id"]));
        assert_eq!(actions[3].input["required"], json!(["id"]));
    }

    #[test]
    fn el_texto_se_recorta_y_tiene_tope() {
        assert_eq!(validate_task_text("  Enviar el acta  ").unwrap(), "Enviar el acta");
        assert!(validate_task_text("").is_err());
        assert!(validate_task_text("   ").is_err());
        assert!(validate_task_text(&"x".repeat(1000)).is_ok());
        assert!(validate_task_text(&"x".repeat(1001)).is_err());
        // El tope cuenta caracteres, no bytes: las tildes y eñes caben igual.
        assert!(validate_task_text(&"á".repeat(1000)).is_ok());
    }

    #[test]
    fn el_id_tiene_que_ser_un_entero_no_negativo() {
        assert_eq!(id_de(&json!({ "id": 7 })).unwrap(), 7);
        assert_eq!(id_de(&json!({ "id": 0 })).unwrap(), 0);
        for input in [json!({}), json!({ "id": -1 }), json!({ "id": 1.5 }), json!({ "id": "7" })] {
            assert!(id_de(&input).is_err(), "{input}");
        }
    }

    #[test]
    fn la_lista_filtra_y_cuenta() {
        let now = chrono::Utc::now().timestamp_millis();
        let mut primera = task(1, "Primera", true);
        primera.created_ms = now - 3000;
        let mut segunda = task(2, "Segunda", false);
        segunda.created_ms = now - 2000;
        let mut from_meeting = task(3, "Enviar el acta", false);
        from_meeting.meeting = Some(("r1".into(), "Planificación Q4".into()));
        from_meeting.created_ms = now - 1000;
        let mut tasks = Tasks::default();
        tasks.items = vec![primera, segunda, from_meeting];

        let all = list_json(&tasks, "all");
        assert_eq!(all["total"], json!(3));
        assert_eq!(all["pending"], json!(2));
        assert_eq!(all["done_today"], json!(1));
        assert_eq!(all["total_today"], json!(3));
        let items = all["items"].as_array().unwrap();
        // Pendientes primero (la más nueva arriba), hechas al final.
        let texts: Vec<&str> = items.iter().map(|item| item["text"].as_str().unwrap()).collect();
        assert_eq!(texts, ["Enviar el acta", "Segunda", "Primera"]);
        assert_eq!(items[0]["meeting"], json!({ "id": "r1", "title": "Planificación Q4" }));
        assert_eq!(items[0]["done_ms"], Value::Null);
        assert_eq!(items[2]["done"], json!(true));
        assert!(items[2]["done_ms"].as_i64().is_some());

        let pending = list_json(&tasks, "pending");
        assert_eq!(pending["items"].as_array().unwrap().len(), 2);
        assert!(pending["items"].as_array().unwrap().iter().all(|item| item["done"] == json!(false)));
        let done = list_json(&tasks, "done");
        assert_eq!(done["items"].as_array().unwrap().len(), 1);
        assert_eq!(done["items"][0]["text"], json!("Primera"));
        // Sin filtro reconocido: todo (la acción valida antes de llegar aquí).
        assert_eq!(list_json(&tasks, "otra").as_object().unwrap()["items"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn una_tarea_a_mano_sale_sin_reunion_ni_fecha_de_cierre() {
        let out = task_json(&task(9, "Llamar a Ana", false));
        assert_eq!(out["id"], json!(9));
        assert_eq!(out["meeting"], Value::Null);
        assert_eq!(out["done_ms"], Value::Null);
        assert!(!no_existe(9).is_empty());
    }
}
