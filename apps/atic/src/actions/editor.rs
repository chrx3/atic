//! Acciones del editor de grabaciones (dominio `editor`): ver y editar la grabación abierta en el
//! editor de la pill (fase F2 de `docs/PLAN_ATIC_CONECTADO.md`; contrato en `docs/EDITOR_AGENTE.md`).
//!
//! Envuelven `recording_editor::agent_bridge::call`, el mismo enrutador del puente TCP que usan las
//! herramientas `atic_editor_*` de `atic-mcp` (siguen vivas por ahora), pero sin pasar por el
//! socket. Corren en el hilo de la conexión del hub: el puente le pasa el pedido al editor, que
//! vive en el hilo de GPUI, y espera su respuesta por un canal con tiempo límite (la ventana no se
//! traba). Solo hay editor en macOS.

use serde_json::{json, Value};

use super::{Action, Requester, Risk};
use crate::recording_editor::agent_bridge::{self, Answer, Fault};

/// Lo que espera la transcripción o la exportación antes de contestar «sigue corriendo»: el hub
/// aguanta ~40 s por acción, y el puente por defecto esperaría 45 s.
const DEFAULT_WAIT_S: u64 = 30;
const MAX_WAIT_S: u64 = 35;

pub(super) fn actions() -> Vec<Action> {
    let video = json!({ "type": "string", "description": "Ruta de la grabación (la que da editor.list). Sin ella, el editor que tuvo el foco al último" });
    vec![
        Action {
            id: "editor.list",
            title: "Ver las grabaciones abiertas en el editor",
            description: "Lista las grabaciones abiertas en el editor de Atic: video (ruta), title, duration (s) y focused. Llámala primero para saber qué se puede editar; el resto de editor.* acepta «video» con una de esas rutas y, sin él, usa el editor que tuvo el foco al último. Sin ninguna abierta devuelve la lista vacía. Solo macOS.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: editor_available,
            run: list,
        },
        Action {
            id: "editor.state",
            title: "Estado del proyecto del editor",
            description: "Estado del proyecto en el editor: duración, tamaño, cabezal, selección y qué contiene (recorte, cortes, zooms, textos, velocidades, difuminados, estilo, cursor, exportación) con ÍNDICES —los que usan las operaciones update y remove de editor.edit—, el tiempo resultante tras cortes y velocidades, can_undo/can_redo y el estado de la exportación y de la transcripción. Todos los tiempos son segundos del video original. Léelo antes de editar y después para comprobar el resultado. Necesita una grabación abierta en el editor.",
            input: json!({ "type": "object", "properties": { "video": video } }),
            risk: Risk::Read,
            available: editor_available,
            run: state,
        },
        Action {
            id: "editor.frames",
            title: "Ver cuadros de la grabación",
            description: "VER el video: devuelve cuadros como imágenes JPEG, cada una con su tiempo («images»: mime, data en base64 y caption; un cliente MCP las recibe como imágenes, no como texto). Pide «times» (hasta 8 instantes) o bien «start», «end» y «count» (hasta 8 cuadros repartidos en ese tramo). «height» en px (240–720, por defecto 480). Son cuadros del video original, sin zoom, textos ni fondo del editor. Los tiempos son segundos del video original. Úsala antes de decidir cortes, zooms o textos, y después de editar para comprobar.",
            input: json!({
                "type": "object",
                "properties": {
                    "video": video,
                    "times": { "type": "array", "items": { "type": "number" }, "description": "Instantes a mirar, en segundos del video original (hasta 8). Alternativa a start/end/count" },
                    "start": { "type": "number", "description": "Inicio del tramo a repartir en cuadros (s del original), junto con end y count" },
                    "end": { "type": "number", "description": "Final del tramo (s del original)" },
                    "count": { "type": "integer", "description": "Cuántos cuadros repartir entre start y end (hasta 8, por defecto 6)" },
                    "height": { "type": "integer", "description": "Alto de cada imagen en px (240–720, por defecto 480)" },
                },
            }),
            risk: Risk::Read,
            available: editor_available,
            run: frames,
        },
        Action {
            id: "editor.transcript",
            title: "Transcripción de la grabación",
            description: "Lo que se dice en la grabación, con tiempos: segments [{start, end, text}] en segundos del video original. La primera vez lanza la transcripción local y, si no alcanza a terminar (espera unos 30 s), vuelve con status running y progress: vuelve a llamarla hasta que traiga los segmentos. Sirve para cortar muletillas, poner títulos o subtítulos y ubicar un tema sin ver todo el video.",
            input: json!({ "type": "object", "properties": { "video": video } }),
            risk: Risk::Read,
            available: editor_available,
            run: transcript,
        },
        Action {
            id: "editor.activity",
            title: "Actividad de la grabación",
            description: "Lo que pasó en pantalla durante la grabación: clics (t en segundos del original; x, y de 0 a 1), rachas de escritura, tramos quietos, silencios del audio y picos de volumen. Úsala para decidir dónde acercar con zoom o qué tramos cortar o acelerar sin mirar todo el video.",
            input: json!({ "type": "object", "properties": { "video": video } }),
            risk: Risk::Read,
            available: editor_available,
            run: activity,
        },
        Action {
            id: "editor.edit",
            title: "Editar la grabación",
            description: concat!(
                "(Los nombres atic_editor_* del catálogo de abajo son las herramientas MCP de siempre: aquí son editor.frames, editor.transcript, editor.activity y editor.state.)\n\n",
                include_str!("../../../../crates/atic-mcp/src/editor_ops.md")
            ),
            input: json!({
                "type": "object",
                "properties": {
                    "video": video,
                    "ops": {
                        "type": "array",
                        "items": { "type": "object", "properties": { "op": { "type": "string" } }, "required": ["op"] },
                        "description": "Operaciones a aplicar, en orden; cada una es un objeto con «op» (catálogo en la descripción de la acción)",
                    },
                    "label": { "type": "string", "description": "Nombre corto del paso de deshacer (por defecto «Cambios del asistente»)" },
                },
                "required": ["ops"],
            }),
            risk: Risk::Act,
            available: editor_available,
            run: edit,
        },
        Action {
            id: "editor.export",
            title: "Exportar la grabación",
            description: "Exporta la grabación con la configuración actual del proyecto y deja otro archivo «(editada)». Con «wait» (s, por defecto 30, hasta 35) espera a que termine; si no alcanza vuelve con status running y progress, y se consulta de nuevo con otra llamada. Al terminar trae status done y la ruta del archivo; si falla, status failed. Exporta cuando el usuario lo pida o cuando la edición esté terminada y revisada.",
            input: json!({
                "type": "object",
                "properties": {
                    "video": video,
                    "wait": { "type": "integer", "description": "Segundos a esperar a que termine (por defecto 30, hasta 35). Si no alcanza vuelve con status running y progress: consulta de nuevo" },
                },
            }),
            risk: Risk::Act,
            available: editor_available,
            run: export,
        },
    ]
}

