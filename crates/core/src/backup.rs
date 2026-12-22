//! La copia en una carpeta (un disco externo, AirDrop): lo mismo que
//! `migrate.rs` pasa por la red, para cuando los dos equipos no se ven.
//!
//! Es una carpeta y no un archivo comprimido: si se corta, sigue donde quedó; el
//! audio casi no se comprime, y un solo archivo de 15 GB no entra en un disco FAT.
//!
//! ```text
//! atic-copia.json          el manifiesto, al final y de una vez
//! atic-copia.en-curso      mientras se guarda (queda si se cortó)
//! reuniones/<id>/…         los archivos de siempre de cada reunión
//! datos/atic-textos/…      capturas, textos, tablero y ajustes
//! ```
//!
//! Cada archivo se escribe como `.part` y toma su nombre ya completo. Lo que se
//! lee de una carpeta no es confiable: [`open`] revisa todo antes de ofrecerlo, y
//! [`import`] pasa por `migrate::import`, desde una carpeta de paso propia.

use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::migrate::{self, FileInfo, Imported, Item, Kind, Scope, Selection, Want};
use crate::{AppDirs, Db, RecordingStatus};

/// La versión del formato de la carpeta.
const FORMAT: u32 = 1;
const MANIFEST: &str = "atic-copia.json";
const MARKER: &str = "atic-copia.en-curso";
const BLOCK: usize = 1 << 20;
const MAX_MANIFEST: u64 = 64 << 20;
const MAX_ITEMS: usize = 20_000;
const MAX_FILES: usize = 5_000;
/// Las capturas por [`Item`], como en la red.
const CAPTURES_PER_ITEM: usize = 4_000;

/// Lo que trae una copia ya leída y revisada.
#[derive(Debug, Clone)]
pub struct Backup {
    pub items: Vec<Item>,
    pub created_at: DateTime<Utc>,
    /// El nombre del equipo de donde salió.
    pub computer: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub passed: usize,
    pub already: usize,
    pub failed: usize,
    /// La persona canceló: lo que ya pasó queda.
    pub cancelled: bool,
}

/// Por qué no se pudo guardar o abrir una copia (`Error::Backup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("esa carpeta tiene otras cosas y no es una copia de Atic: elige una vacía")]
    NotEmpty,
    #[error("esa carpeta no es una copia de Atic")]
    NotACopy,
    #[error("la copia quedó a medias: vuelve a guardarla en la misma carpeta")]
    Incomplete,
    #[error("la copia es de una versión más nueva de Atic: actualiza este equipo")]
    Newer,
    #[error("la copia está dañada o incompleta")]
    Damaged,
    #[error("no queda espacio en el disco")]
    DiskFull,
    #[error("se desconectó el disco o no se puede escribir en él")]
    Disconnected,
}

