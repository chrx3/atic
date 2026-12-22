//! Pasar las reuniones de un equipo a otro: qué hay que mandar, qué le falta al
//! que recibe y cómo entra lo que llegó. Aquí no hay red: de eso se encarga
//! `atic-kvm`.
//!
//! Solo se copia y se suma: el origen no cambia, y al que recibe no se le
//! reemplaza ningún archivo. Título, fecha y duración viven en la base y no en
//! la carpeta, así que cada reunión viaja con su fila.
//!
//! Los demás datos (capturas, textos, tablero y ajustes) viajan igual, como un
//! [`Item`] por clase con un id reservado: ver `migrate/data.rs` y
//! `migrate/settings.rs`.
//!
//! Lo que viene de la red o de una carpeta (ids, nombres, tamaños, JSON) no es
//! confiable: se revisa antes de tocar el disco, y nada se escribe fuera de la
//! carpeta de datos.

mod data;
mod settings;

pub(crate) use data::{allowed_name, captures_id, fold_previous, same_content};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Error as IoError, ErrorKind};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::{AppDirs, Db, Recording, RecordingStatus};

/// Un archivo de la carpeta de una reunión.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
}

/// Qué es lo que viaja en un [`Item`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Meeting,
    /// Las capturas de pantalla (`captures/`).
    Captures,
    /// Textos: los fragmentos propios y el bloc.
    Texts,
    /// El tablero de Flip (`notes/atic-tablero`).
    Board,
    /// Los ajustes que sirven en otro equipo, sin claves ni dispositivos.
    Settings,
}

/// Una reunión: su fila de la base y los archivos de su carpeta. Los demás datos
/// (`kind`) viajan igual, con una fila de relleno: de ella solo vale el `id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    #[serde(default)]
    pub kind: Kind,
    pub recording: Recording,
    pub files: Vec<FileInfo>,
    /// El id que le puso el celular, si vino de ahí (`phone-meetings.json`): así no
    /// se duplica al vincular ese celular con el equipo nuevo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone_id: Option<String>,
}

/// Los ids reservados para lo que no es una reunión. Las capturas se parten en
/// varios: `atic-capturas`, `atic-capturas-2`…
const CAPTURES_ID: &str = "atic-capturas";
const TEXTS_ID: &str = "atic-textos";
const BOARD_ID: &str = "atic-tablero";
const SETTINGS_ID: &str = "atic-ajustes";

/// Lo que la persona eligió llevar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// `None`: sin reuniones.
    pub meetings: Option<Scope>,
    pub captures: bool,
    pub texts: bool,
    pub board: bool,
    /// Lo único que cambia algo del que recibe: apagado por omisión en la interfaz.
    pub settings: bool,
}

/// Lo que le falta de una reunión al equipo que recibe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Want {
    pub id: String,
    pub files: Vec<String>,
}

/// Cuánto se copia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Full,
    /// Sin audio: transcripciones, resúmenes y notas.
    TextOnly,
}

/// Qué pasó al importar una reunión.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imported {
    /// No estaba.
    Added,
    /// Estaba, y llegó algo que le faltaba.
    Completed,
    /// No había nada que sumar.
    AlreadyThere,
}

/// Las reuniones de este equipo, para ofrecérselas al otro.
pub fn inventory(db: &Db, dirs: &AppDirs, scope: Scope) -> Result<Vec<Item>> {
    // De id de reunión a id del celular.
    let phones: HashMap<String, String> = match phone_index(dirs) {
        Ok(index) => index.into_iter().map(|(phone, meeting)| (meeting, phone)).collect(),
        Err(error) => {
            tracing::warn!(%error, "no se leyó phone-meetings.json");
            HashMap::new()
        }
    };
    let mut items = Vec::new();
    for recording in db.list_recordings()? {
        if !is_safe_id(&recording.id) || reserved_kind(&recording.id).is_some() {
            tracing::warn!(id = %recording.id, "reunión con un id que no se puede pasar a otro equipo");
            continue;
        }
        let mut files = folder_files(&dirs.recording_dir(&recording.id))?;
        drop_twins(&mut files);
        let phone_id = phones.get(&recording.id).filter(|id| is_phone_id(id)).cloned();
        let mut item = Item { kind: Kind::Meeting, recording, files, phone_id };
        if scope == Scope::TextOnly {
            drop_audio(&mut item);
        }
        item.recording.status = settled(item.recording.status);
        items.push(item);
    }
    Ok(items)
}

/// Deja una reunión sin su audio ni las pistas de su fila.
pub(crate) fn drop_audio(item: &mut Item) {
    let tracks = [item.recording.mic_path.take(), item.recording.system_path.take()];
    item.files.retain(|file| !is_audio(&file.name) && !tracks.iter().flatten().any(|track| *track == file.name));
}

/// Las pistas de una reunión se graban en WAV y después se comprimen a FLAC: con
/// cualquiera de los dos nombres son la misma. El otro nombre de `name`, si es una.
pub(crate) fn track_twin(name: &str) -> Option<&'static str> {
    match name {
        "mic.wav" => Some("mic.flac"),
        "mic.flac" => Some("mic.wav"),
        "system.wav" => Some("system.flac"),
        "system.flac" => Some("system.wav"),
        _ => None,
    }
}

/// Si en `dir` está la pista `name` en su otro formato.
fn has_twin(dir: &Path, name: &str) -> bool {
    track_twin(name).is_some_and(|twin| std::fs::symlink_metadata(dir.join(twin)).is_ok())
}

