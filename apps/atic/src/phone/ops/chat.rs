//! Escribirle a un agente con confirmación, la cola y la salida completa de una herramienta (`chat.prompt`, `chat.queue.*`, `tool.output`).
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::MutexExt;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{ask_code, attachments, parse, Needs, OpError, OpResult, OpSpec};

/// Lo que atiende este módulo. Una operación entra aquí recién cuando funciona: con estar
/// en la lista ya se anuncia al celular.
pub const OPS: &[OpSpec] = &[
    ("chat.prompt", Needs::Prompt),
    ("chat.queue.remove", Needs::Prompt),
    ("chat.queue.edit", Needs::Prompt),
    ("tool.output", Needs::Nothing),
];

pub async fn run(device: &str, op: &str, input: Value) -> OpResult {
    match op {
        "chat.prompt" => prompt(device, parse(input)?).await,
        // La cola es de la conversación abierta: si Atic Code está cerrada, no hay.
        "chat.queue.remove" | "chat.queue.edit" => ask_code(device, op, input, false).await,
        "tool.output" => tool_output(device, parse(input)?).await,
        _ => Err(OpError::bad_request()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prompt {
    agent_id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    steer: bool,
    /// Lo pone el celular: repetirlo devuelve la misma respuesta y no manda dos veces.
    client_id: String,
    #[serde(default)]
    clip_ids: Vec<String>,
    #[serde(default)]
    attachments: Vec<String>,
}

/// La respuesta de cada mensaje ya entregado. La tranca de cada uno hace que un reintento que
/// llega mientras el primero sigue en camino espere su respuesta.
type Delivered = Arc<tokio::sync::Mutex<Option<Value>>>;
static PROMPTS: LazyLock<Mutex<HashMap<(String, String), (Delivered, Instant)>>> = LazyLock::new(Default::default);
const REMEMBER: Duration = Duration::from_secs(15 * 60);

fn delivered(device: &str, client_id: &str) -> Delivered {
    let mut prompts = PROMPTS.lock_or_recover();
    prompts.retain(|_, (slot, at)| at.elapsed() < REMEMBER || Arc::strong_count(slot) > 1);
    prompts.entry((device.to_string(), client_id.to_string())).or_insert_with(|| (Delivered::default(), Instant::now())).0.clone()
}

async fn prompt(device: &str, input: Prompt) -> OpResult {
    if input.client_id.is_empty() || input.client_id.len() > 128 {
        return Err(OpError::bad_request());
    }
    let slot = delivered(device, &input.client_id);
    let mut slot = slot.lock().await;
    if let Some(before) = slot.clone() {
        return Ok(before);
    }
    // Solo lo que llegó se recuerda: uno que falló se puede volver a intentar.
    let result = deliver(device, input).await?;
    *slot = Some(result.clone());
    Ok(result)
}

/// La misma suerte que `PhoneRequest::Prompt`: un subagente no, la consola de la sesión, y si no
/// su conversación de Atic Code (retomándola si está guardada).
async fn deliver(device: &str, input: Prompt) -> OpResult {
    let Prompt { agent_id, text, steer, client_id, clip_ids, attachments: ids } = input;
    if crate::phone::is_subagent(&agent_id) {
        return Err(OpError::not_allowed(crate::i18n::t("pill.phone.op.chat.subagent")));
    }
    if text.trim().is_empty() && clip_ids.is_empty() && ids.is_empty() {
        return Err(OpError::bad_request());
    }
    let paths = attachments::take(device, &ids).await?;
    // Las del historial del PC se leen aquí, si se comparte el portapapeles.
    let clips = if clip_ids.is_empty() || !crate::phone::CLIPBOARD_ON.load(Ordering::Relaxed) {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || clip_ids.iter().filter_map(|id| crate::phone::full_image(id)).collect::<Vec<_>>()).await.unwrap_or_default()
    };
    if text.trim().is_empty() && clips.is_empty() && paths.is_empty() {
        return Err(OpError::failed(crate::i18n::t("pill.phone.op.chat.noImage")));
    }
    let is_chat = crate::phone::is_chat(&agent_id);
    let (images, files) = tokio::task::spawn_blocking(move || {
        let (images, files): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| crate::code::image_type(path).is_some());
        (images.into_iter().map(fit_image).collect::<Vec<_>>(), files)
    })
    .await
    .map_err(|error| OpError::failed(error.to_string()))?;

    if !is_chat {
        // Una consola no recibe imágenes pegadas: van nombradas con @, como cualquier archivo.
        let mut all: Vec<String> = images.iter().chain(&files).map(|path| path.display().to_string()).collect();
        all.extend(save_clips(&client_id, &clips).iter().map(|path| path.display().to_string()));
        let typed = crate::code::compose_message_with(text.trim(), None, &all, false, &[]);
        let session = agent_id.clone();
        if matches!(tokio::task::spawn_blocking(move || crate::agent_prompts::type_text(&session, &typed)).await, Ok(Ok(()))) {
            return Ok(json!({ "state": "sent" }));
        }
    }
    let saved = (!is_chat).then(|| crate::phone::historic(&agent_id)).flatten();
    // Solo retomar una guardada abre Atic Code; para una abierta, ya está.
    let open = saved.is_some();
    let clips: Vec<(String, String)> = clips.into_iter().map(|(mime, data)| (mime, base64::engine::general_purpose::STANDARD.encode(data))).collect();
    let message = json!({
        "session": agent_id,
        "text": text,
        "steer": steer,
        "clientKey": format!("{device}:{client_id}"),
        "images": images,
        "files": files,
        "clips": clips,
        "saved": saved.map(|(workspace, title)| json!({ "workspace": workspace, "title": title })),
    });
    ask_code(device, "chat.send", message, open).await
}

/// Las imágenes del portapapeles como archivos, para una consola.
fn save_clips(client_id: &str, clips: &[(String, Vec<u8>)]) -> Vec<PathBuf> {
    let Some(dir) = attachments::folder(&format!("portapapeles-{client_id}")) else {
        return Vec::new();
    };
    clips
        .iter()
        .enumerate()
        .filter_map(|(n, (mime, data))| {
            std::fs::create_dir_all(&dir).ok()?;
            let ext = if mime == "image/png" { "png" } else { "jpg" };
            let path = dir.join(format!("imagen-{}.{ext}", n + 1));
            std::fs::write(&path, data).ok()?;
            Some(path)
        })
        .collect()
}

/// Lo más que aceptan los agentes por imagen: más pesada o más grande, va achicada.
const IMAGE_BYTES: u64 = 3_500_000;
const IMAGE_SIDE: u32 = 8000;
const SHRUNK_SIDE: u32 = 3000;

/// Una foto del celular que el agente rechazaría por grande, en una copia más chica (derecha:
/// la orientación va en los metadatos, que se pierden al guardarla de nuevo). La que no se
/// puede leer va como está.
fn fit_image(path: PathBuf) -> PathBuf {
    let heavy = std::fs::metadata(&path).is_ok_and(|m| m.len() > IMAGE_BYTES);
    let huge = image::image_dimensions(&path).is_ok_and(|(w, h)| w.max(h) > IMAGE_SIDE);
    if !heavy && !huge {
        return path;
    }
    shrink(&path).unwrap_or(path)
}

fn shrink(path: &Path) -> Option<PathBuf> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    let small = img.thumbnail(SHRUNK_SIDE, SHRUNK_SIDE).to_rgb8();
    let name = format!("{}-chica.jpg", path.file_stem()?.to_string_lossy());
    let out = path.with_file_name(name);
    let file = std::fs::File::create(&out).ok()?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(file), 88).encode_image(&small).ok()?;
    Some(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolOutput {
    agent_id: String,
    tool_id: String,
    part: String,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    limit: u64,
}

async fn tool_output(device: &str, input: ToolOutput) -> OpResult {
    if !matches!(input.part.as_str(), "detail" | "diff") || input.tool_id.is_empty() {
        return Err(OpError::bad_request());
    }
    let call = crate::phone::watch::full_tool(device, &input.agent_id, &input.tool_id).await?;
    let text = if input.part == "diff" { call.diff } else { call.detail }.unwrap_or_default();
    let offset = usize::try_from(input.offset).unwrap_or(usize::MAX);
    let (page, next, total) = crate::phone::watch::text_page(&text, offset, usize::try_from(input.limit).unwrap_or(usize::MAX));
    Ok(json!({ "text": page, "next": next, "total": total }))
}
