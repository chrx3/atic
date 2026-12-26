//! Los adjuntos que el celular manda para un agente (`FileKind::Attachment`): llegan como
//! archivo, se guardan en `code-attachments/celular/` y después `chat.prompt` o `chat.new`
//! los nombran por el id de su encabezado.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::MutexExt;
use atic_sync::FileHeader;

use super::OpError;

/// (celular, id del encabezado) → dónde quedó. Solo dura lo que la pill abierta: un adjunto
/// se nombra segundos después de llegar.
static KEPT: LazyLock<Mutex<HashMap<(String, String), PathBuf>>> = LazyLock::new(Default::default);
/// El celular ve terminado el envío un instante antes de que quede guardado aquí.
const ARRIVE_WAIT: Duration = Duration::from_secs(5);

/// Guarda un adjunto recién llegado (de `phone-inbox`).
pub fn keep(device: &str, header: &FileHeader, path: PathBuf) {
    let saved = (|| {
        let dir = crate::paths::file("code-attachments")?.join("celular").join(atic_sync_safe(&header.id));
        std::fs::create_dir_all(&dir).ok()?;
        let target = dir.join(atic_sync::proto::safe_file_name(&header.name));
        // `rename` no cruza volúmenes: si falla, copiar y borrar.
        std::fs::rename(&path, &target).or_else(|_| std::fs::copy(&path, &target).and_then(|_| std::fs::remove_file(&path))).ok()?;
        Some(target)
    })();
    match saved {
        Some(target) => {
            KEPT.lock_or_recover().insert((device.to_string(), header.id.clone()), target);
        }
        None => tracing::warn!(name = %header.name, "celular: no se pudo guardar un adjunto"),
    }
}

/// El id lo pone el celular y aquí es una carpeta: solo letras, números y guiones.
fn atic_sync_safe(id: &str) -> String {
    let clean: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(64).collect();
    if clean.is_empty() { "adjunto".into() } else { clean }
}

/// Dónde quedaron los adjuntos `ids` de ese celular, en orden. Espera un momento a los que
/// vienen llegando; si falta alguno, no se manda nada a medias.
pub async fn take(device: &str, ids: &[String]) -> Result<Vec<PathBuf>, OpError> {
    let started = Instant::now();
    loop {
        let found: Option<Vec<PathBuf>> = {
            let kept = KEPT.lock_or_recover();
            ids.iter().map(|id| kept.get(&(device.to_string(), id.clone())).filter(|p| p.is_file()).cloned()).collect()
        };
        if let Some(found) = found {
            return Ok(found);
        }
        if started.elapsed() >= ARRIVE_WAIT {
            return Err(OpError::not_found(crate::i18n::t("pill.phone.op.attachmentGone")));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_id_de_un_adjunto_no_sale_de_su_carpeta() {
        assert_eq!(atic_sync_safe("../../etc"), "etc");
        assert_eq!(atic_sync_safe("a1-b_2"), "a1-b_2");
        assert_eq!(atic_sync_safe("/"), "adjunto");
    }
}
