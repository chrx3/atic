//! «Mandar al celular» de las herramientas (estante de capturas, portapapeles,
//! Reuniones, archivos de Atic Code). Todo pasa por el registro de acciones
//! (`phone.send_file` y `phone.send_text`) y no por `crate::phone`, para que
//! tenga los mismos permisos, la misma validación y el mismo registro de uso que
//! cuando lo pide un agente.
//!
//! Las funciones bloquean: llámalas fuera del hilo de la UI
//! (`cx.background_spawn`). En Atic Code (otro proceso en macOS) la acción se
//! reenvía sola a la pill, que es donde vive el celular.

use std::path::Path;

use serde_json::{json, Value};

use crate::actions::{self, Requester};
use crate::i18n::{t, tf};

/// Cómo se manda un texto: tal cual al portapapeles del celular, o como archivo
/// si no cabe ahí (`MAX_CLIP_BYTES`).
#[derive(Debug, PartialEq, Eq)]
enum TextPlan {
    Text,
    File,
}

fn plan(text: &str) -> TextPlan {
    if text.len() <= atic_sync::MAX_CLIP_BYTES {
        TextPlan::Text
    } else {
        TextPlan::File
    }
}

/// La entrada de `phone.send_file`. Una ruta que no es UTF-8 no cabe en el JSON.
fn file_input(path: &Path) -> Result<Value, String> {
    let path = path.to_str().ok_or_else(|| t("pill.phoneShare.badPath").to_string())?;
    Ok(json!({ "path": path }))
}

/// El motivo ya como frase para la persona: «No se pudo mandar al celular: …».
fn failed(error: &str) -> String {
    tf("pill.phoneShare.failed", &[("error", &error)])
}

fn run(tool: &'static str, id: &str, input: Value) -> Result<(), String> {
    actions::run(id, input, &Requester::Tool(tool)).map(|_| ()).map_err(|fault| failed(&fault.message))
}

/// Manda un archivo al celular. `Ok` es que el envío empezó: el archivo termina
/// de llegar en segundo plano y la pill avisa cómo terminó.
pub fn send_file(tool: &'static str, path: &Path) -> Result<(), String> {
    let input = file_input(path).map_err(|error| failed(&error))?;
    run(tool, "phone.send_file", input)
}

/// Deja un texto en el portapapeles del celular. Si es más largo de lo que ahí
/// cabe, va como un archivo de texto llamado `file_name`.
pub fn send_text(tool: &'static str, text: &str, file_name: &str) -> Result<(), String> {
    match plan(text) {
        TextPlan::Text => run(tool, "phone.send_text", json!({ "text": text })),
        TextPlan::File => {
            let path = temp_text_file(text, file_name).map_err(|error| failed(&error.to_string()))?;
            send_file(tool, &path)
        }
    }
}

/// Cuánto queda un texto largo en la carpeta temporal: lo justo para que el
/// envío (que sigue en segundo plano) termine de leerlo.
const TEMP_KEEP: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Deja `text` en un archivo propio dentro de `atic-phone` (solo para este
/// usuario), en una carpeta nueva por envío para que dos seguidos no se pisen
/// y el celular reciba el nombre tal cual. De paso borra los de envíos viejos.
fn temp_text_file(text: &str, file_name: &str) -> std::io::Result<std::path::PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = std::env::temp_dir().join("atic-phone");
    create_private_dir(&root)?;
    clean_old(&root);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = root.join(format!("{stamp}-{}-{n}", std::process::id()));
    create_private_dir(&dir)?;
    let name = Path::new(file_name).file_name().map(|name| name.to_owned()).unwrap_or_else(|| "texto.txt".into());
    let path = dir.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options.open(&path)?.write_all(text.as_bytes())?;
    Ok(path)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Borra las carpetas de envíos de hace más de `TEMP_KEEP`.
fn clean_old(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > TEMP_KEEP);
        if old && entry.path().is_dir() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_texto_corto_va_tal_cual_y_uno_largo_como_archivo() {
        assert_eq!(plan("hola"), TextPlan::Text);
        assert_eq!(plan(&"a".repeat(atic_sync::MAX_CLIP_BYTES)), TextPlan::Text);
        assert_eq!(plan(&"a".repeat(atic_sync::MAX_CLIP_BYTES + 1)), TextPlan::File);
    }

    #[test]
    fn la_entrada_de_un_archivo_lleva_su_ruta() {
        let input = file_input(Path::new("/tmp/captura.png")).unwrap();
        assert_eq!(input, json!({ "path": "/tmp/captura.png" }));
    }

    #[test]
    fn dos_textos_largos_seguidos_no_se_pisan() {
        let a = temp_text_file("uno", "Texto.txt").unwrap();
        let b = temp_text_file("dos", "Texto.txt").unwrap();
        assert_ne!(a, b);
        assert_eq!(a.file_name(), b.file_name());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "uno");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "dos");
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
        let _ = std::fs::remove_dir_all(b.parent().unwrap());
    }

    #[test]
    fn el_motivo_del_error_llega_a_la_frase() {
        assert!(failed("No hay un celular conectado.").contains("No hay un celular conectado."));
    }
}