/// El editor de grabaciones solo existe en macOS. Que haya una grabación abierta se sabe al
/// correr (el código `no_editor` del puente): `editor.list` sirve justo para mirarlo.
fn editor_available() -> Result<(), String> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err("El editor de grabaciones por ahora solo está en macOS.".to_string())
    }
}

/// Lo que lee el agente cuando el puente falla: el mensaje y, salvo en el caso común de que no
/// haya editor abierto, el código (`busy`, `bad_args`…) para que sepa qué corregir.
fn fault_message(fault: &Fault) -> String {
    match fault.code {
        "no_editor" => fault.message.clone(),
        code => format!("{} [{code}]", fault.message),
    }
}

/// La respuesta del puente como resultado de la acción: sus datos y, si trae cuadros, `images`
/// con `mime`, `data` (base64) y `caption`, que `atic-mcp` devuelve como imágenes de verdad.
fn answer_json(answer: Answer) -> Value {
    let images: Vec<Value> = answer.images.into_iter().map(|image| json!({ "mime": image.mime, "data": image.data, "caption": image.caption })).collect();
    if images.is_empty() {
        return answer.data;
    }
    match answer.data {
        Value::Object(mut data) => {
            data.insert("images".to_string(), Value::Array(images));
            Value::Object(data)
        }
        other => json!({ "data": other, "images": images }),
    }
}

fn bridge(tool: &str, input: Value) -> Result<Value, String> {
    agent_bridge::call(tool, input).map(answer_json).map_err(|fault| fault_message(&fault))
}

/// La entrada con `wait` (s) puesto o acotado a lo que aguanta el hub.
fn with_wait(mut input: Value, default: u64) -> Value {
    let wait = input.get("wait").and_then(Value::as_u64).unwrap_or(default).min(MAX_WAIT_S);
    if let Some(object) = input.as_object_mut() {
        object.insert("wait".to_string(), json!(wait));
    }
    input
}

fn list(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("list", input)
}

fn state(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("state", input)
}

fn frames(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("frames", input)
}

fn transcript(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("transcript", with_wait(input, DEFAULT_WAIT_S))
}