/// Si quedaron las dos formas de una pista (un corte al comprimirla), viaja solo
/// el WAV: es el que manda.
fn drop_twins(files: &mut Vec<FileInfo>) {
    let waves: Vec<&str> = files.iter().filter(|f| f.name.ends_with(".wav")).filter_map(|f| track_twin(&f.name)).collect();
    files.retain(|file| !waves.contains(&file.name.as_str()));
}

/// Todo lo elegido: las reuniones y un [`Item`] por cada clase de datos que tenga algo.
pub fn inventory_all(db: &Db, dirs: &AppDirs, selection: &Selection) -> Result<Vec<Item>> {
    inventory_into(db, dirs, selection, &outbox_dir(dirs))
}

/// [`inventory_all`] dejando lo que hay que armar en `out`.
pub(crate) fn inventory_into(db: &Db, dirs: &AppDirs, selection: &Selection, out: &Path) -> Result<Vec<Item>> {
    let mut items = match selection.meetings {
        Some(scope) => inventory(db, dirs, scope)?,
        None => Vec::new(),
    };
    items.extend(data::inventory(dirs, selection, out)?);
    Ok(items)
}

/// Lo que pesa todo lo ofrecido.
pub fn total_bytes(items: &[Item]) -> u64 {
    items.iter().flat_map(|item| &item.files).fold(0, |sum, file| sum.saturating_add(file.size))
}

/// Lo que falta aquí de lo que ofrece el otro equipo; vacío si ya está todo.
///
/// Una reunión que no está se pide entera (sin archivos, va con `files` vacío);
/// una que ya está, solo lo que le falte, así se puede pasar primero el texto y
/// después el audio. Lo que no se pueda escribir aquí se deja fuera.
pub fn wanted(db: &Db, dirs: &AppDirs, items: &[Item]) -> Result<Vec<Want>> {
    let phones = phone_index(dirs).ok();
    let mut seen = HashSet::new();
    let mut want = Vec::new();
    for item in items {
        let id = &item.recording.id;
        if !is_valid_item(item) || !seen.insert(id.to_ascii_lowercase()) {
            continue;
        }
        if item.kind != Kind::Meeting {
            let files = data::wanted(dirs, item);
            if !files.is_empty() {
                want.push(Want { id: id.clone(), files });
            }
            continue;
        }
        let known = db.find_recording_id(id)?;
        // En Windows y macOS serían la misma carpeta que la de otra reunión.
        if known.as_ref().is_some_and(|known| known != id) {
            continue;
        }
        let dir = dirs.recording_dir(id);
        let mut names = HashSet::new();
        let files: Vec<String> = item
            .files
            .iter()
            // La misma pista no se pide dos veces, venga o esté en el formato que sea.
            .filter(|file| {
                is_transferable(&file.name)
                    && track_twin(&file.name).is_none_or(|twin| !names.contains(twin))
                    && names.insert(file.name.to_lowercase())
            })
            .filter(|file| {
                known.is_none()
                    || (std::fs::symlink_metadata(dir.join(&file.name)).is_err() && !has_twin(&dir, &file.name))
            })
            .map(|file| file.name.clone())
            .collect();
        // Sin archivos que traer, todavía puede faltar anotar el id del celular.
        let new_phone = item.phone_id.as_ref().filter(|phone| is_phone_id(phone));
        let new_phone = new_phone.zip(phones.as_ref()).is_some_and(|(phone, index)| !index.contains_key(phone));
        if known.is_some() && files.is_empty() && !new_phone {
            continue;
        }
        want.push(Want { id: id.clone(), files });
    }
    Ok(want)
}

/// Lo que pesa lo que se pidió.
pub fn wanted_bytes(items: &[Item], want: &[Want]) -> u64 {
    let mut sizes = HashMap::new();
    for item in items {
        for file in &item.files {
            sizes.entry((item.recording.id.as_str(), file.name.as_str())).or_insert(file.size);
        }
    }
    want.iter()
        .flat_map(|want| want.files.iter().map(|name| (want.id.as_str(), name.as_str())))
        .filter_map(|key| sizes.get(&key))
        .fold(0, |sum, size| sum.saturating_add(*size))
}

/// Las rutas de lo que pidió el otro equipo, en el que manda. El pedido llega
/// por la red: solo sale lo que está en `items`, lo que se le ofreció.
pub fn sources(dirs: &AppDirs, items: &[Item], want: &Want) -> Result<Vec<PathBuf>> {
    let item = items
        .iter()
        .find(|item| item.recording.id == want.id && is_valid_item(item))
        .ok_or_else(|| invalid("id", &want.id))?;
    let dir = match item.kind {
        Kind::Meeting => dirs.recording_dir(&item.recording.id),
        _ => data::source_dir(dirs, item, &outbox_dir(dirs))?,
    };
    let mut seen = HashSet::new();
    want.files
        .iter()
        .filter(|name| seen.insert(name.to_lowercase()))
        .map(|name| {
            if !data::allowed_name(item.kind, name) || !item.files.iter().any(|file| file.name == *name) {
                return Err(invalid("archivo", name));
            }
            let path = dir.join(name);
            // Pudo cambiar por un enlace desde que se armó la oferta.
            if !std::fs::symlink_metadata(&path)?.is_file() {
                return Err(invalid("archivo", name));
            }
            Ok(path)
        })
        .collect()
}

