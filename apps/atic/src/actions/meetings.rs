//! Acciones de Reuniones (dominio `meetings`): listar las grabaciones,
//! leer el resumen de una (ya separado en secciones y tareas) y leer su
//! transcripción por páginas. Detrás va lo que `meetings::data` y
//! `meetings::digest` ya sabían hacer: aquí solo se nombra, se resuelve el
//! id («latest» es la más nueva) y se arma la respuesta.
//!
//! Todo corre fuera del hilo de la UI, en el de la conexión del hub:
//! `Source` abre la base y los archivos en cada uso, así que no hace falta
//! la ventana de Reuniones abierta ni tocar estado de GPUI.

use atic_core::Recording;
use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::meetings::data::Source;
use crate::meetings::digest::digest_summary;
use crate::meetings::search;

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "meetings.list",
            title: "Listar reuniones",
            description: "Lista las reuniones grabadas en este equipo, de la más nueva a la más vieja: id, título, fecha de inicio (started_at, ISO 8601), duración en segundos, estado y si ya tienen transcripción (has_transcript) y resumen (has_summary). «limit» recorta cuántas trae (por defecto 20, hasta 50). «query» filtra por palabras del título, sin importar tildes ni mayúsculas; no busca en el contenido. Úsala primero para saber qué reuniones hay y sacar el id de una antes de pedir su resumen o su transcripción: con id «latest», meetings.summary y meetings.transcript toman la más nueva de esta lista.",
            input: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Cuántas reuniones traer como mucho (por defecto 20, hasta 50)" },
                    "query": { "type": "string", "description": "Palabras a buscar en el título, sin tildes ni mayúsculas (opcional)" },
                },
            }),
            risk: Risk::Read,
            available: always_available,
            run: list,
        },
        Action {
            id: "meetings.summary",
            title: "Resumen de una reunión",
            description: "Trae el resumen de una reunión: el texto completo (summary), el asunto sugerido si lo hay, y además ese mismo resumen ya separado en sections (cada sección con su título, sus párrafos y sus puntos con done) y tasks (los próximos pasos y tareas con done), para armar tareas o acuerdos sin releer el texto entero. «id» es el de meetings.list, o «latest» para la más reciente. Si la reunión todavía no tiene resumen, lo dice con un error claro. Úsala para ponerte al día de una reunión o para crear tareas a partir de ella.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de la reunión (de meetings.list) o «latest» para la más reciente" },
                },
                "required": ["id"],
            }),
            risk: Risk::Read,
            available: always_available,
            run: summary,
        },
        Action {
            id: "meetings.transcript",
            title: "Transcripción de una reunión",
            description: "Lee la transcripción de una reunión por páginas de segmentos: cada uno trae start_ms y end_ms, speaker («me» eres tú, «others» los demás), speaker_name (el nombre si el hablante se corrigió, o Yo/Los demás) y text. «id» es el de meetings.list, o «latest» para la más reciente. «offset» es el índice del primer segmento (por defecto 0) y «limit» cuántos trae (por defecto 50, hasta 100): sigue con el next_offset de la respuesta hasta que venga null. Una página grande infla el contexto: pide de a poco y solo si necesitas lo que se dijo tal cual. Si la reunión todavía no tiene transcripción, lo dice con un error claro.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de la reunión (de meetings.list) o «latest» para la más reciente" },
                    "offset": { "type": "integer", "description": "Índice del primer segmento de la página (por defecto 0)" },
                    "limit": { "type": "integer", "description": "Cuántos segmentos traer como mucho (por defecto 50, hasta 100)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Read,
            available: always_available,
            run: transcript,
        },
    ]
}

/// Abre los datos de Reuniones. El error no trae rutas: es para un agente.
fn abrir() -> Result<Source, String> {
    Source::open().map_err(|_| "No se pudieron leer las reuniones de Atic en este equipo.".to_string())
}

