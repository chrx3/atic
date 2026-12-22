//! Acciones de Clipboard: lo reciente, buscar y copiar (fase F2 de `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! Leen la base del historial con su propio `atic_clipboard::Store` (también sirve cuando
//! la pill no es dueña) sin generar miniaturas ni pedir OCR nuevo: el texto de
//! las imágenes sale del índice ya leído (`ocr_index`). Todo el texto que devuelven pasa
//! por `secrets::mask`.

use atic_clipboard::{ClipboardItem, ClipboardKind, Query, Store};
use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};
use crate::clipboard::ocr_index;
use crate::secrets;

/// Qué tipo de ítem traer en `clipboard.recent`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KindFilter {
    All,
    Text,
    Image,
}

pub fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "clipboard.recent",
            title: "Ver lo reciente del portapapeles",
            description: "Lista lo que se copió último en este PC, de lo más nuevo a lo más viejo y con los fijados primero: textos (con su texto completo) e imágenes (con su ruta y el texto OCR ya leído si la pill lo tiene indexado; no genera texto nuevo). Cada ítem trae id, tipo («text» o «image»), vista previa, si está fijado, la fecha en milisegundos y la app o fuente de origen. El texto sale enmascarado si parece contener contraseñas o tokens («masked»: true). «limit» trae hasta 20 por defecto y como mucho 100; «kind» filtra por «all» (por defecto), «text» o «image». Es solo lectura: no cambia el portapapeles ni el historial.",
            input: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Cuántos ítems traer como mucho (por defecto 20, hasta 100)" },
                    "kind": { "type": "string", "enum": ["all", "text", "image"], "description": "Filtra por tipo de ítem: «all» (por defecto), «text» o «image»" },
                },
            }),
            risk: Risk::Read,
            available: historial_disponible,
            run: recent,
        },
        Action {
            id: "clipboard.search",
            title: "Buscar en el portapapeles",
            description: "Busca en el historial del portapapeles por el texto de los ítems de texto y por el texto OCR ya leído de las imágenes; no distingue mayúsculas ni tildes y basta con que la frase esté entera o que todas sus palabras aparezcan, como en el buscador del Clipboard. Devuelve los ítems que coinciden con el mismo formato que clipboard.recent (enmascarados con «masked» si parece haber secretos; el valor de un secreto no se encuentra buscándolo). «query» es lo que buscas y «limit» trae hasta 20 por defecto y como mucho 100. Úsala para encontrar algo que copiaste antes sin abrir el historial.",
            input: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Lo que quieres buscar en el texto y el OCR del historial" },
                    "limit": { "type": "integer", "description": "Cuántos ítems traer como mucho (por defecto 20, hasta 100)" },
                },
                "required": ["query"],
            }),
            risk: Risk::Read,
            available: historial_disponible,
            run: search,
        },
        Action {
            id: "clipboard.copy",
            title: "Copiar al portapapeles",
            description: "Deja en el portapapeles del sistema este PC un texto («text») o el contenido de un ítem del historial por su «id» (el texto de un ítem de texto o la imagen PNG de uno de imagen), uno de los dos. Reemplaza lo que hubiera copiado el usuario, así que úsala solo cuando el usuario te lo pida o para dejar algo listo para pegar; no pega ni mueve mouse ni teclado. Devuelve «ok» y el tipo de lo copiado («text» o «image»).",
            input: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "El texto a dejar en el portapapeles (si no mandas «id»)" },
                    "id": { "type": "string", "description": "El id de un ítem del historial (de clipboard.recent o clipboard.search) a copiar" },
                },
            }),
            risk: Risk::Act,
            available: always_available,
            run: copy,
        },
    ]
}

fn historial_dir() -> Result<std::path::PathBuf, String> {
    crate::history::dir().ok_or_else(|| "No se encontró la carpeta de datos de Atic para leer el portapapeles.".to_string())
}

fn historial_disponible() -> Result<(), String> {
    historial_dir().map(|_| ())
}

fn abrir_historial() -> Result<Store, String> {
    let dir = historial_dir()?;
    Store::open(&dir).map_err(|error| format!("No se pudo leer el historial del portapapeles: {error}"))
}

fn recent(input: Value, _: &Requester) -> Result<Value, String> {
    let limit = limit_de(&input, 20)?;
    let kind = kind_de(&input)?;
    let image = match kind {
        KindFilter::All => None,
        KindFilter::Text => Some(false),
        KindFilter::Image => Some(true),
    };
    let items = abrir_historial()?.list(&Query { image, pinned_first: true, ..Query::default() }, limit);
    Ok(json!({ "items": select_json(items, ocr_de, limit, kind, None) }))
}