/// Suma a este equipo una reunión cuyos archivos ya llegaron a `staged`.
///
/// Los mueve a su carpeta sin reemplazar nada y escribe la fila al final. Si
/// algo falla, devuelve a `staged` lo que alcanzó a mover: una carpeta con
/// audio y sin fila la recuperaría el arranque con un título genérico.
pub fn import(db: &Db, dirs: &AppDirs, item: &Item, want: &Want, staged: &Path) -> Result<Imported> {
    let id = item.recording.id.as_str();
    if !is_valid_item(item) || want.id != id {
        return Err(invalid("id", id));
    }
    if item.kind != Kind::Meeting {
        return data::import(dirs, item, want, staged);
    }
    let known = db.find_recording_id(id)?;
    if known.as_deref().is_some_and(|known| known != id) {
        return Err(invalid("id", id));
    }
    let dir = dirs.recording_dir(id);

    // Primero se revisa todo; recién después se mueve algo.
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    for name in &want.files {
        let offered = item
            .files
            .iter()
            .find(|file| file.name == *name)
            .filter(|_| is_transferable(name) && seen.insert(name.to_lowercase()))
            .ok_or_else(|| invalid("archivo", name))?;
        match std::fs::symlink_metadata(dir.join(name)) {
            // Ya está: no se reemplaza.
            Ok(meta) if meta.is_file() => continue,
            Ok(_) => return Err(invalid("archivo", name)),
            // Ya está, en el otro formato.
            Err(error) if error.kind() == ErrorKind::NotFound && has_twin(&dir, name) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let meta = std::fs::symlink_metadata(staged.join(name))
            .map_err(|error| IoError::new(error.kind(), format!("no llegó {name}: {error}")))?;
        if !meta.is_file() || meta.len() != offered.size {
            return Err(IoError::new(ErrorKind::InvalidData, format!("{name} llegó incompleto o con otro tamaño")).into());
        }
        pending.push(name.as_str());
    }
    // El audio al final: es lo que mira el arranque al recuperar carpetas sin fila.
    pending.sort_by_key(|name| is_audio(name));

    let new_folder = !pending.is_empty() && !dir.exists();
    let mut moved = Vec::new();
    let mut apply = || -> Result<Imported> {
        if !pending.is_empty() {
            std::fs::create_dir_all(&dir)?;
        }
        for &name in &pending {
            move_file(&staged.join(name), &dir.join(name))?;
            moved.push(name);
        }
        if known.is_none() {
            let mut recording = item.recording.clone();
            recording.status = settled(recording.status);
            recording.duration_secs = recording.duration_secs.max(0);
            // De una versión anterior llega sin esto: que no parezcan todas de hoy.
            recording.added_at = Some(recording.added());
            recording.mic_path = recording.mic_path.filter(|name| is_transferable(name));
            recording.system_path = recording.system_path.filter(|name| is_transferable(name));
            db.insert_recording(&recording)?;
            return Ok(Imported::Added);
        }
        // A una que ya estaba solo se le anotan las pistas que no tenía.
        let here = |track: &Option<String>| {
            track.clone().filter(|name| {
                is_transferable(name)
                    && (dir.join(name).is_file() || track_twin(name).is_some_and(|twin| dir.join(twin).is_file()))
            })
        };
        let filled = db.fill_recording_tracks(
            id,
            here(&item.recording.mic_path).as_deref(),
            here(&item.recording.system_path).as_deref(),
        )?;
        // Con los textos que llegaron ya no está «sin transcribir»: si no, alguien la
        // transcribiría de nuevo encima de lo copiado.
        let reached = moved.iter().filter_map(|name| reached_by(name)).max_by_key(|status| rank(*status));
        if let (Some(reached), Some(row)) = (reached, db.get_recording(id)?) {
            if rank(reached) > rank(row.status) && row.status == settled(row.status) {
                db.update_status(id, reached)?;
            }
        }
        Ok(if filled || !moved.is_empty() { Imported::Completed } else { Imported::AlreadyThere })
    };
    let result = apply();
    if result.is_err() {
        for name in moved {
            let (from, to) = (dir.join(name), staged.join(name));
            if let Err(error) = move_file(&from, &to) {
                // El original sigue en el otro equipo.
                tracing::warn!(%error, path = %from.display(), "no se pudo devolver lo importado a medias");
                let _ = std::fs::remove_file(&from);
            }
        }
        if new_folder {
            let _ = std::fs::remove_dir(&dir);
        }
    }
    let imported = result?;
    // La reunión ya entró: no anotar el id del celular no la deshace.
    match add_phone_id(dirs, item.phone_id.as_deref(), id) {
        Ok(true) if imported == Imported::AlreadyThere => Ok(Imported::Completed),
        Ok(_) => Ok(imported),
        Err(error) => {
            tracing::warn!(%error, "no se anotó el id del celular");
            Ok(imported)
        }
    }
}

/// Las reuniones que vinieron del celular: de su id allá al id de aquí.
fn phone_index(dirs: &AppDirs) -> Result<BTreeMap<String, String>> {
    match std::fs::read(dirs.data_dir().join("phone-meetings.json")) {
        Ok(raw) => Ok(serde_json::from_slice(&raw)?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn is_phone_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.contains(char::is_control)
}

/// Suma el id del celular sin pisar lo anotado; `true` si era nuevo.
fn add_phone_id(dirs: &AppDirs, phone: Option<&str>, meeting: &str) -> Result<bool> {
    let Some(phone) = phone.filter(|phone| is_phone_id(phone)) else {
        return Ok(false);
    };
    let mut index = phone_index(dirs)?;
    if index.contains_key(phone) {
        return Ok(false);
    }
    index.insert(phone.to_string(), meeting.to_string());
    let raw = serde_json::to_vec_pretty(&index)?;
    crate::write_atomic(&dirs.data_dir().join("phone-meetings.json"), &raw)?;
    Ok(true)
}

/// De qué clase es un id reservado; `None` si puede ser de una reunión.
fn reserved_kind(id: &str) -> Option<Kind> {
    let id = id.to_ascii_lowercase();
    let part = id
        .strip_prefix(CAPTURES_ID)
        .is_some_and(|rest| rest.is_empty() || rest.strip_prefix('-').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())));
    match id.as_str() {
        _ if part => Some(Kind::Captures),
        TEXTS_ID => Some(Kind::Texts),
        BOARD_ID => Some(Kind::Board),
        SETTINGS_ID => Some(Kind::Settings),
        _ => None,
    }
}

/// El id tiene que ser el de su clase: una reunión no usa los reservados, y lo
/// demás solo el suyo.
pub(crate) fn is_valid_item(item: &Item) -> bool {
    let id = item.recording.id.as_str();
    match item.kind {
        Kind::Meeting => is_safe_id(id) && reserved_kind(id).is_none(),
        kind => reserved_kind(id) == Some(kind) && id.chars().all(|c| !c.is_ascii_uppercase()),
    }
}

/// Dónde se juntan los archivos mientras llegan. Fuera de `recordings/`, para
/// que nada a medias se vea como una reunión.
pub fn staging_dir(dirs: &AppDirs) -> PathBuf {
    dirs.data_dir().join("migration-inbox")
}

/// Donde el que manda deja lo que arma para la oferta (los JSON ya filtrados).
fn outbox_dir(dirs: &AppDirs) -> PathBuf {
    dirs.data_dir().join("migration-outbox")
}

/// Las carpetas de paso de una copia en carpeta (`backup.rs`), una por proceso
/// y uso: limpiar un traspaso por red no le quita la suya.
pub(crate) fn copy_scratch(dirs: &AppDirs) -> PathBuf {
    dirs.data_dir().join("migration-copy").join(format!("{}-{}", std::process::id(), uuid::Uuid::new_v4()))
}

/// Borra los restos de un traspaso cortado.
pub fn clean_staging(dirs: &AppDirs) {
    remove_leftovers(&staging_dir(dirs));
    remove_leftovers(&outbox_dir(dirs));
    // Lo de una copia en carpeta solo si quedó de un proceso anterior.
    let mine = format!("{}-", std::process::id());
    let Ok(entries) = std::fs::read_dir(dirs.data_dir().join("migration-copy")) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&mine) {
            remove_leftovers(&entry.path());
        }
    }
}

