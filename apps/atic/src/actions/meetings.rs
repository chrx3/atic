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
use crate::meetings::export::{self, Format};
use crate::meetings::pipeline::{self, MailOutcome};
use crate::meetings::search::{self, Doc, Hit};
use crate::meetings::text;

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
        Action {
            id: "meetings.search",
            title: "Buscar en las reuniones",
            description: "Busca «query» en todas las reuniones, la que se dijo y lo que se resumió además del título, con el mismo criterio que el buscador de la ventana de Reuniones: todas las palabras tienen que aparecer, sin importar tildes ni mayúsculas. Devuelve «hits» de la más nueva a la más vieja con id, título, started_at, «match» («title» si coincidió por el título; «content» si fue por el resumen o la transcripción) y, en ese caso, «snippet»: el pedazo donde aparece lo buscado. «limit» recorta cuántos trae (por defecto 20, hasta 50). Es solo lectura y puede tardar si hay muchas reuniones con transcripción. Úsala para encontrar una reunión sin saber su título exacto; de ahí sacas el id para meetings.summary.",
            input: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Las palabras a buscar en títulos, resúmenes y transcripciones, sin importar tildes (todas tienen que aparecer)" },
                    "limit": { "type": "integer", "description": "Cuántas coincidencias traer como mucho (por defecto 20, hasta 50)" },
                },
                "required": ["query"],
            }),
            risk: Risk::Read,
            available: always_available,
            run: buscar,
        },
        Action {
            id: "meetings.export",
            title: "Exportar una reunión a un archivo",
            description: "Exporta una reunión a un archivo y devuelve su ruta («path»): el resumen y la transcripción en un solo documento, igual que «Exportar» en la ventana de Reuniones. «format» es «md» (por defecto), «docx» o «pdf». «id» es el de meetings.list o «latest». «path» es el destino si quieres elegirlo (se le agrega la extensión del formato si falta y se crea la carpeta si no existe); sin «path» va a Descargas con el nombre del título, sin pisar un archivo que ya esté. Si la reunión no tiene ni resumen ni transcripción, lo dice con un error claro. Es la acción para dejar el acta lista para compartir fuera de Atic.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de la reunión (de meetings.list) o «latest» para la más reciente" },
                    "format": { "type": "string", "enum": ["md", "docx", "pdf"], "description": "El formato del archivo: «md» (por defecto), «docx» o «pdf»" },
                    "path": { "type": "string", "description": "La ruta de destino (opcional; sin ella va a Descargas con el título de la reunión)" },
                },
                "required": ["id"],
            }),
            risk: Risk::Act,
            available: always_available,
            run: exportar,
        },
        Action {
            id: "meetings.send_mail",
            title: "Mandar el resumen por correo",
            description: "Manda el resumen de una reunión por correo a «to», igual que «Mandar por correo» en la ventana de Reuniones: el asunto es el del resumen o «Seguimiento: <título>» y el cuerpo es el resumen guardado. «id» es el de meetings.list o «latest». «to» acepta un texto con direcciones separadas por comas, punto y coma o espacios («ana@x.cl, bo@y.com») o una lista de direcciones. «subject» cambia el asunto si lo mandas. Como el correo sale del equipo a terceros, esta acción siempre le pide confirmación al usuario antes de correr. Si Atic no tiene SMTP configurado no manda nada: devuelve «outcome»: «draft» con «mail_url» (el borrador mailto: para abrirlo en el cliente de correo); si mandó por SMTP, «outcome»: «sent». Sin resumen guardado, falla con un error claro.",
            input: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "El id de la reunión (de meetings.list) o «latest» para la más reciente" },
                    "to": { "description": "Los destinatarios: un texto con direcciones separadas por comas o una lista de direcciones (p. ej. [\"ana@x.cl\"])" },
                    "subject": { "type": "string", "description": "El asunto del correo (opcional; por defecto el del resumen o «Seguimiento: <título>»)" },
                },
                "required": ["id", "to"],
            }),
            risk: Risk::Sensitive,
            available: always_available,
            run: enviar_correo,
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

/// El texto buscable de una reunión, armado igual que en la ventana de
/// Reuniones: el resumen leído como documento y la transcripción en
/// párrafos, juntos en una sola línea (`search::doc_text`). Lo que no se
/// pudo leer simplemente no entra en la búsqueda de esa reunión.
fn documento(source: &Source, id: &str) -> Doc {
    let sections = source
        .summary(id)
        .ok()
        .flatten()
        .map(|s| crate::meetings::summary::parse(&s.body, crate::i18n::t("page.summary.title")))
        .unwrap_or_default();
    let blocks = source.transcript(id).ok().flatten().map(|t| text::blocks(&t.segments)).unwrap_or_default();
    Doc::new(search::doc_text(&sections, &blocks))
}

/// Una coincidencia de `meetings.search` como JSON. Puro a propósito.
fn hit_json(rec: &Recording, kind: &str, snippet: Option<&str>) -> Value {
    let mut out = json!({
        "id": rec.id,
        "title": rec.title,
        "started_at": rec.started_at.to_rfc3339(),
        "match": kind,
    });
    if let Some(snippet) = snippet {
        out["snippet"] = json!(snippet);
    }
    out
}