/// Las grabaciones, de la más nueva a la más vieja (así las da la base).
fn listar(source: &Source) -> Result<Vec<Recording>, String> {
    source.list().map_err(|_| "No se pudieron leer las reuniones de Atic en este equipo.".to_string())
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la acción
/// no confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// El id de la entrada, recortado y no vacío.
fn id_de(input: &Value) -> Result<String, String> {
    let id = campo(input, "id")?;
    let id = id.trim();
    if id.is_empty() {
        return Err("«id» está vacío: usa el de meetings.list o «latest» para la más reciente.".to_string());
    }
    Ok(id.to_string())
}

/// Cuántos ítems se traen: «limit» si viene (positivo, hasta `maximo`) o `defecto`.
fn limite(input: &Value, defecto: usize, maximo: usize) -> Result<usize, String> {
    match input.get("limit").and_then(Value::as_i64) {
        None => Ok(defecto),
        Some(n) if n <= 0 => Err("«limit» debe ser un número positivo.".to_string()),
        Some(n) => Ok(usize::try_from(n).unwrap_or(maximo).min(maximo)),
    }
}

/// El índice inicial de una página: «offset» si viene (no negativo) o 0.
fn offset_de(input: &Value) -> Result<usize, String> {
    match input.get("offset").and_then(Value::as_i64) {
        None => Ok(0),
        Some(n) if n < 0 => Err("«offset» no puede ser negativo.".to_string()),
        Some(n) => Ok(usize::try_from(n).unwrap_or(usize::MAX)),
    }
}

/// Un texto opcional como JSON: la cadena o `null`.
fn opt_str(value: Option<&str>) -> Value {
    value.map(|text| Value::String(text.to_string())).unwrap_or(Value::Null)
}

/// La reunión pedida en una lista ya ordenada (la más nueva primero):
/// «latest» es la primera; cualquier otro id tiene que existir tal cual.
/// Puro a propósito, para probarlo sin abrir la base.
fn resolver<'a>(recordings: &'a [Recording], wanted: &str) -> Result<&'a Recording, String> {
    let wanted = wanted.trim();
    if wanted.eq_ignore_ascii_case("latest") {
        return recordings.first().ok_or_else(|| "Todavía no hay reuniones grabadas en este equipo.".to_string());
    }
    recordings
        .iter()
        .find(|rec| rec.id == wanted)
        .ok_or_else(|| format!("No existe una reunión con id «{wanted}»: pide meetings.list para ver las recientes y sus ids."))
}

/// Las que coinciden con `query`: todas sus palabras en el título,
/// normalizado sin tildes ni mayúsculas (el mismo criterio que la ventana
/// de Reuniones). Sin palabras que buscar, pasan todas. Puro a propósito.
fn filtrar<'a>(recordings: &'a [Recording], query: &str) -> Vec<&'a Recording> {
    let terms = search::terms(query);
    if terms.is_empty() {
        return recordings.iter().collect();
    }
    recordings
        .iter()
        .filter(|rec| {
            let title = search::normalize(&rec.title);
            terms.iter().all(|term| title.contains(term.as_str()))
        })
        .collect()
}

/// Si una grabación ya tiene transcripción y resumen, mirando sus archivos
/// (con los datos de prueba, preguntando a la fuente). Solo se mira lo que
/// la respuesta va a mostrar: es un `stat` por archivo, sin leerlos.
fn tiene(source: &Source, rec: &Recording) -> (bool, bool) {
    match source.paths() {
        Some(paths) => (paths.transcript_path(&rec.id).exists(), paths.summary_path(&rec.id).exists()),
        None => (
            source.transcript(&rec.id).ok().flatten().is_some(),
            source.summary(&rec.id).ok().flatten().is_some(),
        ),
    }
}

/// Una reunión como JSON, con lo que la lista muestra de ella. Puro a propósito.
fn meeting_json(rec: &Recording, has_transcript: bool, has_summary: bool) -> Value {
    json!({
        "id": rec.id,
        "title": rec.title,
        "started_at": rec.started_at.to_rfc3339(),
        "duration_secs": rec.duration_secs,
        "status": rec.status.as_str(),
        "has_transcript": has_transcript,
        "has_summary": has_summary,
    })
}

fn list(input: Value, _: &Requester) -> Result<Value, String> {
    let limit = limite(&input, 20, 50)?;
    let query = input.get("query").and_then(Value::as_str).unwrap_or("");
    let source = abrir()?;
    let recordings = listar(&source)?;
    let filtered = filtrar(&recordings, query);
    let shown: Vec<Value> = filtered
        .iter()
        .take(limit)
        .map(|rec| {
            let (has_transcript, has_summary) = tiene(&source, rec);
            meeting_json(rec, has_transcript, has_summary)
        })
        .collect();
    Ok(json!({ "meetings": shown, "total": filtered.len() }))
}