impl Problem {
    pub(crate) fn to_en(self) -> &'static str {
        match self {
            Self::NotEmpty => "That folder has other things and is not an Atic copy: pick an empty one.",
            Self::NotACopy => "That folder is not an Atic copy.",
            Self::Incomplete => "The copy was left unfinished: save it again to the same folder.",
            Self::Newer => "The copy was made by a newer version of Atic: update this computer.",
            Self::Damaged => "The copy is damaged or incomplete.",
            Self::DiskFull => "There is no space left on the disk.",
            Self::Disconnected => "The disk was disconnected or cannot be written to.",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    created_at: DateTime<Utc>,
    computer: String,
    items: Vec<Item>,
}

/// Cómo terminó de copiarse un archivo.
enum Stop {
    Cancelled,
    /// Falló leer el origen.
    Source(std::io::Error),
    /// Falló escribir el destino.
    Target(std::io::Error),
}

/// La carpeta de un [`Item`] dentro de la copia.
fn item_dir(root: &Path, item: &Item) -> PathBuf {
    let group = match item.kind {
        Kind::Meeting => "reuniones",
        _ => "datos",
    };
    root.join(group).join(&item.recording.id)
}

/// Lo que macOS y Windows dejan en cualquier disco, y lo nuestro a medias.
fn is_noise(name: &str) -> bool {
    name.starts_with("._")
        || [".DS_Store", ".Spotlight-V100", ".Trashes", ".fseventsd", "System Volume Information", "$RECYCLE.BIN"]
            .iter()
            .any(|noise| name.eq_ignore_ascii_case(noise))
}

fn regular_file(path: &Path) -> Option<Metadata> {
    std::fs::symlink_metadata(path).ok().filter(Metadata::is_file)
}

/// Copia por bloques a `<to>.part` y recién completo le pone su nombre. `tick`
/// recibe lo que se acaba de copiar y devuelve `false` para cancelar.
fn copy_file(from: &Path, to: &Path, size: u64, tick: &mut dyn FnMut(u64) -> bool) -> std::result::Result<(), Stop> {
    if regular_file(from).is_none() {
        return Err(Stop::Source(std::io::Error::new(ErrorKind::NotFound, "no es un archivo")));
    }
    let name = to.file_name().and_then(|n| n.to_str()).unwrap_or("archivo");
    let part = to.with_file_name(format!("{name}.part"));
    let mut source = File::open(from).map_err(Stop::Source)?;
    let copy = |source: &mut File, tick: &mut dyn FnMut(u64) -> bool| {
        // Un enlace con ese nombre escribiría afuera: se quita, no se sigue.
        match std::fs::remove_file(&part) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(Stop::Target(error)),
            _ => {}
        }
        let mut target = File::options().write(true).create_new(true).open(&part).map_err(Stop::Target)?;
        let mut block = vec![0; BLOCK];
        let mut copied = 0u64;
        loop {
            let read = source.read(&mut block).map_err(Stop::Source)?;
            if read == 0 {
                break;
            }
            copied += read as u64;
            if copied > size {
                break;
            }
            target.write_all(&block[..read]).map_err(Stop::Target)?;
            if !tick(read as u64) {
                return Err(Stop::Cancelled);
            }
        }
        if copied != size {
            return Err(Stop::Source(std::io::Error::new(ErrorKind::InvalidData, "cambió de tamaño mientras se copiaba")));
        }
        target.sync_all().map_err(Stop::Target)?;
        drop(target);
        std::fs::rename(&part, to).map_err(Stop::Target)
    };
    copy(&mut source, tick).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

/// Si un error obliga a cortar todo: disco lleno, o la carpeta de la copia ya no
/// está (`alive` es un archivo suyo que tiene que seguir ahí).
fn fatal(error: &std::io::Error, alive: &Path) -> Option<Problem> {
    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Some(Problem::DiskFull),
        ErrorKind::ReadOnlyFilesystem => Some(Problem::Disconnected),
        _ if regular_file(alive).is_none() => Some(Problem::Disconnected),
        _ => None,
    }
}

fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(80).collect()
}

fn read_manifest(dir: &Path) -> Result<Manifest> {
    let path = dir.join(MANIFEST);
    let Some(meta) = regular_file(&path) else {
        return Err(match regular_file(&dir.join(MARKER)) {
            Some(_) => Problem::Incomplete,
            None => Problem::NotACopy,
        }
        .into());
    };
    if meta.len() > MAX_MANIFEST {
        return Err(Problem::Damaged.into());
    }
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?).map_err(|_| Problem::Damaged)?;
    // Se mira antes que el resto: una versión futura puede tener otra forma.
    match value["format"].as_u64() {
        Some(format) if format > u64::from(FORMAT) => return Err(Problem::Newer.into()),
        Some(_) => {}
        None => return Err(Problem::NotACopy.into()),
    }
    let manifest: Manifest = serde_json::from_value(value).map_err(|_| Problem::Damaged)?;
    check_items(&manifest.items)?;
    Ok(manifest)
}