fn remove_leftovers(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(%error, path = %dir.display(), "no se pudo limpiar el traspaso cortado"),
    }
}

/// Cuántas de las reuniones que llegan borraría la limpieza automática de este
/// equipo, con `days` días de retención.
pub fn retention_would_delete(items: &[Item], days: u32, now: DateTime<Utc>) -> usize {
    let Some(cutoff) = crate::housekeeping::retention_cutoff(days, now) else {
        return 0;
    };
    items.iter().filter(|item| item.kind == Kind::Meeting && item.recording.kept_since() < cutoff).count()
}

/// Un estado en curso no viaja: en el otro equipo no hay quién lo avance.
fn settled(status: RecordingStatus) -> RecordingStatus {
    match status {
        RecordingStatus::Transcribing => RecordingStatus::Recorded,
        RecordingStatus::Summarizing => RecordingStatus::Transcribed,
        other => other,
    }
}

/// El estado al que llega una reunión que recibe este archivo.
fn reached_by(name: &str) -> Option<RecordingStatus> {
    match name {
        "transcript.json" => Some(RecordingStatus::Transcribed),
        "summary.json" => Some(RecordingStatus::Summarized),
        _ => None,
    }
}

fn rank(status: RecordingStatus) -> u8 {
    match status {
        RecordingStatus::Error | RecordingStatus::Recorded | RecordingStatus::Transcribing => 0,
        RecordingStatus::Transcribed | RecordingStatus::Summarizing => 1,
        RecordingStatus::Summarized => 2,
    }
}

/// Los archivos normales del primer nivel de una carpeta de reunión.
fn folder_files(dir: &Path) -> Result<Vec<FileInfo>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        // `file_type` no sigue enlaces.
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_transferable(&name) {
            files.push(FileInfo { name, size: entry.metadata()?.len() });
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// Mueve un archivo a un destino que quien llama ya vio que no existe
/// (`rename` lo reemplazaría).
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // Otro volumen: se copia al lado del destino y recién ahí toma su nombre.
    let tmp = to.with_file_name(".migrate.tmp");
    std::fs::copy(from, &tmp)
        .and_then(|_| match to.exists() {
            true => Err(IoError::from(ErrorKind::AlreadyExists)),
            false => std::fs::rename(&tmp, to),
        })
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// Un nombre simple, que sirve igual en Windows y en macOS: sin separadores, sin
/// punto al principio (tampoco `..`) y sin ser un dispositivo (`CON`, `COM1`…).
fn is_safe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|port| {
            stem.strip_prefix(port)
                .is_some_and(|n| n.chars().count() == 1 && n.contains(['1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³']))
        });
    !name.is_empty()
        && name.len() <= 255
        && !device
        && !name.starts_with('.')
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c.is_control() || "/\\:<>\"|?*".contains(c))
}