/// El resumen y su reunión como JSON: el texto tal cual y, separado, sus
/// secciones y tareas. Puro a propósito.
fn summary_json(rec: &Recording, resumen: &atic_core::Summary) -> Value {
    let (sections, tasks) = digest_summary(&resumen.body);
    let sections: Vec<Value> = sections
        .iter()
        .map(|section| {
            json!({
                "title": section.title,
                "text": section.text,
                "items": section.items.iter().map(|(text, done)| json!({ "text": text, "done": done })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let tasks: Vec<Value> = tasks.iter().map(|(text, done)| json!({ "text": text, "done": done })).collect();
    json!({
        "id": rec.id,
        "title": rec.title,
        "started_at": rec.started_at.to_rfc3339(),
        "duration_secs": rec.duration_secs,
        "status": rec.status.as_str(),
        "summary": resumen.body,
        "subject": opt_str(resumen.subject.as_deref()),
        "summary_template": resumen.template,
        "summary_backend": resumen.backend,
        "summary_created_at": resumen.created_at.to_rfc3339(),
        "sections": sections,
        "tasks": tasks,
    })
}

fn summary(input: Value, _: &Requester) -> Result<Value, String> {
    let source = abrir()?;
    let recordings = listar(&source)?;
    let rec = resolver(&recordings, &id_de(&input)?)?;
    let resumen = source
        .summary(&rec.id)
        .map_err(|_| "No se pudo leer el resumen de esta reunión.".to_string())?
        .ok_or_else(|| {
            format!(
                "La reunión «{}» todavía no tiene resumen: mira has_summary en meetings.list y, si hace falta, genéralo en Reuniones.",
                rec.title
            )
        })?;
    Ok(summary_json(rec, &resumen))
}

/// Un segmento de la transcripción como JSON. Puro a propósito.
fn segment_json(segment: &atic_core::Segment) -> Value {
    json!({
        "start_ms": segment.start_ms,
        "end_ms": segment.end_ms,
        "speaker": match segment.speaker {
            atic_core::Speaker::Me => "me",
            atic_core::Speaker::Others => "others",
        },
        "speaker_name": segment.speaker_label(),
        "text": segment.text,
    })
}

/// Una página de segmentos y el `offset` de la siguiente (o `None` si ya
/// no quedan). Un `offset` más allá del final da una página vacía. Puro a
/// propósito.
fn segment_page(segments: &[atic_core::Segment], offset: usize, limit: usize) -> (Vec<Value>, Option<usize>) {
    if limit == 0 || offset >= segments.len() {
        return (Vec::new(), None);
    }
    let end = (offset + limit).min(segments.len());
    let page: Vec<Value> = segments[offset..end].iter().map(segment_json).collect();
    let next = (end < segments.len()).then_some(end);
    (page, next)
}

/// La transcripción pedida como JSON, paginada. Puro a propósito.
fn transcript_json(rec: &Recording, transcript: &atic_core::Transcript, offset: usize, limit: usize) -> Value {
    let (segments, next_offset) = segment_page(&transcript.segments, offset, limit);
    json!({
        "id": rec.id,
        "title": rec.title,
        "language": opt_str(transcript.language.as_deref()),
        "total_segments": transcript.segments.len(),
        "offset": offset,
        "next_offset": next_offset.map(|n| Value::from(n as u64)).unwrap_or(Value::Null),
        "segments": segments,
    })
}

fn transcript(input: Value, _: &Requester) -> Result<Value, String> {
    let offset = offset_de(&input)?;
    let limit = limite(&input, 50, 100)?;
    let source = abrir()?;
    let recordings = listar(&source)?;
    let rec = resolver(&recordings, &id_de(&input)?)?;
    let transcript = source
        .transcript(&rec.id)
        .map_err(|_| "No se pudo leer la transcripción de esta reunión.".to_string())?
        .ok_or_else(|| {
            format!(
                "La reunión «{}» todavía no tiene transcripción: mira has_transcript en meetings.list y, si hace falta, transcríbela en Reuniones.",
                rec.title
            )
        })?;
    Ok(transcript_json(rec, &transcript, offset, limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, title: &str) -> Recording {
        Recording {
            id: id.into(),
            title: title.into(),
            started_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            duration_secs: 1800,
            mic_path: None,
            system_path: None,
            status: atic_core::RecordingStatus::Summarized,
        }
    }

    fn segment(start_ms: i64, speaker: atic_core::Speaker, text: &str) -> atic_core::Segment {
        atic_core::Segment { start_ms, end_ms: start_ms + 5000, speaker, speaker_name: None, text: text.into() }
    }

    #[test]
    fn las_tres_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("meetings.list", Risk::Read),
                ("meetings.summary", Risk::Read),
                ("meetings.transcript", Risk::Read),
            ]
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
    fn los_limites_y_el_offset_tienen_piso_y_techo() {
        let input = |value: Value| json!({ "limit": value });
        assert_eq!(limite(&json!({}), 20, 50).unwrap(), 20);
        assert_eq!(limite(&input(json!(1)), 20, 50).unwrap(), 1);
        assert_eq!(limite(&input(json!(50)), 20, 50).unwrap(), 50);
        assert_eq!(limite(&input(json!(1000)), 20, 50).unwrap(), 50);
        assert!(limite(&input(json!(0)), 20, 50).is_err());
        assert!(limite(&input(json!(-3)), 20, 50).is_err());
        assert_eq!(offset_de(&json!({})).unwrap(), 0);
        assert_eq!(offset_de(&json!({ "offset": 7 })).unwrap(), 7);
        assert!(offset_de(&json!({ "offset": -1 })).is_err());
    }

    #[test]
    fn latest_es_la_primera_y_el_id_tiene_que_existir() {
        let recordings = vec![rec("nueva", "Planificación"), rec("vieja", "Revisión")];
        assert_eq!(resolver(&recordings, "latest").unwrap().id, "nueva");
        assert_eq!(resolver(&recordings, "LATEST").unwrap().id, "nueva");
        assert_eq!(resolver(&recordings, " vieja ").unwrap().id, "vieja");
        assert!(resolver(&recordings, "no-existe").is_err());
        assert!(resolver(&recordings, "").is_err());
        assert!(resolver(&[], "latest").is_err());
    }

    #[test]
    fn la_busqueda_mira_el_titulo_sin_tildes() {
        let recordings = vec![
            rec("a", "Planificación Q4 con el equipo"),
            rec("b", "Llamada con proveedor de licencias"),
            rec("c", "Revisión de diseño"),
        ];
        let ids = |query: &str| filtrar(&recordings, query).iter().map(|r| r.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(""), ["a", "b", "c"]);
        assert_eq!(ids("licencias"), ["b"]);
        assert_eq!(ids("PLANIFICACION q4"), ["a"]);
        assert_eq!(ids("diseno"), ["c"]);
        assert_eq!(ids("planificacion licencias"), Vec::<&str>::new());
        // Solo signos: no queda ninguna palabra que buscar y pasan todas.
        assert_eq!(ids("¿?"), ["a", "b", "c"]);
    }

    #[test]
    fn la_pagina_de_transcripcion_avanza_con_next_offset() {
        let transcript = atic_core::Transcript {
            language: Some("es".into()),
            segments: vec![
                segment(0, atic_core::Speaker::Me, "Hola."),
                segment(5000, atic_core::Speaker::Others, "Buenas."),
                segment(10000, atic_core::Speaker::Me, "Partamos."),
            ],
        };
        let first = transcript_json(&rec("r1", "Semanal"), &transcript, 0, 2);
        assert_eq!(first["total_segments"], json!(3));
        assert_eq!(first["offset"], json!(0));
        assert_eq!(first["next_offset"], json!(2));
        assert_eq!(first["language"], json!("es"));
        let segments = first["segments"].as_array().unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0]["speaker"], json!("me"));
        assert_eq!(segments[0]["speaker_name"], json!("Yo"));
        assert_eq!(segments[0]["start_ms"], json!(0));
        assert_eq!(segments[1]["speaker"], json!("others"));
        assert_eq!(segments[1]["speaker_name"], json!("Los demás"));

        let second = transcript_json(&rec("r1", "Semanal"), &transcript, 2, 2);
        assert_eq!(second["next_offset"], Value::Null);
        assert_eq!(second["segments"].as_array().unwrap().len(), 1);
        assert_eq!(second["segments"][0]["text"], json!("Partamos."));

        // Más allá del final: página vacía, sin siguiente.
        let third = transcript_json(&rec("r1", "Semanal"), &transcript, 9, 2);
        assert!(third["segments"].as_array().unwrap().is_empty());
        assert_eq!(third["next_offset"], Value::Null);

        // El nombre corregido del hablante manda sobre la etiqueta.
        let named = atic_core::Segment {
            speaker_name: Some("Camila".into()),
            ..segment(0, atic_core::Speaker::Others, "Sí.")
        };
        assert_eq!(segment_json(&named)["speaker_name"], json!("Camila"));
    }

    #[test]
    fn el_resumen_sale_con_sus_secciones_y_tareas() {
        let resumen = atic_core::Summary {
            template: "executive_minutes".into(),
            title: "Acta".into(),
            body: "## Resumen\nSe revisaron los tres frentes.\n\n## Decisiones\n- Congelar funciones nuevas.\n\n## Próximos pasos\n- [ ] Enviar el acta\n- [x] Compartir la lista\n".into(),
            subject: None,
            backend: "claude".into(),
            created_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        };
        let out = summary_json(&rec("r1", "Planificación Q4"), &resumen);
        assert_eq!(out["id"], json!("r1"));
        assert_eq!(out["title"], json!("Planificación Q4"));
        assert_eq!(out["status"], json!("summarized"));
        assert!(out["summary"].as_str().unwrap().contains("Se revisaron los tres frentes."));
        assert_eq!(out["subject"], Value::Null);
        let sections = out["sections"].as_array().unwrap();
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0]["title"], json!("Resumen"));
        assert_eq!(sections[0]["text"], json!(["Se revisaron los tres frentes."]));
        assert_eq!(sections[1]["items"], json!([{ "text": "Congelar funciones nuevas.", "done": false }]));
        assert_eq!(
            out["tasks"],
            json!([
                { "text": "Enviar el acta", "done": false },
                { "text": "Compartir la lista", "done": true },
            ])
        );
    }
}