/// Ids y nombres: nada que salga de la carpeta ni se pise entre sí.
fn check_items(items: &[Item]) -> Result<()> {
    if items.len() > MAX_ITEMS {
        return Err(Problem::Damaged.into());
    }
    let mut ids = HashSet::new();
    for item in items {
        let mut names = HashSet::new();
        let ok = migrate::is_valid_item(item)
            && ids.insert(item.recording.id.to_ascii_lowercase())
            && item.files.len() <= MAX_FILES
            && item.files.iter().all(|file| migrate::allowed_name(item.kind, &file.name) && names.insert(file.name.to_lowercase()));
        if !ok {
            return Err(Problem::Damaged.into());
        }
    }
    Ok(())
}

// --- Guardar -----------------------------------------------------------------------

/// Un [`Item`] de la copia: cómo queda en el manifiesto y qué hay que copiar.
struct Job {
    item: Item,
    from: PathBuf,
    files: Vec<FileInfo>,
}

/// Copia lo elegido a `dest` (una carpeta nueva, o una copia anterior, a la que solo
/// le suma lo que falta). `progress` devuelve `false` para cancelar.
pub fn export(
    db: &Db,
    dirs: &AppDirs,
    selection: &Selection,
    computer: &str,
    dest: &Path,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Summary> {
    // Comprimir una pista a mitad de la copia la dejaría fuera.
    let _tracks = crate::housekeeping::hold_tracks();
    let previous = check_destination(dest)?;
    let scratch = migrate::copy_scratch(dirs);
    let result = export_into(db, dirs, selection, computer, dest, previous, &scratch, progress);
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// La copia que ya haya en `dest`. Falla, sin escribir nada, si hay otra cosa.
fn check_destination(dest: &Path) -> Result<Option<Manifest>> {
    let entries = match std::fs::read_dir(dest) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == ErrorKind::NotADirectory => return Err(Problem::NotEmpty.into()),
        Err(error) => return Err(error.into()),
    };
    if regular_file(&dest.join(MANIFEST)).is_some() {
        let manifest = read_manifest(dest)?;
        if manifest.items.iter().any(|item| !real_dirs(&item_dir(dest, item))) {
            return Err(Problem::Damaged.into());
        }
        return Ok(Some(manifest));
    }
    if regular_file(&dest.join(MARKER)).is_some() {
        return Ok(None);
    }
    for entry in entries {
        if !is_noise(&entry?.file_name().to_string_lossy()) {
            return Err(Problem::NotEmpty.into());
        }
    }
    Ok(None)
}

/// Que la carpeta de un [`Item`] y la de su grupo sean carpetas (o no estén): un
/// enlace puesto en la copia llevaría a escribir en otra parte del equipo.
fn real_dirs(dir: &Path) -> bool {
    [dir.parent(), Some(dir)].into_iter().flatten().all(|path| match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(error) => error.kind() == ErrorKind::NotFound,
    })
}

