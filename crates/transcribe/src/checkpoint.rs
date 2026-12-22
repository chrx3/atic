//! Lo que Groq ya transcribió de una pista, guardado al lado del WAV.
//!
//! Una reunión larga son muchos trozos, y el cupo del plan gratis se puede
//! acabar a la mitad: al reintentar (también tras cerrar Atic) se retoma desde
//! el último trozo terminado, sin volver a subirlos ni gastar cupo dos veces.
//! No es una transcripción: vive en su propio archivo y se borra cuando la
//! completa ya quedó guardada.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    /// Con qué se transcribió; si cambia, nada de lo guardado sirve.
    key: String,
    /// Por muestra inicial del trozo.
    chunks: BTreeMap<usize, Chunk>,
}

#[derive(Serialize, Deserialize)]
struct Chunk {
    /// Huella del audio que se subió.
    audio: u64,
    /// La respuesta de Groq tal cual.
    body: String,
}

pub(crate) struct Checkpoint {
    path: PathBuf,
    saved: Saved,
}

impl Checkpoint {
    /// Lo guardado de `wav`, si se hizo con el mismo modelo, idioma y corte en
    /// trozos.
    pub(crate) fn open(wav: &Path, model: &str, language: Option<&str>, chunk: usize, overlap: usize) -> Self {
        let path = partial_path(wav);
        let language = language.map(str::trim).filter(|l| !l.is_empty()).unwrap_or("auto");
        let key = format!("1|{model}|{language}|{chunk}|{overlap}");
        let saved = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
            .filter(|saved| saved.key == key)
            .unwrap_or_else(|| Saved { key, chunks: BTreeMap::new() });
        Self { path, saved }
    }

    /// La respuesta guardada del trozo que empieza en `start`, si el audio es el mismo.
    pub(crate) fn get(&self, start: usize, audio: u64) -> Option<&str> {
        self.saved
            .chunks
            .get(&start)
            .filter(|chunk| chunk.audio == audio)
            .map(|chunk| chunk.body.as_str())
    }

    /// Guarda un trozo terminado. Si no se puede, la transcripción sigue igual.
    pub(crate) fn put(&mut self, start: usize, audio: u64, body: String) {
        self.saved.chunks.insert(start, Chunk { audio, body });
        let written = serde_json::to_vec(&self.saved)
            .map_err(std::io::Error::from)
            .and_then(|bytes| atic_core::write_atomic(&self.path, &bytes));
        if let Err(error) = written {
            tracing::warn!(%error, path = %self.path.display(), "no se pudo guardar el avance de Groq");
        }
    }
}

/// Huella del audio. Si una versión nueva de Rust la calculara distinto, lo
/// único que pasa es que el trozo se sube de nuevo.
pub(crate) fn audio_hash(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// `mic.wav` (o `mic.flac`) → `mic.groq-partial.json`: comprimir la pista no
/// pierde el avance.
pub(crate) fn partial_path(wav: &Path) -> PathBuf {
    wav.with_extension("groq-partial.json")
}

/// Borra lo guardado de una pista.
pub(crate) fn discard(wav: &Path) {
    let path = partial_path(wav);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!(%error, path = %path.display(), "no se pudo borrar el avance de Groq");
        }
        _ => {}
    }
}