/// El id es el nombre de la carpeta. Atic genera UUID, pero una carpeta
/// recuperada al arrancar conserva el nombre que tenía.
fn is_safe_id(id: &str) -> bool {
    id.is_ascii() && id.len() <= 128 && is_safe_name(id)
}

/// Si el archivo viaja: los temporales y los trabajos a medias, no.
fn is_transferable(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    is_safe_name(name) && ![".part", ".tmp", ".groq-partial.json"].iter().any(|end| lower.ends_with(end))
}

/// Audio (o video con audio): lo que Reuniones importa, más el audio crudo.
pub(crate) fn is_audio(name: &str) -> bool {
    const EXTENSIONS: [&str; 35] = [
        "wav", "mp3", "m4a", "ogg", "oga", "opus", "flac", "aac", "webm", "weba", "amr", "aiff", "aif", "aifc", "wma",
        "caf", "3gp", "3g2", "qta", "m4b", "mka", "mp4", "mov", "m4v", "mkv", "avi", "wmv", "flv", "mpg", "mpeg", "mts",
        "m2ts", "mxf", "raw", "pcm",
    ];
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(ext)))
}

fn invalid(field: &'static str, value: &str) -> Error {
    Error::InvalidValue { field, value: value.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    /// Un equipo con su propia carpeta de datos.
    struct Side {
        root: PathBuf,
        dirs: AppDirs,
        db: Db,
    }

    impl Side {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("atic-migrate-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(root.join("recordings")).unwrap();
            let dirs = AppDirs::at(root.clone());
            let db = Db::open(&dirs.db_path()).unwrap();
            Self { root, dirs, db }
        }

        fn add(&self, id: &str, files: &[(&str, &str)]) -> Recording {
            let mut rec = Recording::new(Utc.with_ymd_and_hms(2026, 3, 4, 15, 30, 0).unwrap());
            rec.id = id.into();
            rec.title = format!("Reunión {id}");
            rec.duration_secs = 1234;
            rec.status = RecordingStatus::Summarized;
            // La fila dice `mic.wav` aunque la pista esté comprimida.
            let has = |name: &str| {
                files.iter().any(|(n, _)| *n == name || Some(*n) == track_twin(name)).then(|| name.to_string())
            };
            rec.mic_path = has("mic.wav");
            rec.system_path = has("system.wav");
            self.db.insert_recording(&rec).unwrap();
            for (name, content) in files {
                self.write(id, name, content);
            }
            rec
        }

        fn write(&self, id: &str, name: &str, content: &str) {
            let dir = self.dirs.recording_dir(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(name), content).unwrap();
        }

        fn read(&self, id: &str, name: &str) -> Option<String> {
            std::fs::read_to_string(self.dirs.recording_dir(id).join(name)).ok()
        }

        fn row(&self, id: &str) -> Option<Recording> {
            self.db.get_recording(id).unwrap()
        }
    }

    impl Drop for Side {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    const FILES: [(&str, &str); 4] =
        [("mic.wav", "audio-mic"), ("system.wav", "audio-sistema"), ("transcript.json", "{}"), ("celular.md", "nota")];

    /// Lo que hace la red: deja lo pedido de una reunión en una carpeta nueva.
    fn send(from: &Side, to: &Side, items: &[Item], want: &Want) -> PathBuf {
        let staged = staging_dir(&to.dirs).join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&staged).unwrap();
        for path in sources(&from.dirs, items, want).unwrap() {
            std::fs::copy(&path, staged.join(path.file_name().unwrap())).unwrap();
        }
        staged
    }

    fn migrate(from: &Side, to: &Side, scope: Scope) -> Vec<Imported> {
        let items = inventory(&from.db, &from.dirs, scope).unwrap();
        wanted(&to.db, &to.dirs, &items)
            .unwrap()
            .iter()
            .map(|want| {
                let item = items.iter().find(|item| item.recording.id == want.id).unwrap();
                let staged = send(from, to, &items, want);
                import(&to.db, &to.dirs, item, want, &staged).unwrap()
            })
            .collect()
    }

    fn item(id: &str, files: &[(&str, u64)]) -> Item {
        let mut recording = Recording::new(Utc::now());
        recording.id = id.into();
        let files = files.iter().map(|(name, size)| FileInfo { name: (*name).into(), size: *size }).collect();
        Item { kind: Kind::Meeting, recording, files, phone_id: None }
    }

    #[test]
    fn va_y_vuelve_entera_sin_tocar_el_origen() {
        let (from, to) = (Side::new(), Side::new());
        let original = from.add("aaaa-1", &FILES);
        from.add("sin-carpeta", &[]);
        to.add("propia", &[("mic.wav", "la mía")]);

        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let want = wanted(&to.db, &to.dirs, &items).unwrap();
        assert_eq!(want.len(), 2);
        assert!(want.iter().any(|w| w.id == "sin-carpeta" && w.files.is_empty()));
        assert_eq!(total_bytes(&items), wanted_bytes(&items, &want));
        assert_eq!(total_bytes(&items), FILES.iter().map(|(_, c)| c.len() as u64).sum::<u64>());

        assert_eq!(migrate(&from, &to, Scope::Full), [Imported::Added, Imported::Added]);
        let got = to.row("aaaa-1").unwrap();
        assert_eq!(got.title, original.title);
        assert_eq!(got.started_at, original.started_at);
        assert_eq!(got.duration_secs, 1234);
        assert_eq!(got.status, RecordingStatus::Summarized);
        assert_eq!(got.mic_path.as_deref(), Some("mic.wav"));
        assert_eq!(got.system_path.as_deref(), Some("system.wav"));
        for (name, content) in FILES {
            assert_eq!(to.read("aaaa-1", name).as_deref(), Some(content), "{name}");
            assert_eq!(from.read("aaaa-1", name).as_deref(), Some(content), "{name}");
        }
        assert!(to.row("sin-carpeta").is_some());
        assert_eq!(from.db.list_recordings().unwrap().len(), 2);
        assert_eq!(to.db.list_recordings().unwrap().len(), 3);
        assert_eq!(to.read("propia", "mic.wav").as_deref(), Some("la mía"));

        assert!(wanted(&to.db, &to.dirs, &items).unwrap().is_empty());
    }

    #[test]
    fn los_textos_que_llegan_suben_el_estado_de_una_que_ya_estaba() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);
        to.add("aaaa-1", &[("mic.wav", "audio-mic")]);
        to.db.update_status("aaaa-1", RecordingStatus::Recorded).unwrap();
        assert_eq!(migrate(&from, &to, Scope::Full), [Imported::Completed]);
        // Llegó la transcripción, no un resumen.
        assert_eq!(to.row("aaaa-1").unwrap().status, RecordingStatus::Transcribed);
    }

    #[test]
    fn primero_los_textos_y_despues_el_audio() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);

        let text = inventory(&from.db, &from.dirs, Scope::TextOnly).unwrap();
        assert!(text[0].recording.mic_path.is_none() && text[0].recording.system_path.is_none());
        let names: Vec<_> = text[0].files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["celular.md", "transcript.json"]);
        assert_eq!(migrate(&from, &to, Scope::TextOnly), [Imported::Added]);
        assert!(to.row("aaaa-1").unwrap().mic_path.is_none());

        let full = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let want = wanted(&to.db, &to.dirs, &full).unwrap();
        assert_eq!(want, [Want { id: "aaaa-1".into(), files: vec!["mic.wav".into(), "system.wav".into()] }]);
        assert_eq!(migrate(&from, &to, Scope::Full), [Imported::Completed]);
        let got = to.row("aaaa-1").unwrap();
        assert_eq!(got.mic_path.as_deref(), Some("mic.wav"));
        assert_eq!(got.system_path.as_deref(), Some("system.wav"));
        assert_eq!(to.read("aaaa-1", "system.wav").as_deref(), Some("audio-sistema"));
        assert!(wanted(&to.db, &to.dirs, &full).unwrap().is_empty());
    }

    #[test]
    fn la_pista_en_flac_y_en_wav_es_la_misma() {
        let flac = [("mic.flac", "comprimido"), ("system.flac", "comprimido 2"), ("transcript.json", "{}")];
        let wav = [("mic.wav", "audio-mic"), ("system.wav", "audio-sistema"), ("transcript.json", "{}")];
        for (theirs, mine) in [(flac, wav), (wav, flac)] {
            let (from, to) = (Side::new(), Side::new());
            from.add("aaaa-1", &theirs);
            to.add("aaaa-1", &mine);
            let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
            assert!(wanted(&to.db, &to.dirs, &items).unwrap().is_empty());
            // Aunque se haya pedido antes de que aquí estuviera la pista.
            let want = Want { id: "aaaa-1".into(), files: vec![theirs[0].0.into()] };
            let staged = send(&from, &to, &items, &want);
            assert_eq!(import(&to.db, &to.dirs, &items[0], &want, &staged).unwrap(), Imported::AlreadyThere);
            assert_eq!(to.read("aaaa-1", theirs[0].0), None);
            assert_eq!(to.read("aaaa-1", mine[0].0).as_deref(), Some(mine[0].1));
        }
    }

    #[test]
    fn una_reunion_comprimida_llega_con_su_fila_y_sus_pistas() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &[("mic.wav", "audio-mic"), ("transcript.json", "{}")]);
        // Comprimida después de anotada: la fila sigue diciendo mic.wav.
        std::fs::remove_file(from.dirs.recording_dir("aaaa-1").join("mic.wav")).unwrap();
        from.write("aaaa-1", "mic.flac", "comprimido");

        // Primero el texto y después el audio: la fila se entera de la pista.
        assert_eq!(migrate(&from, &to, Scope::TextOnly), [Imported::Added]);
        assert!(to.row("aaaa-1").unwrap().mic_path.is_none());
        assert_eq!(migrate(&from, &to, Scope::Full), [Imported::Completed]);
        assert_eq!(to.row("aaaa-1").unwrap().mic_path.as_deref(), Some("mic.wav"));
        assert_eq!(to.read("aaaa-1", "mic.flac").as_deref(), Some("comprimido"));
    }

    #[test]
    fn si_quedaron_las_dos_formas_viaja_solo_el_wav() {
        let from = Side::new();
        from.add("aaaa-1", &[("mic.wav", "audio"), ("mic.flac", "a medias"), ("system.flac", "comprimido")]);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let names: Vec<_> = items[0].files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["mic.wav", "system.flac"]);
    }

    #[test]
    fn repetir_la_importacion_no_cambia_nada() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let want = wanted(&to.db, &to.dirs, &items).unwrap().remove(0);
        let staged = send(&from, &to, &items, &want);
        assert_eq!(import(&to.db, &to.dirs, &items[0], &want, &staged).unwrap(), Imported::Added);
        assert_eq!(import(&to.db, &to.dirs, &items[0], &want, &staged).unwrap(), Imported::AlreadyThere);
        assert_eq!(to.db.list_recordings().unwrap().len(), 1);
    }

    #[test]
    fn no_reemplaza_lo_que_ya_habia() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let want = wanted(&to.db, &to.dirs, &items).unwrap().remove(0);
        let staged = send(&from, &to, &items, &want);
        // Entre que se pidió y llegó, aquí apareció la reunión con lo suyo.
        to.add("aaaa-1", &[("transcript.json", "corregida aquí")]);
        let mut mine = to.row("aaaa-1").unwrap();
        mine.title = "Mi título".into();
        to.db.update_title("aaaa-1", &mine.title).unwrap();

        assert_eq!(import(&to.db, &to.dirs, &items[0], &want, &staged).unwrap(), Imported::Completed);
        assert_eq!(to.read("aaaa-1", "transcript.json").as_deref(), Some("corregida aquí"));
        assert_eq!(to.row("aaaa-1").unwrap().title, "Mi título");
        assert_eq!(to.row("aaaa-1").unwrap().mic_path.as_deref(), Some("mic.wav"));
    }

    #[test]
    fn si_falta_algo_o_no_calza_el_tamano_no_se_toca_nada() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let want = wanted(&to.db, &to.dirs, &items).unwrap().remove(0);

        let staged = send(&from, &to, &items, &want);
        std::fs::write(staged.join("system.wav"), "corto").unwrap();
        assert!(import(&to.db, &to.dirs, &items[0], &want, &staged).is_err());
        std::fs::remove_file(staged.join("system.wav")).unwrap();
        assert!(import(&to.db, &to.dirs, &items[0], &want, &staged).is_err());

        assert!(!to.dirs.recording_dir("aaaa-1").exists());
        assert!(to.row("aaaa-1").is_none());
        assert!(staged.join("mic.wav").is_file());
    }

    #[test]
    fn si_la_fila_no_se_escribe_se_deshace_lo_movido() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let want = wanted(&to.db, &to.dirs, &items).unwrap().remove(0);
        let staged = send(&from, &to, &items, &want);
        rusqlite::Connection::open(to.dirs.db_path())
            .unwrap()
            .execute_batch("CREATE TRIGGER falla BEFORE INSERT ON recordings BEGIN SELECT RAISE(ABORT, 'no'); END;")
            .unwrap();

        assert!(import(&to.db, &to.dirs, &items[0], &want, &staged).is_err());
        assert!(!to.dirs.recording_dir("aaaa-1").exists());
        for (name, content) in FILES {
            assert_eq!(std::fs::read_to_string(staged.join(name)).unwrap(), content);
        }
    }

    #[test]
    fn un_corte_entre_reuniones_sigue_con_lo_que_falta() {
        let (from, to) = (Side::new(), Side::new());
        from.add("aaaa-1", &FILES);
        from.add("bbbb-2", &FILES);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let first = wanted(&to.db, &to.dirs, &items).unwrap().remove(0);
        let staged = send(&from, &to, &items, &first);
        let item = items.iter().find(|i| i.recording.id == first.id).unwrap();
        import(&to.db, &to.dirs, item, &first, &staged).unwrap();
        // Se cortó con la segunda a medio llegar.
        std::fs::create_dir_all(staging_dir(&to.dirs).join("a-medias")).unwrap();
        clean_staging(&to.dirs);
        clean_staging(&to.dirs);
        assert!(!staging_dir(&to.dirs).exists());

        let rest = wanted(&to.db, &to.dirs, &items).unwrap();
        assert_eq!(rest.len(), 1);
        assert_ne!(rest[0].id, first.id);
    }

    #[test]
    fn los_ids_maliciosos_no_entran() {
        let to = Side::new();
        to.add("abc", &[]);
        let long = "a".repeat(129);
        for id in ["", ".", "..", "../x", "a/b", "a\\b", "/etc", "C:x", ".oculto", "x.", "x ", "CON", "com1.txt", "ñ", "a\0b", "ABC", &long] {
            let offer = item(id, &[("nota.md", 1)]);
            assert!(wanted(&to.db, &to.dirs, std::slice::from_ref(&offer)).unwrap().is_empty(), "{id:?}");
            let want = Want { id: id.into(), files: vec![] };
            assert!(import(&to.db, &to.dirs, &offer, &want, &to.root).is_err(), "{id:?}");
        }
        assert_eq!(to.db.list_recordings().unwrap().len(), 1);
        // Dos ids que en disco serían la misma carpeta: entra uno.
        let twins = [item("dddd", &[]), item("DDDD", &[])];
        assert_eq!(wanted(&to.db, &to.dirs, &twins).unwrap().len(), 1);
        // Lo que Atic y el usuario pueden tener de verdad.
        for id in ["5f0c8b9e-2d1a-4c6f-9b3e-1a2b3c4d5e6f", "Semanal copia (2)", "r_1"] {
            assert!(is_safe_id(id), "{id}");
        }
    }

    #[test]
    fn los_nombres_maliciosos_no_entran() {
        let to = Side::new();
        let bad = [
            "", "..", "../fuera.txt", "a/b.wav", "a\\b.wav", "/etc/passwd", ".oculto", "x.PART", "x.tmp",
            "mic.groq-partial.json", "NUL.txt", "a:b", "a?b", "punto.", "a\nb",
        ];
        for name in bad {
            let offer = item("aaaa-1", &[(name, 1), ("nota.md", 1)]);
            let want = wanted(&to.db, &to.dirs, std::slice::from_ref(&offer)).unwrap();
            assert_eq!(want[0].files, ["nota.md"], "{name:?}");
            let forced = Want { id: "aaaa-1".into(), files: vec![name.into()] };
            assert!(import(&to.db, &to.dirs, &offer, &forced, &to.root).is_err(), "{name:?}");
        }
        // Dos nombres que en disco serían el mismo archivo.
        let twins = item("aaaa-1", &[("nota.md", 1), ("Nota.md", 1)]);
        assert_eq!(wanted(&to.db, &to.dirs, &[twins]).unwrap()[0].files, ["nota.md"]);
        assert!(to.row("aaaa-1").is_none());
        assert!(!to.root.join("fuera.txt").exists());

        // Las pistas de la fila también vienen de la red.
        let mut offer = item("aaaa-1", &[]);
        offer.recording.mic_path = Some("../../atic.db3".into());
        offer.recording.system_path = Some("system.wav".into());
        offer.recording.status = RecordingStatus::Transcribing;
        let want = Want { id: "aaaa-1".into(), files: vec![] };
        import(&to.db, &to.dirs, &offer, &want, &to.root).unwrap();
        let got = to.row("aaaa-1").unwrap();
        assert_eq!(got.mic_path, None);
        assert_eq!(got.system_path.as_deref(), Some("system.wav"));
        assert_eq!(got.status, RecordingStatus::Recorded);
    }

    #[test]
    fn solo_sale_lo_que_se_ofrecio() {
        let from = Side::new();
        from.add("aaaa-1", &[("mic.wav", "audio")]);
        from.add("bbbb-2", &[("mic.wav", "audio")]);
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        from.write("aaaa-1", "despues.txt", "apareció después");
        let offered: Vec<Item> = items.into_iter().filter(|i| i.recording.id == "aaaa-1").collect();
        let ask = |id: &str, name: &str| sources(&from.dirs, &offered, &Want { id: id.into(), files: vec![name.into()] });
        assert_eq!(ask("aaaa-1", "mic.wav").unwrap(), [from.dirs.recording_dir("aaaa-1").join("mic.wav")]);
        assert!(ask("aaaa-1", "despues.txt").is_err());
        assert!(ask("aaaa-1", "../../atic.db3").is_err());
        assert!(ask("aaaa-1", "../bbbb-2/mic.wav").is_err());
        assert!(ask("bbbb-2", "mic.wav").is_err());
        assert!(ask("..", "atic.db3").is_err());
    }

    #[test]
    fn el_inventario_lleva_solo_archivos_de_la_reunion() {
        let from = Side::new();
        from.add(
            "aaaa-1",
            &[("mic.wav", "a"), ("x.part", "b"), ("y.tmp", "c"), (".DS_Store", "d"), ("mic.wav.groq-partial.json", "e")],
        );
        std::fs::create_dir_all(from.dirs.recording_dir("aaaa-1").join("sub")).unwrap();
        from.write("aaaa-1/sub", "hondo.txt", "f");
        #[cfg(unix)]
        std::os::unix::fs::symlink(from.dirs.db_path(), from.dirs.recording_dir("aaaa-1").join("enlace.db3")).unwrap();

        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        assert_eq!(items[0].files, [FileInfo { name: "mic.wav".into(), size: 1 }]);
    }

    #[test]
    fn los_estados_en_curso_no_viajan() {
        let from = Side::new();
        from.add("t", &[]);
        from.add("s", &[]);
        from.db.update_status("t", RecordingStatus::Transcribing).unwrap();
        from.db.update_status("s", RecordingStatus::Summarizing).unwrap();
        let items = inventory(&from.db, &from.dirs, Scope::Full).unwrap();
        let status = |id: &str| items.iter().find(|i| i.recording.id == id).unwrap().recording.status;
        assert_eq!(status("t"), RecordingStatus::Recorded);
        assert_eq!(status("s"), RecordingStatus::Transcribed);
        // El origen queda como estaba.
        assert_eq!(from.row("t").unwrap().status, RecordingStatus::Transcribing);
    }

    #[test]
    fn avisa_cuantas_borraria_la_limpieza_automatica() {
        let side = Side::new();
        let now = Utc::now();
        let mut items = Vec::new();
        for (id, days_ago) in [("hoy", 0), ("mes", 40), ("antigua", 4000)] {
            let mut rec = side.add(id, &[]);
            rec.started_at = now - Duration::days(days_ago);
            side.db.delete_recording(id).unwrap();
            side.db.insert_recording(&rec).unwrap();
            items.push(Item { kind: Kind::Meeting, recording: rec, files: vec![], phone_id: None });
        }
        for days in [0, 30, 90, 3_650, u32::MAX] {
            let preview = crate::housekeeping::retention_preview(&side.db, &side.dirs, days).unwrap();
            assert_eq!(retention_would_delete(&items, days, now), preview.count, "{days}");
        }
        assert_eq!(retention_would_delete(&items, 30, now), 2);
    }
}