#[allow(clippy::too_many_arguments)]
fn export_into(
    db: &Db,
    dirs: &AppDirs,
    selection: &Selection,
    computer: &str,
    dest: &Path,
    previous: Option<Manifest>,
    scratch: &Path,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Summary> {
    let found = migrate::inventory_into(db, dirs, selection, scratch)?;
    let same_computer = previous.as_ref().is_some_and(|old| old.computer == clean_name(computer));
    let mut entries = previous.map(|old| old.items).unwrap_or_default();

    std::fs::create_dir_all(dest)?;
    // Se crean de cero: con un enlace puesto ahí se escribiría en lo que apunta.
    let marker = dest.join(MARKER);
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_file(dest.join(format!(".{MANIFEST}.tmp")));
    File::options().write(true).create_new(true).open(&marker)?;

    let jobs = plan(dirs, dest, &entries, found, scratch, same_computer)?;
    let pending = |job: &Job| !job.files.is_empty();
    let mut state = Progress {
        done: 0,
        total: jobs.iter().filter(|job| pending(job)).count(),
        bytes: 0,
        total_bytes: jobs.iter().flat_map(|job| &job.files).map(|file| file.size).sum(),
    };
    let mut summary = Summary::default();
    let mut broken = None;
    summary.cancelled = !progress(state);

    for job in jobs {
        if !pending(&job) {
            summary.already += 1;
            upsert(&mut entries, job.item);
            continue;
        }
        if summary.cancelled || broken.is_some() {
            continue;
        }
        let dir = item_dir(dest, &job.item);
        let listed = entries.iter().any(|item| item.recording.id == job.item.recording.id);
        let start = state.bytes;
        if !real_dirs(&dir) {
            summary.failed += 1;
            continue;
        }
        let copied = std::fs::create_dir_all(&dir).map_err(Stop::Target).and_then(|()| {
            job.files.iter().try_for_each(|file| {
                copy_file(&job.from.join(&file.name), &dir.join(&file.name), file.size, &mut |n| {
                    state.bytes += n;
                    progress(state)
                })
            })
        });
        if copied.is_err() {
            // Cortado a medias: la lista dice el tamaño de lo que de verdad quedó.
            for file in entries.iter_mut().filter(|old| old.recording.id == job.item.recording.id).flat_map(|old| &mut old.files) {
                if let Some(meta) = regular_file(&dir.join(&file.name)) {
                    file.size = meta.len();
                }
            }
        }
        match copied {
            Ok(()) => {
                summary.passed += 1;
                upsert(&mut entries, job.item);
                // Lo que ya estaba en la lista cambió de tamaño: se anota al tiro,
                // para que un corte no deje el manifiesto sin calzar.
                if listed {
                    if let Err(error) = write_manifest(dest, computer, &entries) {
                        broken = Some(fatal(&error, &marker).map_or_else(|| Error::from(error), Error::from));
                    }
                }
            }
            Err(Stop::Cancelled) => summary.cancelled = true,
            Err(Stop::Source(error)) => match fatal_source(&marker) {
                Some(problem) => broken = Some(problem.into()),
                None => {
                    tracing::warn!(%error, id = %job.item.recording.id, "no se pudo copiar");
                    summary.failed += 1;
                }
            },
            Err(Stop::Target(error)) => match fatal(&error, &marker) {
                Some(problem) => broken = Some(problem.into()),
                None => {
                    tracing::warn!(%error, id = %job.item.recording.id, "no se pudo copiar");
                    summary.failed += 1;
                }
            },
        }
        if !summary.cancelled && broken.is_none() {
            state.done += 1;
            state.bytes = start + job.files.iter().map(|file| file.size).sum::<u64>();
            summary.cancelled = !progress(state) && state.done < state.total;
        }
    }

    // También al cortar: lo que ya pasó queda a la vista.
    let written = write_manifest(dest, computer, &entries);
    if let Some(error) = broken {
        return Err(error);
    }
    if let Err(error) = written {
        return Err(fatal(&error, &marker).map_or_else(|| Error::from(error), Error::from));
    }
    let _ = std::fs::remove_file(&marker);
    Ok(summary)
}

/// Un origen que no se lee solo corta todo si además se perdió el destino.
fn fatal_source(marker: &Path) -> Option<Problem> {
    regular_file(marker).is_none().then_some(Problem::Disconnected)
}

fn write_manifest(dest: &Path, computer: &str, entries: &[Item]) -> std::io::Result<()> {
    let mut items = entries.to_vec();
    items.sort_by_key(|item| item.kind);
    let manifest = Manifest { format: FORMAT, created_at: Utc::now(), computer: clean_name(computer), items };
    let raw = serde_json::to_vec_pretty(&manifest)?;
    // Sin crear la carpeta: si el disco se fue, no se escribe en su lugar.
    if !dest.is_dir() {
        return Err(ErrorKind::NotFound.into());
    }
    crate::write_atomic(&dest.join(MANIFEST), &raw)
}

fn upsert(entries: &mut Vec<Item>, item: Item) {
    match entries.iter_mut().find(|old| old.recording.id == item.recording.id) {
        Some(old) => *old = item,
        None => entries.push(item),
    }
}

/// Qué copiar de cada cosa. Lo que la copia ya tiene completo no se toca.
fn plan(
    dirs: &AppDirs,
    dest: &Path,
    previous: &[Item],
    found: Vec<Item>,
    scratch: &Path,
    same_computer: bool,
) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();
    let mut captures = Vec::new();
    for item in found {
        // El mismo id con otras mayúsculas sería la misma carpeta que otra cosa.
        let old = previous.iter().find(|old| old.recording.id.eq_ignore_ascii_case(&item.recording.id));
        if old.is_some_and(|old| old.recording.id != item.recording.id) {
            tracing::warn!(id = %item.recording.id, "la copia ya tiene otra carpeta con ese nombre");
            continue;
        }
        match item.kind {
            Kind::Captures => captures.push(item),
            Kind::Meeting => jobs.push(meeting_job(dirs, dest, old, item, same_computer)),
            _ => jobs.push(data_job(dest, old, item, scratch, same_computer)?),
        }
    }
    jobs.extend(capture_jobs(dirs, dest, previous, captures));
    Ok(jobs)
}

