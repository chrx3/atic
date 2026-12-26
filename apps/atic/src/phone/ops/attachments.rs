//! Los adjuntos que el celular manda para un agente (`FileKind::Attachment`): llegan como
//! archivo, se guardan en `code-attachments/celular/` y después `chat.prompt` o `chat.new`
//! los nombran por el id de su encabezado.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use atic_core::MutexExt;
use atic_sync::FileHeader;

use super::OpError;

/// (celular, id del encabezado) → dónde quedó. Solo dura lo que la pill abierta: un adjunto
/// se nombra segundos después de llegar.
static KEPT: LazyLock<Mutex<HashMap<(String, String), PathBuf>>> = LazyLock::new(Default::default);
/// El celular ve terminado el envío un instante antes de que quede guardado aquí.
const ARRIVE_WAIT: Duration = Duration::from_secs(5);

/// Cuánto se guarda un adjunto: la conversación lo sigue nombrando y el agente puede volver a
/// leerlo semanas después, pero no para siempre.
const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
/// Entre todos, a lo más esto: se van los más viejos.
const KEEP_BYTES: u64 = 2 << 30;
/// Lo de los últimos dos días no se borra aunque pese: recién se mandó.
const KEEP_ALWAYS: Duration = Duration::from_secs(2 * 24 * 3600);
const PRUNE_EVERY: Duration = Duration::from_secs(6 * 3600);

/// La carpeta de un adjunto (o de lo que se guarde junto a ellos), sin crearla.
pub fn folder(id: &str) -> Option<PathBuf> {
    Some(crate::paths::file("code-attachments")?.join("celular").join(atic_sync_safe(id)))
}

/// Guarda un adjunto recién llegado (de `phone-inbox`).
pub fn keep(device: &str, header: &FileHeader, path: PathBuf) {
    prune_old();
    let saved = (|| {
        let dir = folder(&header.id)?;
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

/// Borra los adjuntos viejos, de vez en cuando.
fn prune_old() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock_or_recover();
        if last.is_some_and(|at| at.elapsed() < PRUNE_EVERY) {
            return;
        }
        *last = Some(Instant::now());
    }
    let Some(root) = crate::paths::file("code-attachments").map(|dir| dir.join("celular")) else {
        return;
    };
    let now = SystemTime::now();
    let folders: Vec<(PathBuf, Duration, u64)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let age = now.duration_since(meta.modified().ok()?).unwrap_or_default();
            Some((entry.path(), age, size_of(&entry.path())))
        })
        .collect();
    for path in stale(folders) {
        if let Err(error) = std::fs::remove_dir_all(&path) {
            tracing::warn!(%error, "celular: no se pudo borrar un adjunto viejo");
        }
    }
}

fn size_of(dir: &Path) -> u64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| entry.metadata().ok()).map(|meta| meta.len()).sum()
}

/// Cuáles se van, de la edad y el peso de cada carpeta: las de más de un mes y, si el resto
/// pasa del tope, las más viejas.
fn stale(mut folders: Vec<(PathBuf, Duration, u64)>) -> Vec<PathBuf> {
    // La más nueva primero: se cuenta el peso de las que quedan.
    folders.sort_by_key(|(_, age, _)| *age);
    let mut kept = 0u64;
    folders
        .into_iter()
        .filter_map(|(path, age, size)| {
            let over = kept.saturating_add(size) > KEEP_BYTES && age > KEEP_ALWAYS;
            if age > KEEP_FOR || over {
                return Some(path);
            }
            kept = kept.saturating_add(size);
            None
        })
        .collect()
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
    fn se_borran_los_adjuntos_de_mas_de_un_mes_y_los_mas_viejos_si_pesan_demasiado() {
        let day = |n: u64| Duration::from_secs(n * 24 * 3600);
        let folder = |name: &str, age: u64, size: u64| (PathBuf::from(name), day(age), size);
        let gone = stale(vec![folder("antiguo", 31, 1), folder("semana", 7, 1), folder("ayer", 1, 1)]);
        assert_eq!(gone, vec![PathBuf::from("antiguo")]);
        // Lo recién mandado se queda aunque pase el tope; lo demás, de lo más viejo a lo nuevo.
        let gone = stale(vec![folder("hoy", 0, KEEP_BYTES), folder("tres", 3, KEEP_BYTES / 2), folder("diez", 10, 1)]);
        assert_eq!(gone, vec![PathBuf::from("tres"), PathBuf::from("diez")]);
    }

    #[test]
    fn el_id_de_un_adjunto_no_sale_de_su_carpeta() {
        assert_eq!(atic_sync_safe("../../etc"), "etc");
        assert_eq!(atic_sync_safe("a1-b_2"), "a1-b_2");
        assert_eq!(atic_sync_safe("/"), "adjunto");
    }
}