fn activity(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("activity", input)
}

fn edit(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("edit", input)
}

fn export(input: Value, _: &Requester) -> Result<Value, String> {
    bridge("export", with_wait(input, DEFAULT_WAIT_S))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_editor::agent_bridge::Image;

    #[test]
    fn las_siete_acciones_con_sus_riesgos() {
        let list = actions();
        let found: Vec<(&str, Risk)> = list.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            found,
            [
                ("editor.list", Risk::Read),
                ("editor.state", Risk::Read),
                ("editor.frames", Risk::Read),
                ("editor.transcript", Risk::Read),
                ("editor.activity", Risk::Read),
                ("editor.edit", Risk::Act),
                ("editor.export", Risk::Act),
            ]
        );
        // Todas piden un objeto y editar pide sus operaciones.
        assert!(list.iter().all(|action| action.input["type"] == json!("object")));
        let edit = list.iter().find(|action| action.id == "editor.edit").unwrap();
        assert_eq!(edit.input["required"], json!(["ops"]));
        assert!(edit.description.contains("remove_all"), "trae el catálogo de operaciones");
        assert!(edit.description.contains("editor.frames"));
    }

    #[test]
    fn el_editor_solo_esta_en_macos() {
        let state = editor_available();
        if cfg!(target_os = "macos") {
            assert!(state.is_ok());
        } else {
            assert!(state.unwrap_err().contains("macOS"));
        }
    }

    #[test]
    fn los_cuadros_salen_como_images_junto_a_sus_datos() {
        let answer = Answer {
            data: json!({ "times": [1.5, 3.0], "composed": false }),
            images: vec![
                Image { mime: "image/jpeg", data: "AAAA".into(), caption: "1.5 s (640×480)".into() },
                Image { mime: "image/jpeg", data: "BBBB".into(), caption: "3.0 s (640×480)".into() },
            ],
        };
        let reply = answer_json(answer);
        assert_eq!(reply["times"], json!([1.5, 3.0]));
        assert_eq!(reply["images"][0], json!({ "mime": "image/jpeg", "data": "AAAA", "caption": "1.5 s (640×480)" }));
        assert_eq!(reply["images"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn sin_cuadros_no_hay_images_y_un_dato_suelto_se_envuelve() {
        let plain = answer_json(Answer { data: json!({ "editors": [] }), images: Vec::new() });
        assert_eq!(plain, json!({ "editors": [] }));
        assert!(plain.get("images").is_none());
        let wrapped = answer_json(Answer { data: json!([1, 2]), images: vec![Image { mime: "image/png", data: "CC".into(), caption: String::new() }] });
        assert_eq!(wrapped["data"], json!([1, 2]));
        assert_eq!(wrapped["images"][0]["mime"], json!("image/png"));
    }

    #[test]
    fn los_fallos_del_puente_llegan_con_su_motivo() {
        let no_editor = Fault { code: "no_editor", message: "Abre una grabación en el editor de Atic para poder editarla.".into() };
        assert_eq!(fault_message(&no_editor), "Abre una grabación en el editor de Atic para poder editarla.");
        let busy = Fault { code: "busy", message: "hay una exportación en curso".into() };
        assert_eq!(fault_message(&busy), "hay una exportación en curso [busy]");
    }

    #[test]
    fn la_espera_se_acota_a_lo_que_aguanta_el_hub() {
        assert_eq!(with_wait(json!({}), DEFAULT_WAIT_S)["wait"], json!(30));
        assert_eq!(with_wait(json!({ "wait": 5 }), DEFAULT_WAIT_S)["wait"], json!(5));
        assert_eq!(with_wait(json!({ "wait": 40 }), DEFAULT_WAIT_S)["wait"], json!(35));
        // El resto de la entrada se conserva.
        let kept = with_wait(json!({ "video": "/tmp/a.mp4" }), DEFAULT_WAIT_S);
        assert_eq!(kept["video"], json!("/tmp/a.mp4"));
    }

    #[test]
    fn sin_editor_abierto_la_lista_va_vacia_y_lo_demas_pide_abrir_uno() {
        // Estas pruebas no abren ventanas: el registro de editores del puente está vacío.
        let who = Requester::External;
        assert_eq!(list(json!({}), &who).unwrap(), json!({ "editors": [] }));
        let error = state(json!({}), &who).unwrap_err();
        assert!(error.contains("Abre una grabación"), "{error}");
        let error = export(json!({ "video": "/no/existe.mp4" }), &who).unwrap_err();
        assert!(error.contains("no está abierta"), "{error}");
    }
}