fn search(input: Value, _: &Requester) -> Result<Value, String> {
    let query = campo(&input, "query")?;
    let query = query.trim();
    if query.is_empty() {
        return Err("«query» está vacía: escribe lo que quieres buscar en el portapapeles.".to_string());
    }
    let limit = limit_de(&input, 20)?;
    // Sobre todo el historial, de a uno y sin juntarlo en memoria.
    let words: Vec<String> = crate::clipboard::fold(query).split_whitespace().map(str::to_string).collect();
    let mut found = Vec::new();
    abrir_historial()?
        .scan(&Query { words: &words, pinned_first: true, ..Query::default() }, |item| {
            found.extend(select_json(vec![item], ocr_de, 1, KindFilter::All, Some(query)));
            found.len() < limit
        })
        .map_err(|error| format!("No se pudo leer el historial del portapapeles: {error}"))?;
    Ok(json!({ "items": found }))
}

/// Cuántos ítems traer: «limit» si viene (positivo, hasta 100) o el valor por defecto.
fn limit_de(input: &Value, default: usize) -> Result<usize, String> {
    let Some(raw) = input.get("limit") else {
        return Ok(default);
    };
    let Some(limit) = raw.as_i64() else {
        return Err("«limit» debe ser un número entero positivo de ítems a traer.".to_string());
    };
    if limit <= 0 {
        return Err("«limit» debe ser un número positivo de ítems a traer.".to_string());
    }
    Ok((limit as usize).min(100))
}

fn kind_de(input: &Value) -> Result<KindFilter, String> {
    match input.get("kind").and_then(Value::as_str) {
        None | Some("all") => Ok(KindFilter::All),
        Some("text") => Ok(KindFilter::Text),
        Some("image") => Ok(KindFilter::Image),
        Some(other) => Err(format!("«kind» debe ser \"all\", \"text\" o \"image\" (llegó «{other}»).")),
    }
}

fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input
        .get(nombre)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("falta «{nombre}»"))
}

/// La llave del texto OCR de una imagen del historial, sin pedir lecturas nuevas.
fn ocr_key(item: &ClipboardItem) -> Option<String> {
    if !matches!(&item.kind, ClipboardKind::Image) {
        return None;
    }
    let path = item.image_path.as_deref()?;
    let file_name = std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let size = if item.fingerprint.trim().is_empty() {
        std::fs::metadata(path).ok()?.len()
    } else {
        0
    };
    Some(ocr_index::key(&item.fingerprint, &file_name, size))
}

/// El texto OCR ya indexado de una imagen del historial, sin pedir lecturas nuevas.
fn ocr_de(item: &ClipboardItem) -> Option<String> {
    let key = ocr_key(item)?;
    ocr_index::text(&key)
}