fn buscar(input: Value, _: &Requester) -> Result<Value, String> {
    let query = campo(&input, "query")?;
    let terms = search::terms(&query);
    if terms.is_empty() {
        return Err("«query» no trae palabras para buscar: escribe qué quieres encontrar en las reuniones.".to_string());
    }
    let limit = limite(&input, 20, 50)?;
    let source = abrir()?;
    let recordings = listar(&source)?;
    let mut hits = Vec::new();
    for rec in &recordings {
        if hits.len() >= limit {
            break;
        }
        let doc = documento(&source, &rec.id);
        match search::find(&rec.title, Some(&doc), &terms) {
            Some(Hit::Title) => hits.push(hit_json(rec, "title", None)),
            Some(Hit::Content(snippet)) => hits.push(hit_json(rec, "content", Some(&snippet.text))),
            None => {}
        }
    }
    Ok(json!({ "query": query, "hits": hits }))
}

/// El formato pedido en la entrada: `md` si no viene. Puro a propósito.
fn formato_de(input: &Value) -> Result<Format, String> {
    match input.get("format").and_then(Value::as_str) {
        None | Some("md") | Some("markdown") => Ok(Format::Markdown),
        Some("docx") | Some("word") => Ok(Format::Word),
        Some("pdf") => Ok(Format::Pdf),
        Some(other) => Err(format!("«format» debe ser «md», «docx» o «pdf» (llegó «{other}»).")),
    }
}

/// Descargas del usuario, o la carpeta temporal si no existe (como «Exportar»).
fn descargas_dir() -> std::path::PathBuf {
    crate::paths::home()
        .map(|home| home.join("Downloads"))
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// `acta.pdf` → `acta (2).pdf` si ya existe: el respaldo en Descargas no pisa nada.
fn unique_path(path: &std::path::Path) -> std::path::PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(crate::i18n::t("pill.meetings.notch.untitled"));
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let parent = path.parent().unwrap_or(std::path::Path::new("."));
    (2..1000).map(|n| parent.join(format!("{stem} ({n}).{ext}"))).find(|p| !p.exists()).unwrap_or_else(|| path.to_path_buf())
}

/// Dónde va el archivo exportado: la ruta pedida si viene (absoluta y sin
/// `..`); si no, Descargas con el nombre del título. En los dos casos nunca
/// pisa un archivo que ya esté: le suma « (2)». Puro a propósito salvo los
/// `stat`.
fn destino_de(input: &Value, title: &str, format: Format) -> Result<std::path::PathBuf, String> {
    if let Some(path) = input.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()) {
        let path = std::path::PathBuf::from(path);
        if !path.is_absolute() || path.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
            return Err("«path» debe ser una ruta absoluta y sin «..».".to_string());
        }
        if path.is_dir() {
            return Ok(unique_path(&path.join(export::file_name(title, format))));
        }
        return Ok(unique_path(&path));
    }
    Ok(unique_path(&descargas_dir().join(export::file_name(title, format))))
}

fn exportar(input: Value, _: &Requester) -> Result<Value, String> {
    let format = formato_de(&input)?;
    let source = abrir()?;
    let recordings = listar(&source)?;
    let rec = resolver(&recordings, &id_de(&input)?)?.clone();
    let resumen = source
        .summary(&rec.id)
        .map_err(|_| "No se pudo leer el resumen de esta reunión.".to_string())?;
    let transcripcion = source
        .transcript(&rec.id)
        .map_err(|_| "No se pudo leer la transcripción de esta reunión.".to_string())?;
    if resumen.is_none() && transcripcion.is_none() {
        return Err(format!(
            "La reunión «{}» no tiene resumen ni transcripción para exportar: mira meetings.list y, si hace falta, genéralos en Reuniones.",
            rec.title
        ));
    }
    let destino = destino_de(&input, &rec.title, format)?;
    let doc = export::Document { recording: &rec, transcript: transcripcion.as_ref(), summary: resumen.as_ref() };
    let path = export::write(&doc, format, &destino).map_err(|error| format!("No se pudo exportar la reunión: {error}"))?;
    Ok(json!({ "id": rec.id, "format": format.extension(), "path": path.display().to_string() }))
}

/// Los destinatarios pedidos: un texto con direcciones separadas o una lista.
/// Puro a propósito, salvo el mensaje de `pipeline::parse_recipients`.
fn destinatarios_de(input: &Value) -> Result<Vec<String>, String> {
    let raw = input.get("to").ok_or_else(|| "falta «to» (los destinatarios del correo).".to_string())?;
    let texto = match raw {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(|item| item.as_str().unwrap_or("")).collect::<Vec<_>>().join(", "),
        _ => return Err("«to» debe ser un texto con direcciones o una lista de direcciones.".to_string()),
    };
    pipeline::parse_recipients(&texto)
}

