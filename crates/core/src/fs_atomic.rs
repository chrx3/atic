//! Escribir un archivo entero, o no escribirlo.
//!
//! # Por qué no alcanza `fs::write`
//!
//! `fs::write` trunca el archivo y **después** escribe. Entre esas dos cosas el
//! archivo existe con cero bytes, y si el proceso muere ahí —cierre forzado,
//! batería, un pánico en otro hilo— eso es lo que queda en disco para siempre.
//!
//! No es teórico para Atic: `config.json` se reescribe con cada cambio en
//! Ajustes, y `Config::load` está escrito para *no fallar* ante un JSON roto
//! —devuelve los valores por defecto—, así que el usuario no vería un error:
//! vería su configuración en blanco, sin ninguna pista de qué pasó. Lo mismo
//! vale para una transcripción o un resumen, que además no se pueden rehacer
//! sin volver a gastar el modelo.
//!
//! # Cómo se resuelve
//!
//! Se escribe un `.tmp` al lado, se lo baja a disco, y recién ahí se lo mueve
//! encima del destino. `rename` sobre el mismo volumen es atómico tanto en
//! NTFS como en APFS: cualquier lector ve el archivo viejo entero o el nuevo
//! entero, nunca uno a medias. El `.tmp` va en el **mismo directorio** por eso:
//! desde el temporal del sistema, `rename` cruzaría volúmenes y dejaría de ser
//! atómico para pasar a ser copiar y borrar.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Escribe `bytes` en `path` de forma atómica.
///
/// El `sync_all` antes del `rename` no es de más: sin él el sistema puede tener
/// el rename aplicado y el contenido todavía en caché, y un corte de luz deja
/// el archivo nuevo lleno de ceros. Es el modo de fallo clásico de este patrón
/// cuando se lo escribe apurado.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;

    // El nombre del temporal cuelga del destino para que dos escrituras a
    // archivos distintos del mismo directorio no se pisen.
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("atic-tmp");
    let tmp = dir.join(format!(".{name}.tmp"));

    {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    // En Windows `rename` reemplaza el destino (`MOVEFILE_REPLACE_EXISTING`),
    // igual que en Unix. Si falla, el original sigue intacto: es justamente lo
    // que se quería.
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            // No dejar basura si el movimiento no salió.
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Igual que [`write_atomic`], para texto.
pub fn write_atomic_str(path: &Path, text: &str) -> std::io::Result<()> {
    write_atomic(path, text.as_bytes())
}

/// Como [`write_atomic`], sin esperar a que baje al disco: para lo que se guarda seguido
/// desde el hilo de la interfaz (borradores, marcas), donde `sync_all` se notaría.
///
/// Si el proceso muere, queda el archivo viejo entero o el nuevo entero. Un corte de luz sí
/// podría dejarlo dañado; para eso está [`load_json`], que aparta el dañado en vez de pisarlo.
pub fn write_swap(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("atic-tmp");
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Cuántas copias de un archivo dañado se guardan.
const BROKEN_COPIES: usize = 3;

/// Deja una copia de `path` al lado (`<nombre>.invalido`, `.invalido-2`…): quien no lo pudo
/// leer va a escribir encima, y así lo del usuario se puede recuperar. La misma versión se
/// copia una sola vez, y las copias anteriores no se pisan.
pub fn keep_broken(path: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(path).ok()?;
    let name = path.file_name()?.to_str()?;
    for n in 1..=BROKEN_COPIES {
        let copy = path.with_file_name(if n == 1 { format!("{name}.invalido") } else { format!("{name}.invalido-{n}") });
        match std::fs::read(&copy) {
            Ok(old) if old == bytes => return Some(copy),
            Ok(_) => continue,
            Err(_) => return std::fs::copy(path, &copy).ok().map(|_| copy),
        }
    }
    None
}

/// Lee un JSON del usuario. `None` si no existe o no se entiende; en ese caso queda una copia
/// ([`keep_broken`]) antes de que el próximo guardado lo reemplace.
pub fn load_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(value) => Some(value),
        Err(error) => {
            let copy = keep_broken(path);
            tracing::warn!(%error, archivo = %path.display(), copia = ?copy, "archivo ilegible: se parte de cero");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_json_danado_se_aparta_y_no_se_pierde() {
        let dir = temp_dir();
        let path = dir.join("datos.json");
        std::fs::write(&path, r#"{"a": 1,"#).unwrap();
        assert_eq!(load_json::<serde_json::Value>(&path), None);
        assert_eq!(load_json::<serde_json::Value>(&path), None);
        write_swap(&path, b"{}").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("datos.json.invalido")).unwrap(), r#"{"a": 1,"#);
        assert!(!dir.join("datos.json.invalido-2").exists(), "la misma versión se copia una vez");
        // Otro daño distinto no pisa la primera copia.
        std::fs::write(&path, "otro").unwrap();
        assert_eq!(load_json::<serde_json::Value>(&path), None);
        assert_eq!(std::fs::read_to_string(dir.join("datos.json.invalido")).unwrap(), r#"{"a": 1,"#);
        assert_eq!(std::fs::read_to_string(dir.join("datos.json.invalido-2")).unwrap(), "otro");
        std::fs::remove_dir_all(&dir).ok();
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-atomic-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_a_new_file() {
        let dir = temp_dir();
        let path = dir.join("nuevo.json");
        write_atomic_str(&path, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn replaces_an_existing_file() {
        let dir = temp_dir();
        let path = dir.join("existente.json");
        std::fs::write(&path, "viejo").unwrap();
        write_atomic_str(&path, "nuevo").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "nuevo");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn leaves_no_temporary_behind() {
        let dir = temp_dir();
        write_atomic_str(&dir.join("a.json"), "1").unwrap();
        let sobrantes: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(sobrantes.is_empty(), "quedó basura: {sobrantes:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn creates_the_parent_directory() {
        let dir = temp_dir();
        let path = dir.join("sub").join("hondo").join("x.json");
        write_atomic_str(&path, "ok").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ok");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Dos archivos del mismo directorio no comparten temporal: si lo
    /// compartieran, escribirlos a la vez dejaría uno con el contenido del otro.
    #[test]
    fn different_targets_use_different_temporaries() {
        let dir = temp_dir();
        write_atomic_str(&dir.join("uno.json"), "1").unwrap();
        write_atomic_str(&dir.join("dos.json"), "2").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("uno.json")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(dir.join("dos.json")).unwrap(), "2");
        std::fs::remove_dir_all(&dir).ok();
    }
}