/// Los ítems filtrados, ordenados (fijados primero y luego los más nuevos), buscados si hay
/// `query` y recortados a `limit`. Puro a propósito: `ocr_de` resuelve el OCR de cada imagen.
fn select_json(
    mut items: Vec<ClipboardItem>,
    ocr_de: impl Fn(&ClipboardItem) -> Option<String>,
    limit: usize,
    kind: KindFilter,
    query: Option<&str>,
) -> Vec<Value> {
    items.retain(|item| {
        let fits_kind = match kind {
            KindFilter::All => true,
            KindFilter::Text => matches!(&item.kind, ClipboardKind::Text),
            KindFilter::Image => matches!(&item.kind, ClipboardKind::Image),
        };
        if !fits_kind {
            return false;
        }
        match &item.kind {
            ClipboardKind::Text => item.text.is_some() || !item.preview.is_empty(),
            ClipboardKind::Image => item.image_path.is_some(),
        }
    });
    items.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.created_at_ms.cmp(&a.created_at_ms)));
    let query = query.map(crate::clipboard::fold);
    let mut out = Vec::new();
    if limit == 0 {
        return out;
    }
    for item in &items {
        let ocr = if matches!(&item.kind, ClipboardKind::Image) { ocr_de(item) } else { None };
        if let Some(query) = &query {
            let folded = folded_search(item, ocr.as_deref());
            if !crate::clipboard::matches_query(&folded, query) {
                continue;
            }
        }
        out.push(item_json(item, ocr.as_deref()));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// El texto por el que se busca un ítem: su texto o vista previa y, en imágenes, su OCR,
/// todo enmascarado y plegado (minúsculas, sin tildes) como en el panel.
fn folded_search(item: &ClipboardItem, ocr: Option<&str>) -> String {
    let raw = match &item.kind {
        ClipboardKind::Text => item.text.as_deref().unwrap_or(&item.preview),
        ClipboardKind::Image => &item.preview,
    };
    let (masked, _) = secrets::mask(raw);
    let mut folded = crate::clipboard::fold(&masked);
    if let Some(ocr) = ocr.filter(|text| !text.trim().is_empty()) {
        let (masked, _) = secrets::mask(ocr);
        folded.push('\n');
        folded.push_str(&crate::clipboard::fold(&masked));
    }
    folded
}

/// Un ítem del historial como JSON para el agente, con todo el texto pasado por
/// `secrets::mask`. Puro a propósito.
fn item_json(item: &ClipboardItem, ocr: Option<&str>) -> Value {
    let (preview, mut masked) = secrets::mask(&item.preview);
    let kind = match &item.kind {
        ClipboardKind::Text => "text",
        ClipboardKind::Image => "image",
    };
    let source_app = item.source_app.as_deref().map(|path| {
        let (shown, hidden) = secrets::mask(path);
        masked |= hidden;
        shown
    });
    let mut out = json!({
        "id": item.id.as_str(),
        "kind": kind,
        "preview": preview,
        "pinned": item.pinned,
        "created_at_ms": item.created_at_ms,
        "source": item.source.as_str(),
    });
    if let Some(app) = source_app {
        out["source_app"] = json!(app);
    }
    match &item.kind {
        ClipboardKind::Text => {
            let full = item.text.as_deref().unwrap_or(&item.preview);
            let (text, hidden) = secrets::mask(full);
            masked |= hidden;
            out["text"] = json!(text);
        }
        ClipboardKind::Image => {
            if let Some(path) = item.image_path.as_deref() {
                out["image_path"] = json!(path);
            }
            if let Some(ocr) = ocr.filter(|text| !text.trim().is_empty()) {
                let (text, hidden) = secrets::mask(ocr);
                masked |= hidden;
                out["ocr_text"] = json!(text);
            }
        }
    }
    out["masked"] = json!(masked);
    out
}

enum CopyTarget {
    Text(String),
    Id(String),
}

/// «text» o «id», exactamente uno. Puro a propósito.
fn copy_target(input: &Value) -> Result<CopyTarget, String> {
    let text = input.get("text").and_then(Value::as_str);
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty());
    match (text, id) {
        (Some(_), Some(_)) => Err("Manda «text» o «id», no los dos.".to_string()),
        (None, None) => Err("Falta «text» (el texto a copiar) o «id» (un ítem del historial).".to_string()),
        (Some(text), None) if text.is_empty() => {
            Err("El texto está vacío: manda lo que quieres copiar.".to_string())
        }
        (Some(text), None) => Ok(CopyTarget::Text(text.to_string())),
        (None, Some(id)) => Ok(CopyTarget::Id(id.to_string())),
    }
}

fn copy(input: Value, _: &Requester) -> Result<Value, String> {
    match copy_target(&input)? {
        CopyTarget::Text(text) => {
            copiar_texto(&text)?;
            Ok(json!({ "ok": true, "kind": "text" }))
        }
        CopyTarget::Id(id) => {
            let item = abrir_historial()?
                .get(&id)
                .ok_or_else(|| format!("No hay ningún ítem con id «{id}» en el historial del portapapeles."))?;
            match &item.kind {
                ClipboardKind::Text => {
                    let text = item.text.as_deref().unwrap_or(&item.preview);
                    copiar_texto(text)?;
                    Ok(json!({ "ok": true, "kind": "text", "id": item.id }))
                }
                ClipboardKind::Image => {
                    let path = item
                        .image_path
                        .as_deref()
                        .ok_or_else(|| format!("El ítem «{}» no tiene una imagen guardada.", item.id))?;
                    copiar_imagen(path)?;
                    Ok(json!({ "ok": true, "kind": "image", "id": item.id }))
                }
            }
        }
    }
}

