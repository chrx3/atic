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
            let dir = std::env::temp_dir().join("atic-phone");
            std::fs::create_dir_all(&dir).map_err(|error| failed(&error.to_string()))?;
            let path = dir.join(file_name);
            std::fs::write(&path, text).map_err(|error| failed(&error.to_string()))?;
            send_file(tool, &path)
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
    fn el_motivo_del_error_llega_a_la_frase() {
        assert!(failed("No hay un celular conectado.").contains("No hay un celular conectado."));
    }
}
