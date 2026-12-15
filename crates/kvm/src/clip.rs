//! El portapapeles compartido: lo que se copia en un equipo queda listo para
//! pegar en el otro (texto e imágenes).
//!
//! Los archivos copiados (en el Finder o el Explorador) también: se mandan
//! aparte ([`crate::files`]) y en el otro quedan en su portapapeles.
//!
//! Un hilo mira el número de cambios del portapapeles (`changeCount` en
//! macOS, `GetClipboardSequenceNumber` en Windows), que no abre el
//! portapapeles; solo cuando cambia lee lo nuevo. No se comparte lo que el
//! sistema marca como sensible (contraseñas de los gestores) ni lo que llegó
//! del otro equipo (no rebota).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use atic_clipboard::encode_png_rgba;
use base64::{engine::general_purpose::STANDARD, Engine};
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::board::{Board, Content};
use crate::proto::{Msg, MAX_CLIP_PNG, MAX_CLIP_TEXT};

const POLL: Duration = Duration::from_millis(350);

/// Lo que se copió en este equipo.
#[derive(Clone, Debug, PartialEq)]
pub enum Copied {
    /// Texto o imagen: va como mensaje.
    Msg(Msg),
    /// Archivos o carpetas: van por su propia corriente.
    Files(Vec<PathBuf>),
}

/// De qué era lo copiado que quedó sobre el tope y no se manda.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Image,
    /// Los archivos copiados pesan más del tope y no se mandan solos.
    Files,
}

/// De qué era cada cosa copiada que cruza con [`crate::proto::CAP_CLIP2`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipItemKind {
    Text,
    Image,
    Files,
    /// De una versión más nueva: no se entiende.
    #[serde(other)]
    Other,
}

/// Una entrada del historial de los últimos copiados (los últimos 5, lo más
/// nuevo primero).
#[derive(Clone, Debug, PartialEq)]
pub struct ClipEntry {
    pub seq: u64,
    /// `None`: se copió en este equipo; `Some`: llegó de ese equipo (id y nombre).
    pub from: Option<(EndpointId, String)>,
    pub kind: ClipItemKind,
    pub size: u64,
    /// Texto: las primeras ~120 letras en una línea; imagen: «ancho×alto»;
    /// archivos: nombres de las raíces separados por «, ».
    pub preview: String,
    pub at: SystemTime,
    /// A qué equipos llegó (por [`Msg::ClipAck`](crate::proto::Msg::ClipAck)).
    pub delivered_to: Vec<EndpointId>,
    /// Si se puede volver a copiar (`Service::recopy`).
    pub can_recopy: bool,
}

/// El contenido guardado de una entrada, para poder volver a copiarla.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ClipContent {
    Text(String),
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// Una entrada del historial con su contenido (si se puede volver a copiar).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClipRecord {
    pub entry: ClipEntry,
    pub content: Option<ClipContent>,
}

/// Lo más que se guarda de una imagen para poder volver a copiarla.
pub(crate) const MAX_RECOPIABLE_PNG: usize = 5 * 1024 * 1024;
/// Cuántas entradas guarda el historial.
pub(crate) const MAX_CLIP_HISTORY: usize = 5;

/// Si este contenido se puede volver a dejar en el portapapeles.
pub(crate) fn can_recopy_content(content: &Option<ClipContent>) -> bool {
    match content {
        Some(ClipContent::Text(_)) => true,
        Some(ClipContent::Image(png)) => png.len() <= MAX_RECOPIABLE_PNG,
        Some(ClipContent::Files(_)) => true,
        None => false,
    }
}

/// Arma el registro de una entrada ya con su `can_recopy` calculado.
pub(crate) fn clip_record(seq: u64, from: Option<(EndpointId, String)>, kind: ClipItemKind, size: u64, preview: String, at: SystemTime, content: Option<ClipContent>) -> ClipRecord {
    let can_recopy = can_recopy_content(&content);
    ClipRecord { entry: ClipEntry { seq, from, kind, size, preview, at, delivered_to: Vec::new(), can_recopy }, content }
}

/// Las primeras ~120 letras del texto, en una sola línea.
pub(crate) fn text_preview(text: &str) -> String {
    text.chars()
        .take(120)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Las dimensiones de un PNG desde su cabecera IHDR, sin decodificarlo.
pub(crate) fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    // Firma (8) + largo (4) + «IHDR» (4) + ancho y alto.
    if png.len() < 24 || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
    Some((w, h))
}

/// La vista previa de una imagen: «ancho×alto».
pub(crate) fn image_preview(png: &[u8]) -> String {
    png_dimensions(png).map_or_else(String::new, |(w, h)| format!("{w}×{h}"))
}