/// Texto al portapapeles del sistema. En macOS el candado de `atic_clipboard` ya envuelve
/// `NSPasteboard` en un autorelease pool; el `pooled` de acá lo deja explícito.
fn copiar_texto(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err("El texto está vacío: no hay nada que copiar.".to_string());
    }
    if let Some(rule) = crate::automations::current_cause() {
        crate::clipboard_owner::note_rule_copy(rule, Some(text));
    }
    crate::platform::pooled(|| atic_clipboard::set_system_text(text))
        .map_err(|error| format!("No se pudo copiar al portapapeles del sistema: {error}"))
}

fn copiar_imagen(path: &str) -> Result<(), String> {
    super::capture::check_pixels(std::path::Path::new(path))?;
    if let Some(rule) = crate::automations::current_cause() {
        crate::clipboard_owner::note_rule_copy(rule, None);
    }
    let rgba = image::open(path)
        .map_err(|error| format!("No se pudo abrir la imagen «{path}»: {error}"))?
        .to_rgba8();
    let (width, height) = (rgba.width() as usize, rgba.height() as usize);
    if width == 0 || height == 0 {
        return Err(format!("La imagen «{path}» no tiene píxeles."));
    }
    crate::platform::pooled(|| atic_clipboard::set_system_image(width, height, rgba.into_raw()))
        .map_err(|error| format!("No se pudo copiar la imagen al portapapeles del sistema: {error}"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn text_item(id: &str, text: &str, at: u64, pinned: bool) -> ClipboardItem {
        ClipboardItem {
            id: id.into(),
            kind: ClipboardKind::Text,
            preview: text.chars().take(40).collect(),
            text: Some(text.into()),
            image_path: None,
            created_at_ms: at,
            pinned,
            fingerprint: atic_clipboard::fingerprint_text(text),
            source: "watcher".into(),
            source_app: Some("/Applications/Notas.app/Contents/MacOS/Notas".into()),
        }
    }

    fn image_item(id: &str, path: &str, at: u64) -> ClipboardItem {
        ClipboardItem {
            id: id.into(),
            kind: ClipboardKind::Image,
            preview: "Imagen 800×600".into(),
            text: None,
            image_path: Some(path.into()),
            created_at_ms: at,
            pinned: false,
            fingerprint: format!("fp-{id}"),
            source: "capture".into(),
            source_app: None,
        }
    }

    #[test]
    fn las_tres_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("clipboard.recent", Risk::Read),
                ("clipboard.search", Risk::Read),
                ("clipboard.copy", Risk::Act),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
        assert_eq!(actions[1].input["required"], json!(["query"]));
    }

    #[test]
    fn el_limite_es_positivo_y_tope_cien() {
        assert_eq!(limit_de(&json!({}), 20).unwrap(), 20);
        assert_eq!(limit_de(&json!({ "limit": 1 }), 20).unwrap(), 1);
        assert_eq!(limit_de(&json!({ "limit": 100 }), 20).unwrap(), 100);
        assert_eq!(limit_de(&json!({ "limit": 1000 }), 20).unwrap(), 100);
        assert!(limit_de(&json!({ "limit": 0 }), 20).is_err());
        assert!(limit_de(&json!({ "limit": -3 }), 20).is_err());
        assert!(limit_de(&json!({ "limit": "5" }), 20).is_err());
    }

    #[test]
    fn el_tipo_se_filtra() {
        assert!(matches!(kind_de(&json!({})).unwrap(), KindFilter::All));
        assert!(matches!(kind_de(&json!({ "kind": "all" })).unwrap(), KindFilter::All));
        assert!(matches!(kind_de(&json!({ "kind": "text" })).unwrap(), KindFilter::Text));
        assert!(matches!(kind_de(&json!({ "kind": "image" })).unwrap(), KindFilter::Image));
        assert!(kind_de(&json!({ "kind": "video" })).is_err());
    }

    #[test]
    fn copiar_pide_text_o_id_y_no_los_dos() {
        assert!(matches!(copy_target(&json!({ "text": "hola" })).unwrap(), CopyTarget::Text(t) if t == "hola"));
        assert!(matches!(copy_target(&json!({ "id": " i1 " })).unwrap(), CopyTarget::Id(id) if id == "i1"));
        assert!(copy_target(&json!({})).is_err());
        assert!(copy_target(&json!({ "text": "hola", "id": "i1" })).is_err());
        assert!(copy_target(&json!({ "text": "" })).is_err());
        assert!(copy_target(&json!({ "id": "   " })).is_err());
    }

    #[test]
    fn los_items_salen_enmascarados_y_en_orden() {
        let items = vec![
            text_item("viejo", "texto viejo", 10, false),
            text_item("fijado", "clave API_KEY=Xk29fj2Lq0", 5, true),
            image_item("img", "/tmp/img-1.png", 30),
            text_item("nuevo", "texto nuevo", 20, false),
        ];
        let ocr: HashMap<&str, &str> = HashMap::from([("img", "Factura total 1234")]);
        let out = select_json(items, |item| ocr.get(item.id.as_str()).map(|text| text.to_string()), 10, KindFilter::All, None);
        let ids: Vec<&str> = out.iter().map(|item| item["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["fijado", "img", "nuevo", "viejo"]);

        let fijado = &out[0];
        assert_eq!(fijado["kind"], json!("text"));
        assert_eq!(fijado["masked"], json!(true));
        assert_eq!(fijado["pinned"], json!(true));
        assert_eq!(fijado["created_at_ms"], json!(5));
        assert_eq!(fijado["source"], json!("watcher"));
        assert_eq!(fijado["source_app"], json!("/Applications/Notas.app/Contents/MacOS/Notas"));
        let text = fijado["text"].as_str().unwrap();
        assert!(text.contains("••••"), "{text}");
        assert!(!text.contains("Xk29fj2Lq0"), "{text}");

        let img = &out[1];
        assert_eq!(img["kind"], json!("image"));
        assert_eq!(img["image_path"], json!("/tmp/img-1.png"));
        assert_eq!(img["ocr_text"], json!("Factura total 1234"));
        assert_eq!(img["masked"], json!(false));
        assert!(img.get("text").is_none());
        // El texto plano no trae ruta de imagen ni OCR.
        assert!(out[2].get("ocr_text").is_none());
        assert!(out[2].get("image_path").is_none());
    }

    #[test]
    fn se_filtra_por_tipo_y_se_recorta_el_limite() {
        let items = vec![
            text_item("a", "uno", 3, false),
            image_item("b", "/tmp/b.png", 4),
            text_item("c", "dos", 2, false),
        ];
        let none = |_: &ClipboardItem| None;
        let texts = select_json(items.clone(), none, 10, KindFilter::Text, None);
        assert_eq!(texts.len(), 2);
        assert!(texts.iter().all(|item| item["kind"] == json!("text")));
        let images = select_json(items.clone(), none, 10, KindFilter::Image, None);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0]["id"], json!("b"));
        assert_eq!(select_json(items, none, 1, KindFilter::All, None).len(), 1);
    }

    #[test]
    fn la_busqueda_ignora_tildes_y_encuentra_texto_y_ocr() {
        let items = vec![
            text_item("reunion", "Reunión con el equipo el jueves", 3, false),
            image_item("factura", "/tmp/factura.png", 2),
            text_item("secreto", "API_KEY=Xk29fj2Lq0", 1, false),
        ];
        let buscar = |query: &str| {
            select_json(
                items.clone(),
                |item| (item.id.as_str() == "factura").then(|| "Factura total 1234".to_string()),
                10,
                KindFilter::All,
                Some(query),
            )
        };
        let ids = |out: &[Value]| {
            out.iter()
                .map(|item| item["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&buscar("reunion")), vec!["reunion".to_string()]);
        assert_eq!(ids(&buscar("EQUIPO jueves")), vec!["reunion".to_string()]);
        assert_eq!(ids(&buscar("factura")), vec!["factura".to_string()]);
        // El valor del secreto está enmascarado: no se encuentra; el nombre de la clave sí.
        assert!(buscar("Xk29fj2Lq0").is_empty());
        assert_eq!(ids(&buscar("api_key")), vec!["secreto".to_string()]);
        // La vista previa de una imagen también cuenta.
        assert_eq!(ids(&buscar("imagen")), vec!["factura".to_string()]);
    }

    #[test]
    fn la_llave_del_ocr_no_inventa_nada_ni_toca_el_disco() {
        let item = image_item("img", "/ruta/que/no/existe.png", 1);
        assert_eq!(ocr_key(&item).as_deref(), Some("fp-img"));
        let mut sin_huella = item;
        sin_huella.fingerprint.clear();
        // Sin huella necesita el tamaño del archivo, que no existe: no hay llave.
        assert!(ocr_key(&sin_huella).is_none());
        let text = text_item("t", "hola", 2, false);
        assert!(ocr_key(&text).is_none());
    }
}
