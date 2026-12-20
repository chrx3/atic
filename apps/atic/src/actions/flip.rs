//! Acciones de Flip (dominio `flip`): leer el tablero y agregarle una nota
//! (fase F2b de `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! El tablero es el mismo `notes/atic-tablero/note.json` de siempre, leído y
//! escrito por `flip_board`: aquí solo se nombra, se agrupa por página y se
//! valida la entrada. La escritura queda bloqueada con Flip abierto: la
//! vista guarda su copia en memoria al autoguardar y pisaría la nota (es lo
//! que ya advierte `append_image_page` para «Enviar a Flip»). Al abrirlo de
//! nuevo, la nota agregada por aquí ya está en el archivo y se ve.

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::flip_board::{self, Block, Body};

/// El motivo de «no se puede escribir ahora», con el tablero abierto.
const ABIERTO: &str = "Flip está abierto ahora: cierra el tablero para agregar la nota con una acción, o lo que escribas desde fuera lo pisa la vista al guardar.";

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "flip.list",
            title: "Ver el tablero de Flip",
            description: "Lista las páginas del tablero de Flip (el papel continuo de 1200×900 que se da vuelta con el flip): cada página trae su índice («index», 0 es la primera), un «summary» con la primera línea con texto, los bloques de texto («texts» con id y text), las listas de casillas («checks» con id e items de text/done), las imágenes (id, asset, width, height), cuántos bloques y trazos de tinta hay («blocks», «strokes»). «page» es opcional: trae solo esa página (una que todavía no existe da la lista vacía). Lee lo guardado en el archivo en disco: si Flip está abierto, puede faltar lo último que se escribió y todavía no se autoguardó. Úsala antes de flip.add_note para ver qué hay y en qué página cae.",
            input: json!({
                "type": "object",
                "properties": {
                    "page": { "type": "integer", "description": "La página que quieres (0 es la primera). Sin él vienen todas" },
                },
            }),
            risk: Risk::Read,
            available: always_available,
            run: list,
        },
        Action {
            id: "flip.add_note",
            title: "Agregar una nota al tablero",
            description: "Agrega una nota de texto al tablero de Flip y la deja guardada en su archivo: se ve la próxima vez que abras el tablero. «text» es la nota tal cual (puede traer saltos de línea). «page» es opcional (0 es la primera): sin él va a la última página, debajo de lo que ya hay, y si está llena, a una nueva. La nota queda en una caja nueva a la izquierda de su página, bajo los bloques existentes; no mueve ni cambia nada de lo que ya está. Con Flip abierto no está disponible y lo dice: la vista pisaría lo escrito desde fuera al guardar. Devuelve el «id» de la nota y su «page». Úsala para dejarle un recordatorio o un acuerdo en el tablero sin abrir Flip.",
            input: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "El texto de la nota, tal cual quedará en el tablero" },
                    "page": { "type": "integer", "description": "La página donde va (0 es la primera). Sin él, la última con espacio" },
                },
                "required": ["text"],
            }),
            risk: Risk::Act,
            available: cerrado,
            run: add_note,
        },
    ]
}

/// Solo se escribe con el tablero cerrado (ver la nota del módulo).
fn cerrado() -> Result<(), String> {
    if flip_board::board_open() {
        Err(ABIERTO.to_string())
    } else {
        Ok(())
    }
}

fn list(input: Value, _: &Requester) -> Result<Value, String> {
    let page = page_de(&input)?;
    Ok(list_json(&flip_board::load_blocks(), page))
}

fn add_note(input: Value, _: &Requester) -> Result<Value, String> {
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "falta «text»".to_string())?;
    if text.trim().is_empty() {
        return Err("La nota está vacía: escribe el texto que quieres poner en el tablero.".to_string());
    }
    let (id, page) = flip_board::append_text_note(text, page_de(&input)?)?;
    Ok(json!({ "id": id, "page": page }))
}

/// «page» si viene (un índice no negativo); si no viene, `None`. Puro.
fn page_de(input: &Value) -> Result<Option<usize>, String> {
    match input.get("page") {
        None => Ok(None),
        Some(raw) => {
            let page = raw.as_i64().ok_or_else(|| "«page» debe ser un número entero de página (0 es la primera).".to_string())?;
            usize::try_from(page).map(Some).map_err(|_| "«page» no puede ser negativo: 0 es la primera página.".to_string())
        }
    }
}

/// Las páginas como JSON, agrupando cada bloque en la página de su centro,
/// como hace el resto del tablero. Puro a propósito, para probarlo sin
/// tocar el archivo.
fn list_json(blocks: &[Block], page: Option<usize>) -> Value {
    let count = flip_board::pages_for(blocks).max(1);
    let indices: Vec<usize> = match page {
        Some(page) if page < count => vec![page],
        Some(_) => Vec::new(),
        None => (0..count).collect(),
    };
    let pages: Vec<Value> = indices.iter().map(|index| page_json(blocks, *index)).collect();
    json!({ "pages": pages })
}