fn meeting_job(dirs: &AppDirs, dest: &Path, old: Option<&Item>, mut item: Item, same_computer: bool) -> Job {
    let dir = item_dir(dest, &item);
    let from = dirs.recording_dir(&item.recording.id);
    let mut files = Vec::new();
    let mut listed: Vec<FileInfo> = Vec::new();
    // Lo que la copia tenía sigue, con el tamaño que tiene allá.
    for file in old.map(|old| old.files.as_slice()).unwrap_or_default() {
        if regular_file(&dir.join(&file.name)).is_some_and(|meta| meta.len() == file.size) {
            listed.push(file.clone());
        }
    }
    for file in std::mem::take(&mut item.files) {
        // La misma pista en el otro formato ya está en la copia: no se guarda dos
        // veces ni se toca la que hay.
        if let Some(twin) = migrate::track_twin(&file.name) {
            if listed.iter().any(|have| have.name == twin) {
                continue;
            }
            // O quedó, sin anotarse, de una vez que se cortó: `copy_file` solo le
            // pone el nombre a lo que llegó entero.
            let noted = old.is_some_and(|old| old.files.iter().any(|have| have.name == twin));
            if let Some(meta) = regular_file(&dir.join(twin)).filter(|_| !noted) {
                listed.push(FileInfo { name: twin.into(), size: meta.len() });
                continue;
            }
        }
        if let Some(at) = listed.iter().position(|have| have.name.eq_ignore_ascii_case(&file.name)) {
            // El texto que cambió en este mismo equipo (otro resumen, por ejemplo) se
            // actualiza; el audio no cambia.
            let changed = same_computer
                && !migrate::is_audio(&file.name)
                && listed[at].name == file.name
                && !migrate::same_content(&from.join(&file.name), &dir.join(&file.name)).unwrap_or(true);
            if changed {
                files.push(file.clone());
                listed[at] = file;
            }
            continue;
        }
        // Uno completo que quedó de una vez que se cortó.
        if !regular_file(&dir.join(&file.name)).is_some_and(|meta| meta.len() == file.size) {
            files.push(file.clone());
        }
        listed.push(file);
    }
    listed.sort_by(|a, b| a.name.cmp(&b.name));
    item.files = listed;
    if let Some(old) = old {
        let row = &mut item.recording;
        row.mic_path = row.mic_path.take().or_else(|| old.recording.mic_path.clone());
        row.system_path = row.system_path.take().or_else(|| old.recording.system_path.clone());
        row.status = furthest(row.status, old.recording.status);
        item.phone_id = item.phone_id.or_else(|| old.phone_id.clone());
    }
    Job { item, from, files }
}