/// Los nombres de las raíces de unos archivos copiados, separados por «, »,
/// recortados a ~120 caracteres (como la vista previa del texto).
pub(crate) fn files_preview(paths: &[PathBuf]) -> String {
    let joined = paths
        .iter()
        .map(|p| p.file_name().and_then(|n| n.to_str()).map(|n| n.to_string()).unwrap_or_else(|| p.display().to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    joined.chars().take(120).collect::<String>().trim_end().to_string()
}

/// Lo más que se recorren entradas al pesar unas rutas copiadas: copiar una
/// carpeta enorme no puede trabar el recorrido sin fin (el envío mismo ya
/// tiene su propio tope de entradas al listar).
const MAX_PATHS_SIZE_ENTRIES: usize = 20_000;

/// Lo que pesan en total unas rutas (los enlaces no se siguen, como al mandar).
/// Acotado en entradas y con suma saturada: es una estimación para decidir si
/// se manda, no un inventario exacto.
pub(crate) fn paths_size(paths: &[PathBuf]) -> u64 {
    fn walk(path: &Path, total: &mut u64, seen: &mut usize) {
        if *seen >= MAX_PATHS_SIZE_ENTRIES {
            return;
        }
        *seen += 1;
        let Ok(meta) = std::fs::symlink_metadata(path) else { return };
        if meta.file_type().is_symlink() {
            return;
        }
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    walk(&entry.path(), total, seen);
                    if *seen >= MAX_PATHS_SIZE_ENTRIES {
                        return;
                    }
                }
            }
        } else {
            *total = total.saturating_add(meta.len());
        }
    }
    let mut total = 0;
    let mut seen = 0;
    for path in paths {
        walk(path, &mut total, &mut seen);
    }
    total
}

/// Si `record` es lo mismo que ya estaba en el historial (mismo origen, tipo
/// y contenido): al copiarse de nuevo sube al principio en vez de duplicarse.
fn same_as(record: &ClipRecord, from: &Option<(EndpointId, String)>, kind: ClipItemKind, content: &Option<ClipContent>) -> bool {
    if record.entry.from != *from || record.entry.kind != kind {
        return false;
    }
    match (&record.content, content) {
        (Some(ClipContent::Text(a)), Some(ClipContent::Text(b))) => a == b,
        (Some(ClipContent::Image(a)), Some(ClipContent::Image(b))) => a == b,
        (Some(ClipContent::Files(a)), Some(ClipContent::Files(b))) => a == b,
        _ => false,
    }
}

/// El `seq` de una entrada idéntica a lo que se quiere anotar, si ya está.
pub(crate) fn find_clip_seq(history: &[ClipRecord], from: &Option<(EndpointId, String)>, kind: ClipItemKind, content: &Option<ClipContent>) -> Option<u64> {
    history.iter().find(|r| same_as(r, from, kind, content)).map(|r| r.entry.seq)
}

/// Anota `record` en el historial: lo más nuevo primero y a lo más 5. Si ya
/// estaba algo idéntico, esa entrada sube al principio (con su `seq` de
/// siempre, su entrega reiniciada y la hora nueva) en vez de duplicarse.
pub(crate) fn push_clip_record(history: &mut Vec<ClipRecord>, record: ClipRecord) {
    let existing = history.iter().position(|r| same_as(r, &record.entry.from, record.entry.kind, &record.content));
    match existing {
        Some(pos) => {
            let mut old = history.remove(pos);
            old.entry.at = record.entry.at;
            old.entry.delivered_to.clear();
            history.insert(0, old);
        }
        None => history.insert(0, record),
    }
    history.truncate(MAX_CLIP_HISTORY);
}

/// Lo que se encontró al mirar el portapapeles.
#[derive(Clone, Debug, PartialEq)]
pub enum Noticed {
    /// Texto, imagen o archivos listos para mandar.
    Copied(Copied),
    /// Se copió algo que pasa del tope: no se manda, pero hay que avisar.
    TooBig { kind: ClipKind, size: usize },
}

pub struct Clip {
    /// El número del portapapeles después de escribir lo que llegó del otro: ese cambio no se manda.
    own: Mutex<Option<u64>>,
    /// El portapapeles de verdad o uno en memoria (tests y equipo simulado).
    board: Board,
}

impl Default for Clip {
    fn default() -> Self {
        Self { own: Mutex::new(None), board: Board::for_clip() }
    }
}