fn page_json(blocks: &[Block], index: usize) -> Value {
    let mut texts = Vec::new();
    let mut checks = Vec::new();
    let mut images = Vec::new();
    let mut summary = String::new();
    for block in blocks.iter().filter(|block| flip_board::page_of(block.x, block.w) == index) {
        match &block.body {
            Body::Text { body } => {
                if summary.is_empty() {
                    summary = body.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().to_string();
                }
                texts.push(json!({ "id": block.id, "text": body }));
            }
            Body::Check { items } => {
                if summary.is_empty() {
                    summary = items.iter().map(|item| item.text.trim()).find(|text| !text.is_empty()).unwrap_or_default().to_string();
                }
                checks.push(json!({
                    "id": block.id,
                    "items": items.iter().map(|item| json!({ "text": item.text, "done": item.done })).collect::<Vec<_>>(),
                }));
            }
            Body::Image { asset, width, height } => {
                images.push(json!({ "id": block.id, "asset": asset, "width": width, "height": height }));
            }
            Body::Ink { .. } => {}
        }
    }
    let (objects, strokes) = flip_board::page_content(blocks, index);
    json!({
        "index": index,
        "summary": summary,
        "texts": texts,
        "checks": checks,
        "images": images,
        "blocks": objects,
        "strokes": strokes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flip_board::{Item, Stroke, PAGE_W};

    fn block(id: &str, x: f32, y: f32, body: Body) -> Block {
        Block { id: id.into(), x, y, w: 200.0, h: 80.0, body }
    }

    #[test]
    fn las_dos_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(ids, vec![("flip.list", Risk::Read), ("flip.add_note", Risk::Act)]);
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[1].input["required"], json!(["text"]));
    }

    #[test]
    fn la_pagina_se_valida() {
        assert_eq!(page_de(&json!({})).unwrap(), None);
        assert_eq!(page_de(&json!({ "page": 0 })).unwrap(), Some(0));
        assert_eq!(page_de(&json!({ "page": 3 })).unwrap(), Some(3));
        assert!(page_de(&json!({ "page": -1 })).unwrap_err().contains("negativo"));
        assert!(page_de(&json!({ "page": "1" })).is_err());
        assert!(page_de(&json!({ "page": 1.5 })).is_err());
    }

    #[test]
    fn el_listado_agrupa_por_pagina_y_resume() {
        let blocks = vec![
            block("t1", 40.0, 40.0, Body::Text { body: "Primera nota\ncon detalle".into() }),
            block(
                "c1",
                PAGE_W + 40.0,
                40.0,
                Body::Check {
                    items: vec![
                        Item { id: "a".into(), text: "Comprar pan".into(), done: true },
                        Item { id: "b".into(), text: "Llamar a Ana".into(), done: false },
                    ],
                },
            ),
            block("i1", 40.0, 200.0, Body::Image { asset: "foto.png".into(), width: 800, height: 600 }),
            Block {
                id: "ink".into(),
                x: 0.0,
                y: 300.0,
                w: PAGE_W,
                h: PAGE_H_FOR_TEST,
                body: Body::Ink {
                    strokes: vec![Stroke { color: "#e5483f".into(), width: 2.6, points: vec![[10.0, 310.0], [100.0, 320.0]] }],
                    height: 0,
                },
            },
        ];
        let all = list_json(&blocks, None);
        let pages = all["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0]["index"], json!(0));
        assert_eq!(pages[0]["summary"], json!("Primera nota"));
        assert_eq!(pages[0]["texts"], json!([{ "id": "t1", "text": "Primera nota\ncon detalle" }]));
        assert_eq!(pages[0]["images"], json!([{ "id": "i1", "asset": "foto.png", "width": 800, "height": 600 }]));
        assert_eq!(pages[0]["blocks"], json!(2));
        assert_eq!(pages[0]["strokes"], json!(1));
        assert_eq!(pages[1]["index"], json!(1));
        assert_eq!(pages[1]["summary"], json!("Comprar pan"));
        assert_eq!(
            pages[1]["checks"],
            json!([{ "id": "c1", "items": [{ "text": "Comprar pan", "done": true }, { "text": "Llamar a Ana", "done": false }] }])
        );
        assert_eq!(pages[1]["blocks"], json!(1));

        // Una página pedida: solo esa. Una que no existe todavía: ninguna.
        let one = list_json(&blocks, Some(1));
        assert_eq!(one["pages"].as_array().unwrap().len(), 1);
        assert_eq!(one["pages"][0]["index"], json!(1));
        assert!(list_json(&blocks, Some(9))["pages"].as_array().unwrap().is_empty());

        // Tablero vacío: una página en blanco, sin bloques.
        let empty = list_json(&[], None);
        let pages = empty["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["index"], json!(0));
        assert_eq!(pages[0]["summary"], json!(""));
        assert_eq!(pages[0]["blocks"], json!(0));
        assert!(pages[0]["texts"].as_array().unwrap().is_empty());
    }

    /// Alto del bloque de tinta de la prueba (el papel entero).
    const PAGE_H_FOR_TEST: f32 = 900.0;
}
