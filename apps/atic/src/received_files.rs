//! Lo último que pasaron otros equipos por kvm (`computers.rs`): quién lo
//! mandó, cuándo, para qué (arrastrado a Descargas o copiado para pegar) y las
//! rutas. Vive en memoria y en `kvm/received.json`, al lado de `share.json`,
//! para sobrevivir a reiniciar la pill. Solo lógica pura y disco: cómo se ve
//! va en `computers_notch.rs` y `computers_settings.rs`.
//!
//! Las entradas con archivos que ya no existen (el usuario los movió o los
//! borró) se podan al leer: la entrada se muestra si le queda alguno.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use atic_kvm::files::Purpose;
use serde::{Deserialize, Serialize};

use crate::i18n::{t, tf};

/// Cuántos se guardan y se muestran, del más nuevo al más viejo.
pub const MAX_RECEIVED: usize = 30;
/// En el notch caben pocas filas compactas: el resto está en Ajustes → Computadores.
pub const NOTCH_SHOWN: usize = 3;
/// Lo que dura el resaltado de la entrada nueva en el notch.
pub const FRESH_SECS: u64 = 8;
/// El archivo, junto a `share.json`.
pub const FILE_NAME: &str = "received.json";

/// Una llegada: del equipo `peer`, a esta hora, con este fin y estas rutas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedFile {
    pub peer: String,
    pub at_millis: u64,
    pub purpose: Purpose,
    pub paths: Vec<PathBuf>,
}

/// Ahora, en milisegundos desde el epoch (así se guarda en el json).
pub fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Minutos enteros desde `at` hasta `now` (nunca negativos).
pub fn minutes_since(now: u64, at: u64) -> u64 {
    now.saturating_sub(at) / 60_000
}

/// Guarda la entrada al principio, acotando a `MAX_RECEIVED`.
pub fn push(files: &mut Vec<ReceivedFile>, entry: ReceivedFile) {
    files.insert(0, entry);
    files.truncate(MAX_RECEIVED);
}

/// El nombre del primer archivo y cuántos más hay («informe.pdf», 2).
pub fn title(paths: &[PathBuf]) -> (String, usize) {
    let first = paths.first().map(|p| display_name(p)).unwrap_or_default();
    (first, paths.len().saturating_sub(1))
}