fn furthest(a: RecordingStatus, b: RecordingStatus) -> RecordingStatus {
    let rank = |status| match status {
        RecordingStatus::Summarized | RecordingStatus::Summarizing => 2,
        RecordingStatus::Transcribed | RecordingStatus::Transcribing => 1,
        RecordingStatus::Recorded | RecordingStatus::Error => 0,
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

/// Textos, tablero y ajustes: la foto de ahora más lo que la copia tenía.
fn data_job(dest: &Path, old: Option<&Item>, mut item: Item, scratch: &Path, same_computer: bool) -> Result<Job> {
    let from = scratch.join(&item.recording.title);
    let dir = item_dir(dest, &item);
    if old.is_some() {
        if let Err(error) = migrate::fold_previous(item.kind, &dir, &from, same_computer) {
            // Sin poder leer lo de antes no se escribe encima.
            tracing::warn!(%error, id = %item.recording.id, "la copia anterior no se entiende");
            return Err(Problem::Damaged.into());
        }
        // Juntar pudo cambiar tamaños y traer imágenes de la copia.
        item.files = Vec::new();
        for entry in std::fs::read_dir(&from)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && migrate::allowed_name(item.kind, &name) {
                item.files.push(FileInfo { name, size: entry.metadata()?.len() });
            }
        }
    }
    // La nota al final: lo que menciona ya está.
    item.files.sort_by_key(|file| (file.name == "note.json", file.name.clone()));
    let mut files = Vec::new();
    for file in &item.files {
        let there = dir.join(&file.name);
        let same = regular_file(&there).is_some() && migrate::same_content(&from.join(&file.name), &there)?;
        if !same {
            files.push(file.clone());
        }
    }
    item.recording.title = String::new();
    Ok(Job { item, from, files })
}

/// Las capturas que la copia no tiene, repartidas en los `Item` que haya con espacio.
fn capture_jobs(dirs: &AppDirs, dest: &Path, previous: &[Item], found: Vec<Item>) -> Vec<Job> {
    let Some(template) = found.first().cloned() else {
        return Vec::new();
    };
    let mut parts: Vec<Item> = previous.iter().filter(|item| item.kind == Kind::Captures).cloned().collect();
    // Las que siguen ahí enteras; el resto se vuelve a copiar.
    let mut have = HashSet::new();
    for part in &mut parts {
        let dir = item_dir(dest, part);
        part.files.retain(|file| regular_file(&dir.join(&file.name)).is_some_and(|meta| meta.len() == file.size));
        have.extend(part.files.iter().map(|file| file.name.to_lowercase()));
    }
    let mut new: HashMap<String, Vec<FileInfo>> = HashMap::new();
    for file in found.into_iter().flat_map(|item| item.files) {
        if !have.insert(file.name.to_lowercase()) {
            continue;
        }
        let index = parts.iter().position(|part| part.files.len() < CAPTURES_PER_ITEM).unwrap_or_else(|| {
            let mut part = template.clone();
            part.recording.id = (0..)
                .map(migrate::captures_id)
                .find(|id| !parts.iter().any(|part| part.recording.id == *id))
                .unwrap_or_default();
            part.files = Vec::new();
            parts.push(part);
            parts.len() - 1
        });
        let part = &mut parts[index];
        // Una completa que quedó de una vez que se cortó.
        if !regular_file(&item_dir(dest, part).join(&file.name)).is_some_and(|meta| meta.len() == file.size) {
            new.entry(part.recording.id.clone()).or_default().push(file.clone());
        }
        part.files.push(file);
    }
    parts
        .into_iter()
        .map(|item| {
            let files = new.remove(&item.recording.id).unwrap_or_default();
            Job { item, from: dirs.captures_dir(), files }
        })
        .collect()
}

// --- Abrir y traer -----------------------------------------------------------------

/// Lee y revisa una copia, sin tocar nada de este equipo.
pub fn open(dir: &Path) -> Result<Backup> {
    let manifest = read_manifest(dir)?;
    for item in &manifest.items {
        if item.files.is_empty() {
            continue;
        }
        let folder = item_dir(dir, item);
        // Un enlace en vez de carpeta llevaría a cualquier parte del equipo.
        let real = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
        if !folder.parent().is_some_and(&real) || !real(&folder) {
            return Err(Problem::Damaged.into());
        }
        for file in &item.files {
            if !regular_file(&folder.join(&file.name)).is_some_and(|meta| meta.len() == file.size) {
                return Err(Problem::Damaged.into());
            }
        }
    }
    Ok(Backup { items: manifest.items, created_at: manifest.created_at, computer: clean_name(&manifest.computer) })
}

/// Lo elegido de una copia.
fn selected(items: &[Item], selection: &Selection) -> Vec<Item> {
    items
        .iter()
        .filter(|item| match item.kind {
            Kind::Meeting => selection.meetings.is_some(),
            Kind::Captures => selection.captures,
            Kind::Texts => selection.texts,
            Kind::Board => selection.board,
            Kind::Settings => selection.settings,
        })
        .cloned()
        .map(|mut item| {
            if item.kind == Kind::Meeting && selection.meetings == Some(Scope::TextOnly) {
                migrate::drop_audio(&mut item);
            }
            item
        })
        .collect()
}

/// Suma a este equipo lo elegido de una copia. No la modifica.
pub fn import(
    db: &Db,
    dirs: &AppDirs,
    dir: &Path,
    backup: &Backup,
    selection: &Selection,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Summary> {
    let items = selected(&backup.items, selection);
    check_items(&items)?;
    let alive = dir.join(MANIFEST);
    if regular_file(&alive).is_none() {
        return Err(Problem::Disconnected.into());
    }
    let want = migrate::wanted(db, dirs, &items)?;
    let mut summary = Summary { already: items.len() - want.len(), ..Summary::default() };
    let mut state = Progress { done: 0, total: want.len(), bytes: 0, total_bytes: migrate::wanted_bytes(&items, &want) };
    let scratch = migrate::copy_scratch(dirs);
    summary.cancelled = !progress(state);

    let mut broken = None;
    for asked in &want {
        if summary.cancelled {
            break;
        }
        let Some(item) = items.iter().find(|item| item.recording.id == asked.id) else {
            continue;
        };
        let start = state.bytes;
        let staged = scratch.join(&item.recording.id);
        let fetched = fetch(dir, &staged, item, asked, &mut |n| {
            state.bytes += n;
            progress(state)
        });
        let imported = match fetched {
            Ok(()) => migrate::import(db, dirs, item, asked, &staged),
            Err(Stop::Cancelled) => {
                summary.cancelled = true;
                break;
            }
            Err(Stop::Source(error)) => match fatal(&error, &alive) {
                // El disco lleno es cosa del destino; aquí solo importa si se fue.
                Some(Problem::Disconnected) => {
                    broken = Some(Problem::Disconnected);
                    break;
                }
                _ => Err(error.into()),
            },
            Err(Stop::Target(error)) => match error.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
                    broken = Some(Problem::DiskFull);
                    break;
                }
                _ => Err(error.into()),
            },
        };
        let _ = std::fs::remove_dir_all(&staged);
        match imported {
            Ok(Imported::AlreadyThere) => summary.already += 1,
            Ok(Imported::Added | Imported::Completed) => summary.passed += 1,
            Err(Error::Io(error)) if matches!(error.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded) => {
                broken = Some(Problem::DiskFull);
                break;
            }
            Err(error) => {
                tracing::warn!(%error, id = %item.recording.id, "no se pudo traer de la copia");
                summary.failed += 1;
            }
        }
        state.done += 1;
        state.bytes = start + migrate::wanted_bytes(&items, std::slice::from_ref(asked));
        summary.cancelled = !progress(state) && state.done < state.total;
    }
    let _ = std::fs::remove_dir_all(&scratch);
    match broken {
        Some(problem) => Err(problem.into()),
        None => Ok(summary),
    }
}

/// Trae a la carpeta de paso los archivos pedidos de un `Item`.
fn fetch(
    root: &Path,
    staged: &Path,
    item: &Item,
    want: &Want,
    tick: &mut dyn FnMut(u64) -> bool,
) -> std::result::Result<(), Stop> {
    std::fs::create_dir_all(staged).map_err(Stop::Target)?;
    let folder = item_dir(root, item);
    for name in &want.files {
        let Some(file) = item.files.iter().find(|file| file.name == *name) else {
            continue;
        };
        if !std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
            return Err(Stop::Source(ErrorKind::NotFound.into()));
        }
        copy_file(&folder.join(name), &staged.join(name), file.size, tick)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
