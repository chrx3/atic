//! El historial del portapapeles de Atic, sin UI: el modelo, la base
//! (`history.db3`, ver `db`), el watcher que la llena y el candado para
//! escribir en el portapapeles del sistema.
//!
//! No tiene tope: algo sale solo si la persona lo borra, vacía el historial o
//! elige un plazo en Ajustes.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use image::ImageEncoder;
use serde::{Deserialize, Serialize};

mod db;
mod gate;
mod queue;
mod sensitive;
mod source;
mod store;
mod text;
mod watcher;

pub use db::{Query, Removed, Stats, Store, DAY_MS, DB_FILE};pub use text::{fold, parse_css_color, CssColor};

pub use queue::{PasteQueue, PasteQueueItem, MAX_QUEUED};
pub use gate::{
    clipboard_sequence, copied_own_image, set_system_image, set_system_text, try_clipboard_read, with_clipboard_write,
};
pub use sensitive::clipboard_is_sensitive;
pub use source::clipboard_source_app;
#[cfg(windows)]
pub use source::process_exe_path;
pub use store::{
    load_dismissed_captures, retention_cutoff, save_dismissed_captures, History, PendingCapture,
};
pub use watcher::{ingest_image, spawn_watcher, Change, Hooks};

/// Lo más que pesa el PNG de un ítem.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Lo más que pesan sus píxeles antes de comprimir: una captura 6K
/// (6016×3384) son 78 MB. Arriba de esto no se guarda, para no doblar en
/// memoria una imagen enorme al codificarla.
pub const MAX_RAW_IMAGE_BYTES: usize = 96 * 1024 * 1024;
pub const HISTORY_FILE: &str = "history.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    Text,
    Image,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardItem {
    pub id: String,
    pub kind: ClipboardKind,
    /// Preview de texto o etiqueta corta para imágenes.
    pub preview: String,
    /// Texto completo (solo text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Ruta absoluta al PNG (solo image).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    pub created_at_ms: u64,
    #[serde(default)]
    pub pinned: bool,
    /// Huella para deduplicar.
    pub fingerprint: String,
    /// Origen: watcher | capture
    #[serde(default)]
    pub source: String,
    /// Ruta del ejecutable que copió: el dueño del portapapeles o, si no lo
    /// declara, la ventana activa. Solo lo llena el watcher; las entradas
    /// anteriores no lo tienen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn fingerprint_text(text: &str) -> String {
    let mut h = DefaultHasher::new();
    "text".hash(&mut h);
    text.hash(&mut h);
    format!("{:x}", h.finish())
}

/// Todos los píxeles: con una muestra, un dibujo encima de una imagen del
/// mismo tamaño casi nunca la cambiaba, pasaba por la original y no entraba
/// al historial.
pub fn fingerprint_image(bytes: &[u8], w: usize, h: usize) -> String {
    let mut hasher = DefaultHasher::new();
    "image".hash(&mut hasher);
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    bytes.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

pub fn encode_png_rgba(rgba: &[u8], width: usize, height: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder
        .write_image(
            rgba,
            width as u32,
            height as u32,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_trazo_cambia_la_huella_de_la_imagen() {
        let (w, h) = (640, 480);
        let original = vec![255u8; w * h * 4];
        let mut drawn = original.clone();
        // Un solo píxel rojo, lejos de cualquier muestra pareja.
        let at = (123 * w + 457) * 4;
        drawn[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
        assert_ne!(fingerprint_image(&original, w, h), fingerprint_image(&drawn, w, h));
        assert_eq!(fingerprint_image(&original, w, h), fingerprint_image(&original.clone(), w, h));
    }
}