/// Lo que se muestra de una ruta: su nombre, o la ruta entera si no tiene.
pub fn display_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// Lee el archivo; saca las rutas que ya no existen y las entradas vacías.
pub fn load(dir: &Path) -> Vec<ReceivedFile> {
    let files: Vec<ReceivedFile> =
        std::fs::read(dir.join(FILE_NAME)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let mut out = Vec::with_capacity(files.len().min(MAX_RECEIVED));
    for mut entry in files.into_iter().take(MAX_RECEIVED) {
        entry.paths.retain(|p| p.exists());
        if !entry.paths.is_empty() {
            out.push(entry);
        }
    }
    out
}

/// Guarda la lista (también vacía, que es como se limpia).
pub fn save(dir: &Path, files: &[ReceivedFile]) {
    let _ = std::fs::create_dir_all(dir);
    match serde_json::to_string_pretty(files) {
        Ok(json) => {
            if let Err(error) = atic_core::write_atomic_str(&dir.join(FILE_NAME), &json) {
                tracing::warn!(%error, "computadores: no se pudo guardar received.json");
            }
        }
        Err(error) => tracing::warn!(%error, "computadores: received.json"),
    }
}

/// Lo que el notch muestra sin abrir Ajustes: las más recientes, ya acotadas.
pub fn shown(files: &[ReceivedFile]) -> &[ReceivedFile] {
    files.get(..NOTCH_SHOWN.min(files.len())).unwrap_or(&[])
}

/// Cuántas quedan fuera del notch (para «Ver todos (N)»).
pub fn extra(files: &[ReceivedFile]) -> usize {
    files.len().saturating_sub(NOTCH_SHOWN)
}

/// «informe.pdf» o «informe.pdf y 2 más»: lo que llegó, en una frase.
pub fn received_title(file: &ReceivedFile) -> String {
    let (first, extra) = title(&file.paths);
    if extra == 0 { first } else { tf("pill.kvm.receivedAndMore", &[("name", &first), ("n", &extra)]) }
}

/// «Llegó informe.pdf desde LENOVO» o «Llegaron 3 archivos desde LENOVO».
pub fn fresh_banner(file: &ReceivedFile) -> String {
    let count = file.paths.len();
    if count <= 1 {
        let (first, _) = title(&file.paths);
        tf("pill.kvm.receivedNewOne", &[("name", &first), ("peer", &file.peer)])
    } else {
        tf("pill.kvm.receivedNewMany", &[("count", &count), ("peer", &file.peer)])
    }
}

/// «ahora», «hace 2 min», «hace 3 h» o «hace 2 d».
pub fn ago(at_millis: u64) -> String {
    let mins = minutes_since(now_millis(), at_millis);
    if mins < 1 {
        t("pill.kvm.receivedAgoNow").to_string()
    } else if mins < 60 {
        tf("pill.kvm.receivedAgoMin", &[("n", &mins)])
    } else if mins < 24 * 60 {
        tf("pill.kvm.receivedAgoHour", &[("n", &(mins / 60))])
    } else {
        tf("pill.kvm.receivedAgoDay", &[("n", &(mins / 60 / 24))])
    }
}

/// El subtítulo de la fila: de qué equipo, hace cuánto y dónde quedó.
pub fn subtitle(file: &ReceivedFile) -> String {
    let key = match file.purpose {
        Purpose::Drop => "pill.kvm.receivedViaDrop",
        Purpose::Clipboard => "pill.kvm.receivedViaClipboard",
        // Las reuniones traspasadas no entran a esta lista.
        Purpose::Migration => "pill.kvm.receivedViaDrop",
    };
    tf(key, &[("peer", &file.peer), ("ago", &ago(file.at_millis))])
}

/// Qué abrir con «Abrir»: el archivo si es uno, su carpeta si son varios.
pub fn open_target(paths: &[PathBuf]) -> Option<PathBuf> {
    match paths {
        [one] => Some(one.clone()),
        [first, ..] => first.parent().map(Path::to_path_buf),
        [] => None,
    }
}

/// Qué mostrar con «Mostrar en carpeta»: lo primero que siga existiendo.
pub fn reveal_target(paths: &[PathBuf]) -> Option<&PathBuf> {
    paths.iter().find(|p| p.exists())
}

/// Lo que copia «Copiar ruta»: una ruta por línea.
pub fn copy_text(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pill-received-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(peer: &str, at: u64, paths: Vec<PathBuf>) -> ReceivedFile {
        ReceivedFile { peer: peer.into(), at_millis: at, purpose: Purpose::Drop, paths }
    }

    #[test]
    fn el_notch_muestra_3_y_cuenta_el_resto() {
        let mut files = Vec::new();
        for i in 0..5 {
            push(&mut files, entry(&format!("pc{i}"), i, vec![PathBuf::from(format!("/tmp/a{i}"))]));
        }
        // Las 3 más nuevas, en orden.
        let seen = shown(&files);
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].peer, "pc4");
        assert_eq!(seen[2].peer, "pc2");
        assert_eq!(extra(&files), 2);
        // Con menos de 3 no sobra ninguna.
        let few = &files[..2];
        assert_eq!(shown(few).len(), 2);
        assert_eq!(extra(few), 0);
        assert!(shown(&[]).is_empty());
        assert_eq!(extra(&[]), 0);
    }

    #[test]
    fn se_acota_a_los_30_mas_nuevos() {
        let mut files = Vec::new();
        for i in 0..35 {
            push(&mut files, entry(&format!("pc{i}"), i, vec![PathBuf::from(format!("/tmp/a{i}"))]));
        }
        assert_eq!(files.len(), MAX_RECEIVED);
        // El último en llegar va primero.
        assert_eq!(files[0].peer, "pc34");
        assert_eq!(files[MAX_RECEIVED - 1].peer, "pc5");
    }

    #[test]
    fn abrir_uno_es_el_archivo_y_varios_su_carpeta() {
        let one = vec![PathBuf::from("/tmp/informe.pdf")];
        assert_eq!(open_target(&one), Some(PathBuf::from("/tmp/informe.pdf")));
        let two = vec![PathBuf::from("/tmp/carpeta/a.png"), PathBuf::from("/tmp/carpeta/b.png")];
        assert_eq!(open_target(&two), Some(PathBuf::from("/tmp/carpeta")));
        let empty: Vec<PathBuf> = vec![];
        assert_eq!(open_target(&empty), None);
    }

    #[test]
    fn el_titulo_dice_el_primero_y_cuantos_mas() {
        let one = vec![PathBuf::from("/tmp/informe.pdf")];
        assert_eq!(title(&one), ("informe.pdf".to_string(), 0));
        let three = vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.png"), PathBuf::from("/tmp/c.png")];
        assert_eq!(title(&three), ("a.png".to_string(), 2));
        let empty: Vec<PathBuf> = vec![];
        assert_eq!(title(&empty), (String::new(), 0));
    }

    #[test]
    fn los_minutos_nunca_son_negativos() {
        assert_eq!(minutes_since(1_000_000, 1_000_000), 0);
        assert_eq!(minutes_since(1_000_000, 1_000_000 - 59_999), 0);
        assert_eq!(minutes_since(1_000_000, 1_000_000 - 120_000), 2);
        assert_eq!(minutes_since(100, 9_999_999), 0);
    }

    #[test]
    fn al_cargar_salen_los_que_ya_no_existen() {
        let dir = temp("carga");
        let keep = dir.join("sigue.pdf");
        std::fs::write(&keep, "x").unwrap();
        let gone = dir.join("borrado.pdf");
        let files = vec![
            entry("pc", 3, vec![keep.clone(), gone.clone()]),
            entry("pc", 2, vec![gone.clone()]),
            entry("pc", 1, vec![]),
        ];
        save(&dir, &files);
        let back = load(&dir);
        // La primera queda con el que sigue; las otras dos se caen.
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].paths, vec![keep]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn se_guarda_y_se_lee_y_lo_roto_da_vacio() {        let dir = temp("roto");
        assert_eq!(load(&dir), Vec::new());
        std::fs::write(dir.join(FILE_NAME), "{no json").unwrap();
        assert_eq!(load(&dir), Vec::new());
        let keep = dir.join("a.txt");
        std::fs::write(&keep, "x").unwrap();
        let files = vec![entry("LENOVO", 7, vec![keep.clone()])];
        save(&dir, &files);
        assert_eq!(load(&dir), files);
        // Limpiar es guardar vacío.
        save(&dir, &[]);
        assert_eq!(load(&dir), Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
