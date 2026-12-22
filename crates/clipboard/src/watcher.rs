use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use arboard::{Clipboard, ImageData};
use atic_core::MutexExt;

use crate::{
    clipboard_is_sensitive, clipboard_sequence, clipboard_source_app, encode_png_rgba, fingerprint_image,
    fingerprint_text, now_ms, try_clipboard_read, ClipboardItem, ClipboardKind, History,
    MAX_IMAGE_BYTES, MAX_RAW_IMAGE_BYTES,
};

const POLL_MS: u64 = 450;
/// Cuántas veces se relee un cambio que salió vacío antes de darlo por
/// leído: unos segundos alcanzan para que Office suelte el portapapeles, y
/// uno vacío de verdad (o solo con archivos) no se reabre para siempre.
const EMPTY_RETRIES: u32 = 6;
/// Cada cuánto se borra lo vencido (además de apenas cambia el plazo).
const PURGE_EVERY: Duration = Duration::from_secs(3600);

/// Qué entró al historial.
pub enum Change<'a> {
    Text(&'a str),
    Image,
}

/// Lo que el watcher le pregunta y le avisa a la app que lo corre.
pub struct Hooks {
    /// Se consulta en cada vuelta: apagar el historial en Ajustes tiene que
    /// dejar de guardar en el acto, no en el próximo arranque.
    pub enabled: Box<dyn FnMut() -> bool + Send>,
    /// El plazo para borrar lo copiado, en días (0: nunca). También se
    /// consulta en cada vuelta.
    pub retention_days: Box<dyn FnMut() -> u32 + Send>,
    /// La etiqueta de una imagen («Imagen 640×480»), en el idioma de la UI.
    pub image_label: fn(usize, usize) -> String,
    /// Algo nuevo quedó arriba del historial (y ya está guardado).
    pub on_change: Box<dyn Fn(Change<'_>) + Send>,
}

enum ClipPoll {
    Sensitive,
    Image {
        width: usize,
        height: usize,
        bytes: Vec<u8>,
    },
    Text(String),
    Empty,
}

/// Arranca el hilo que mira el portapapeles y llena `shared`, guardando en
/// `dir`. El hilo vive lo que el proceso.
pub fn spawn_watcher(shared: Arc<Mutex<History>>, dir: PathBuf, mut hooks: Hooks) {
    thread::spawn(move || {
        let Ok(mut clipboard) = Clipboard::new() else {
            tracing::warn!("clipboard watcher: no se pudo abrir el portapapeles");
            return;
        };
        // El portapapeles ya leído: si no cambió, no se vuelve a leer. Antes
        // una imagen copiada se decodificaba entera cada 450 ms.
        let mut read_at: Option<u64> = None;
        // Las veces que salió vacío el cambio `empty_at`.
        let (mut empty_at, mut empty_tries): (Option<u64>, u32) = (None, 0);
        let (mut days, mut purged_at) = (0, Instant::now());
        loop {
            thread::sleep(Duration::from_millis(POLL_MS));
            // Vale aunque no se esté guardando lo nuevo.
            let wanted = (hooks.retention_days)();
            if wanted != days || purged_at.elapsed() >= PURGE_EVERY {
                (days, purged_at) = (wanted, Instant::now());
                shared.lock_or_recover().apply_retention(&dir, days);
            }
            if !(hooks.enabled)() {
                // Lo que se copie apagado se da por leído: al volver a
                // encender no tiene que aparecer en el historial.
                read_at = clipboard_sequence();
                continue;
            }

            // suppress_until no necesita el clipboard: se mira primero, para
            // no abrir el portapapeles justo cuando nosotros mismos estamos
            // escribiendo un dibujo o una captura.
            {
                let mut hist = shared.lock_or_recover();
                if let Some(until) = hist.suppress_until {
                    if SystemTime::now() < until {
                        continue;
                    }
                    hist.suppress_until = None;
                }
            }

            let sequence = clipboard_sequence();
            if sequence.is_some() && sequence == read_at {
                continue;
            }

            // Antes de leer: mientras leemos, el portapapeles es nuestro.
            let source_app = clipboard_source_app();
            let own = crate::gate::take_own_image(sequence)
                .map(|(width, height, bytes)| ClipPoll::Image { width, height, bytes });
            let Some(poll) = own.or_else(|| try_clipboard_read(|| {
                // Lo que el dueño del contenido pidió no archivar no se
                // archiva. Es la única señal que existe: los gestores de
                // contraseñas la ponen justamente para que su copia no
                // sobreviva al pegado.
                if clipboard_is_sensitive() {
                    return ClipPoll::Sensitive;
                }
                if let Ok(img) = clipboard.get_image() {
                    return ClipPoll::Image {
                        width: img.width,
                        height: img.height,
                        bytes: img.bytes.into_owned(),
                    };
                }
                if let Ok(text) = clipboard.get_text() {
                    return ClipPoll::Text(text);
                }
                ClipPoll::Empty
            })) else {
                continue;
            };
            // Vacío también es lo que deja otra app que tiene tomado el
            // portapapeles (Office, Escritorio remoto): se reintenta en la
            // próxima vuelta en vez de dar ese cambio por leído, pero solo
            // unas pocas veces.
            if empty_at != sequence {
                (empty_at, empty_tries) = (sequence, 0);
            }
            if matches!(poll, ClipPoll::Empty) && empty_tries < EMPTY_RETRIES {
                empty_tries += 1;
            } else {
                read_at = sequence;
            }

            match poll {
                ClipPoll::Sensitive | ClipPoll::Empty => continue,
                ClipPoll::Image {
                    width,
                    height,
                    bytes,
                } => {
                    let img = ImageData {
                        width,
                        height,
                        bytes: bytes.into(),
                    };
                    match ingest_image(&shared, &dir, &img, source_app, hooks.image_label) {
                        Ok(true) => (hooks.on_change)(Change::Image),
                        Ok(false) => {}
                        Err(err) => tracing::warn!(%err, "portapapeles: no se guardó la imagen"),
                    }
                }
                ClipPoll::Text(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let item = ClipboardItem {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: ClipboardKind::Text,
                        preview: trimmed.chars().take(120).collect(),
                        text: Some(trimmed.to_string()),
                        image_path: None,
                        created_at_ms: now_ms(),
                        pinned: false,
                        fingerprint: fingerprint_text(trimmed),
                        source: "watcher".into(),
                        source_app,
                    };
                    let added = shared.lock_or_recover().push_item(&dir, item);
                    if added {
                        // Lo sensible ya quedó afuera arriba: solo avisa lo que
                        // entra al historial.
                        (hooks.on_change)(Change::Text(trimmed));
                    }
                }
            }
        }
    });
}

/// Guarda una imagen del portapapeles como PNG en `dir` y la suma al
/// historial. `Ok(true)` si quedó arriba como algo nuevo.
pub fn ingest_image(
    shared: &Arc<Mutex<History>>,
    dir: &Path,
    img: &ImageData<'_>,
    source_app: Option<String>,
    image_label: fn(usize, usize) -> String,
) -> Result<bool, String> {
    let w = img.width;
    let h = img.height;
    let bytes = img.bytes.as_ref();
    if bytes.len() > MAX_RAW_IMAGE_BYTES {
        return Err("imagen demasiado grande".into());
    }
    let fp = fingerprint_image(bytes, w, h);
    {
        let mut hist = shared.lock_or_recover();
        if hist.deleted_fingerprints.contains(&fp) {
            return Ok(false);
        }
        if hist.last_fingerprint.as_ref() == Some(&fp) {
            return Ok(false);
        }
        // ¿Es la captura/dibujo que acabamos de copiar nosotros? Ya está en
        // el historial con su identidad; grabarla acá otra vez es el
        // duplicado «Imagen 631×638» + «Captura 15:36». Se sella su
        // fingerprint de contenido en `last_fingerprint` para que no vuelva
        // a entrar mientras siga en el portapapeles.
        //
        // Solo dimensiones: el round-trip por el DIB no conserva los bytes.
        // El riesgo es tragar un dibujo del mismo tamaño copiado enseguida;
        // quien copia un dibujo graba el ítem ANTES de escribir el
        // portapapeles, así que si esto suprime el ingest el dibujo ya está en
        // la lista.
        if let Some(pending) = hist.pending_capture.take() {
            if pending.matches(w, h) {
                tracing::debug!(
                    target: "clipboard",
                    fingerprint = %pending.fingerprint,
                    "imagen del portapapeles reconocida como captura propia"
                );
                hist.last_fingerprint = Some(fp);
                return Ok(false);
            }
            // Sigue vigente pero todavía no es esta imagen: devolverla.
            if pending.is_fresh() {
                hist.pending_capture = Some(pending);
            }
        }
    }
    let png = encode_png_rgba(bytes, w, h)?;
    if png.len() > MAX_IMAGE_BYTES {
        return Err("PNG demasiado grande".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let path = dir.join(format!("img-{id}.png"));
    std::fs::write(&path, &png).map_err(|e| e.to_string())?;
    let item = ClipboardItem {
        id,
        kind: ClipboardKind::Image,
        preview: image_label(w, h),
        text: None,
        image_path: Some(path.to_string_lossy().into_owned()),
        created_at_ms: now_ms(),
        pinned: false,
        fingerprint: fp,
        source: "watcher".into(),
        source_app,
    };
    let added = shared.lock_or_recover().push_item(dir, item);
    Ok(added)
}