fn enviar_correo(input: Value, _: &Requester) -> Result<Value, String> {
    let to = destinatarios_de(&input)?;
    let source = abrir()?;
    let recordings = listar(&source)?;
    let rec = resolver(&recordings, &id_de(&input)?)?;
    let Some(paths) = source.paths().cloned() else {
        return Err("Con los datos de prueba de Reuniones no se puede mandar correo.".to_string());
    };
    let resumen = source.summary(&rec.id).map_err(|_| "No se pudo leer el resumen de esta reunión.".to_string())?.ok_or_else(|| {
        format!(
            "La reunión «{}» no tiene resumen para mandar por correo: mira has_summary en meetings.list y, si hace falta, genéralo en Reuniones.",
            rec.title
        )
    })?;
    let subject = input
        .get("subject")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|subject| !subject.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| pipeline::mail_subject(Some(&resumen), &rec.title));
    let mail = atic_mailer::OutgoingMail { to: to.clone(), subject: subject.clone(), body: resumen.body.clone() };
    match pipeline::send_mail(&paths, &mail)? {
        MailOutcome::Sent(message) => Ok(json!({
            "id": rec.id,
            "outcome": "sent",
            "to": to,
            "subject": subject,
            "message": message,
        })),
        MailOutcome::Draft(url) => Ok(json!({
            "id": rec.id,
            "outcome": "draft",
            "to": to,
            "subject": subject,
            "mail_url": url,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exportar_nunca_pisa_un_archivo_ni_acepta_rutas_relativas() {
        let dir = std::env::temp_dir().join(format!("atic-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("acta.md");
        std::fs::write(&existing, "mío").unwrap();
        let path = destino_de(&json!({ "path": existing.to_str().unwrap() }), "Acta", Format::Markdown).unwrap();
        assert_ne!(path, existing);
        assert_eq!(path.parent(), Some(dir.as_path()));
        let into_dir = destino_de(&json!({ "path": dir.to_str().unwrap() }), "Acta", Format::Markdown).unwrap();
        assert_eq!(into_dir.parent(), Some(dir.as_path()));
        assert!(destino_de(&json!({ "path": "acta.md" }), "Acta", Format::Markdown).is_err());
        assert!(destino_de(&json!({ "path": dir.join("../x.md").to_str().unwrap() }), "Acta", Format::Markdown).is_err());
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "mío");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rec(id: &str, title: &str) -> Recording {
        Recording {
            id: id.into(),
            title: title.into(),
            started_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            added_at: None,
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
    fn las_seis_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("meetings.list", Risk::Read),
                ("meetings.summary", Risk::Read),
                ("meetings.transcript", Risk::Read),
                ("meetings.search", Risk::Read),
                ("meetings.export", Risk::Act),
                ("meetings.send_mail", Risk::Sensitive),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[1].input["required"], json!(["id"]));
        assert_eq!(actions[2].input["required"], json!(["id"]));
        assert_eq!(actions[3].input["required"], json!(["query"]));
        assert_eq!(actions[4].input["required"], json!(["id"]));
        assert_eq!(actions[4].input["properties"]["format"]["enum"], json!(["md", "docx", "pdf"]));
        assert_eq!(actions[5].input["required"], json!(["id", "to"]));
    }

    #[test]
    fn el_formato_es_md_por_defecto_y_tiene_tres_valores() {
        assert_eq!(formato_de(&json!({})).unwrap(), Format::Markdown);
        assert_eq!(formato_de(&json!({ "format": "md" })).unwrap(), Format::Markdown);
        assert_eq!(formato_de(&json!({ "format": "docx" })).unwrap(), Format::Word);
        assert_eq!(formato_de(&json!({ "format": "pdf" })).unwrap(), Format::Pdf);
        assert!(formato_de(&json!({ "format": "txt" })).is_err());
    }

    #[test]
    fn los_destinatarios_aceptan_texto_o_lista() {
        assert_eq!(
            destinatarios_de(&json!({ "to": "ana@x.cl, bo@y.com" })).unwrap(),
            ["ana@x.cl", "bo@y.com"]
        );
        assert_eq!(
            destinatarios_de(&json!({ "to": ["ana@x.cl", "bo@y.com"] })).unwrap(),
            ["ana@x.cl", "bo@y.com"]
        );
        assert!(destinatarios_de(&json!({})).is_err());
        assert!(destinatarios_de(&json!({ "to": 7 })).is_err());
        assert!(destinatarios_de(&json!({ "to": "sin-arroba" })).is_err());
        assert!(destinatarios_de(&json!({ "to": [] })).is_err());
    }

    #[test]
    fn cada_coincidencia_lleva_su_tipo_y_su_pedazo() {
        let by_content = hit_json(&rec("r1", "Planificación Q4"), "content", Some("…el precio sube…"));
        assert_eq!(by_content["id"], json!("r1"));
        assert_eq!(by_content["match"], json!("content"));
        assert_eq!(by_content["snippet"], json!("…el precio sube…"));
        let by_title = hit_json(&rec("r1", "Planificación Q4"), "title", None);
        assert_eq!(by_title["match"], json!("title"));
        assert!(by_title.get("snippet").is_none());
        assert!(by_title["started_at"].as_str().is_some());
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