impl Clip {
    /// Empieza a mirar el portapapeles; lo que se copie aquí sale por `tx`.
    pub fn watch(self: &Arc<Self>, tx: UnboundedSender<Noticed>) {
        let clip = self.clone();
        let spawned = std::thread::Builder::new().name("atic-kvm-clip".into()).spawn(move || {
            // Lo que ya estaba copiado al empezar no se manda.
            let mut last = clip.board.sequence();
            loop {
                std::thread::sleep(POLL);
                if tx.is_closed() {
                    return;
                }
                let seq = clip.board.sequence();
                if seq.is_none() || seq == last {
                    continue;
                }
                if *clip.own.lock().unwrap_or_else(|e| e.into_inner()) == seq {
                    last = seq;
                    continue;
                }
                // En el sistema esto pasa por la compuerta del portapapeles, como el
                // historial: `NSPasteboard` no aguanta que dos hilos pidan sus tipos a
                // la vez (cerraba la app con un SIGSEGV en `_updateTypeCacheIfNeeded`).
                // Si hay una escritura en curso, esta vuelta se salta y el cambio se
                // reintenta en la siguiente.
                let Some(sensitive) = clip.board.sensitive() else {
                    continue;
                };
                last = seq;
                if sensitive {
                    continue;
                }
                if let Some(noticed) = clip.read() {
                    let _ = tx.send(noticed);
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("no se pudo mirar el portapapeles: {e}");
        }
    }

    /// Escribe aquí lo que se copió en el otro equipo. Bloquea (decodifica la imagen).
    pub fn apply(&self, msg: &Msg) -> Result<()> {
        match msg {
            Msg::ClipText { text } => self.board.write_text(text.clone())?,
            Msg::ClipImage { png } => {
                let bytes = STANDARD.decode(png).context("imagen ilegible")?;
                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).context("imagen ilegible")?.to_rgba8();
                let (w, h) = (image.width() as usize, image.height() as usize);
                self.board.write_image(w, h, image.into_raw())?;
            }
            _ => return Ok(()),
        }
        self.mark_own();
        Ok(())
    }

    /// Deja en el portapapeles de aquí los archivos que llegaron del otro.
    pub fn set_files(&self, paths: &[PathBuf]) -> Result<()> {
        self.board.write_files(paths)?;
        self.mark_own();
        Ok(())
    }

    /// Lo que hay copiado: los archivos si hay, si no el texto, si no la
    /// imagen. `None` si no hay nada que mandar; un [`Noticed::TooBig`] si
    /// lo que hay pasa del tope.
    fn read(&self) -> Option<Noticed> {
        match self.board.read()? {
            Content::Files(files) => Some(Noticed::Copied(Copied::Files(files))),
            Content::Text(text) => {
                if text.len() <= MAX_CLIP_TEXT {
                    Some(Noticed::Copied(Copied::Msg(Msg::ClipText { text })))
                } else {
                    Some(Noticed::TooBig { kind: ClipKind::Text, size: text.len() })
                }
            }
            Content::Image { bytes, width, height } => {
                let png = encode_png_rgba(&bytes, width, height).ok()?;
                if png.len() <= MAX_CLIP_PNG {
                    Some(Noticed::Copied(Copied::Msg(Msg::ClipImage { png: STANDARD.encode(png) })))
                } else {
                    Some(Noticed::TooBig { kind: ClipKind::Image, size: png.len() })
                }
            }
        }
    }

    /// Lo que hay ahora lo escribió este módulo: no se manda de vuelta.
    fn mark_own(&self) {
        *self.own.lock().unwrap_or_else(|e| e.into_inner()) = self.board.sequence();
    }

    // --- Solo para el equipo simulado (feature `simulado`): su portapapeles
    // es en memoria por construcción; escribir aquí sale por `watch` como
    // una copia cualquiera de este equipo.

    /// Pone texto en el portapapeles virtual, como si lo hubieras copiado aquí.
    #[cfg(feature = "simulado")]
    pub(crate) fn escribir_texto(&self, text: String) -> Result<()> {
        self.board.write_text(text)
    }

    /// Pone una imagen (RGBA) en el portapapeles virtual.
    #[cfg(feature = "simulado")]
    pub(crate) fn escribir_imagen(&self, width: usize, height: usize, rgba: Vec<u8>) -> Result<()> {
        self.board.write_image(width, height, rgba)
    }

    /// Pone archivos en el portapapeles virtual, como si los hubieras copiado aquí.
    #[cfg(feature = "simulado")]
    pub(crate) fn escribir_archivos(&self, paths: &[PathBuf]) -> Result<()> {
        self.board.write_files(paths)
    }

    /// Lo que hay en el portapapeles virtual ahora (para «pegar»).
    #[cfg(feature = "simulado")]
    pub(crate) fn contenido(&self) -> Option<Content> {
        self.board.read()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn record(seq: u64, content: ClipContent) -> ClipRecord {
        let (kind, preview) = match &content {
            ClipContent::Text(t) => (ClipItemKind::Text, text_preview(t)),
            ClipContent::Image(png) => (ClipItemKind::Image, image_preview(png)),
            ClipContent::Files(paths) => (ClipItemKind::Files, files_preview(paths)),
        };
        let size = match &content {
            ClipContent::Text(t) => t.len() as u64,
            ClipContent::Image(png) => png.len() as u64,
            ClipContent::Files(paths) => paths_size(paths),
        };
        clip_record(seq, None, kind, size, preview, SystemTime::UNIX_EPOCH, Some(content))
    }

    #[test]
    fn el_historial_guarda_los_ultimos_5_lo_mas_nuevo_primero() {
        let mut history = Vec::new();
        for seq in 1..=6 {
            push_clip_record(&mut history, record(seq, ClipContent::Text(format!("texto {seq}"))));
        }
        assert_eq!(history.len(), MAX_CLIP_HISTORY);
        let seqs: Vec<u64> = history.iter().map(|r| r.entry.seq).collect();
        assert_eq!(seqs, vec![6, 5, 4, 3, 2], "el 1 quedó fuera y lo más nuevo va primero");
    }

    #[test]
    fn copiar_algo_igual_lo_sube_al_principio_sin_duplicar() {
        let peer = SecretKey::generate().public();
        let mut history = Vec::new();
        push_clip_record(&mut history, record(10, ClipContent::Text("hola".into())));
        push_clip_record(&mut history, record(11, ClipContent::Text("otro".into())));
        // El historial ya dice que «hola» llegó a `peer`.
        history[1].entry.delivered_to.push(peer);
        push_clip_record(&mut history, record(12, ClipContent::Text("hola".into())));

        assert_eq!(history.len(), 2, "no se duplica");
        assert_eq!(history[0].entry.seq, 10, "conserva su seq y sube al principio");
        assert!(history[0].entry.delivered_to.is_empty(), "la entrega vuelve a empezar");
        assert_eq!(history[1].entry.seq, 11);

        // Lo mismo pero de otro origen es otra entrada.
        let mut from_peer = record(13, ClipContent::Text("otro".into()));
        from_peer.entry.from = Some((peer, "Mac".into()));
        push_clip_record(&mut history, from_peer);
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].entry.seq, 13);
    }

    #[test]
    fn la_vista_previa_del_texto_es_corta_y_en_una_linea() {
        let long = "a".repeat(300);
        let preview = text_preview(&long);
        assert_eq!(preview.chars().count(), 120);
        assert_eq!(preview, "a".repeat(120));
        // Los saltos y tabulaciones quedan en una línea.
        assert_eq!(text_preview("uno\ndos\r\ntres\tcuatro"), "uno dos  tres cuatro");
        assert_eq!(text_preview("  con espacios  "), "  con espacios");
    }

    #[test]
    fn una_imagen_grande_no_se_puede_volver_a_copiar() {
        let png = |len: usize| {
            // Cabecera PNG mínima con ancho y alto, rellenada hasta `len`.
            let mut bytes = vec![0u8; len];
            bytes[12..16].copy_from_slice(b"IHDR");
            bytes[16..20].copy_from_slice(&800u32.to_be_bytes());
            bytes[20..24].copy_from_slice(&600u32.to_be_bytes());
            bytes
        };
        let chica = record(1, ClipContent::Image(png(1024)));
        assert!(chica.entry.can_recopy);
        assert_eq!(chica.entry.preview, "800×600");

        let grande = record(2, ClipContent::Image(png(MAX_RECOPIABLE_PNG + 1)));
        assert!(!grande.entry.can_recopy, "sobre 5 MB no se guarda para recopy");
        assert_eq!(grande.entry.preview, "800×600");
        assert!(!can_recopy_content(&None));
    }

    #[test]
    fn la_vista_previa_de_archivos_lista_las_raices() {
        let paths = vec![PathBuf::from("/tmp/foto.png"), PathBuf::from("/tmp/Carpeta"), PathBuf::from("suelto")];
        assert_eq!(files_preview(&paths), "foto.png, Carpeta, suelto");
        assert_eq!(files_preview(&[]), "");
    }

    /// La vista previa de archivos se recorta a ~120 caracteres, como la del
    /// texto, aunque haya muchas raíces con nombres largos.
    #[test]
    fn la_vista_previa_de_archivos_se_recorta_a_120() {
        let paths: Vec<PathBuf> = (0..30).map(|i| PathBuf::from(format!("/tmp/archivo-numero-{i}.png"))).collect();
        let preview = files_preview(&paths);
        assert!(preview.chars().count() <= 120, "{preview:?}");
        assert!(preview.starts_with("archivo-numero-0.png"), "{preview:?}");
    }
}
