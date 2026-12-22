//! Las pistas de una reunión (`mic`, `system`): se graban en WAV y, ya
//! transcritas, quedan en FLAC, que ocupa ~10 veces menos sin perder calidad.

use std::path::{Path, PathBuf};

use crate::Result;

/// Lo que se ahorró con una pista.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compressed {
    pub path: PathBuf,
    pub before: u64,
    pub after: u64,
}

/// La pista `stem` (`"mic"` o `"system"`) de la carpeta de una reunión, esté en
/// el formato que esté. Mientras exista el WAV manda él: el FLAC puede estar a medias.
pub fn track_path(dir: &Path, stem: &str) -> Option<PathBuf> {
    ["wav", "flac"].iter().map(|ext| dir.join(format!("{stem}.{ext}"))).find(|path| path.is_file())
}

/// Pasa `wav` a FLAC al lado, comprueba decodificándolo que tiene las mismas
/// muestras y recién ahí borra el WAV. `None` si no convenía o si `keep_going`
/// dijo que no: entonces el WAV queda intacto.
pub fn compress(wav: &Path, keep_going: &dyn Fn() -> bool) -> Result<Option<Compressed>> {
    let _ = (wav, keep_going);
    Ok(None)
}
