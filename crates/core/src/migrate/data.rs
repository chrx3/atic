//! Lo que no son reuniones: capturas, textos (fragmentos y bloc) y el tablero de
//! Flip; los ajustes, en `settings.rs`. Los formatos son los de la pill
//! (`apps/atic/src/snippets.rs` y `flip_board.rs`).
//!
//! Lo que se manda no es el archivo que la app está escribiendo sino una foto de
//! él, en una carpeta cuyo nombre lleva la huella del contenido: así los tamaños
//! ofrecidos calzan al mandar. Ese nombre viaja en `recording.title`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::time::SystemTime;

use serde_json::{json, Value};

use super::*;

/// La red admite 5.000 archivos y 20 GB por [`Item`].
const CAPTURES_PER_ITEM: usize = 4_000;
const CAPTURES_BYTES_PER_ITEM: u64 = 15 << 30;
/// Las imágenes del tablero que caben en un [`Item`], junto a la nota.
const BOARD_ASSETS: usize = 4_000;
/// Un JSON más grande que esto no lo escribió Atic.
const MAX_JSON: u64 = 64 << 20;

pub(super) const TEXTS_FILE: &str = "textos.json";
pub(super) const BOARD_FILE: &str = "note.json";
pub(super) const SETTINGS_FILE: &str = "ajustes.json";

/// La página del tablero y su margen, como en `flip_board.rs`.
const PAGE_W: f64 = 1200.0;
const PAGE_H: f64 = 900.0;
const MAX_PAGES: i64 = 10;
const MARGIN: f64 = 24.0;

pub(crate) fn captures_id(part: usize) -> String {
    match part {
        0 => CAPTURES_ID.to_string(),
        n => format!("{CAPTURES_ID}-{}", n + 1),
    }
}

/// Los nombres que puede traer cada clase.
pub(crate) fn allowed_name(kind: Kind, name: &str) -> bool {
    is_transferable(name)
        && match kind {
            Kind::Meeting | Kind::Board => true,
            Kind::Captures => is_media(name),
            Kind::Texts => name == TEXTS_FILE,
            Kind::Settings => name == SETTINGS_FILE,
        }
}

fn is_media(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ["png", "jpg", "jpeg", "webp", "gif", "mp4", "mov"].iter().any(|known| known.eq_ignore_ascii_case(ext)))
}

// --- Lo que se ofrece -----------------------------------------------------------

/// Un [`Item`] por cada clase elegida que tenga algo (las capturas, en varios).
pub(super) fn inventory(dirs: &AppDirs, selection: &Selection, out: &Path) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    if selection.captures {
        items.extend(captures(dirs)?);
    }
    if selection.texts {
        if let Some(raw) = texts_snapshot(dirs)? {
            items.push(publish(out, Kind::Texts, TEXTS_ID, &[(TEXTS_FILE, &raw)], &[])?);
        }
    }
    if selection.board {
        items.extend(board(dirs, out)?);
    }
    if selection.settings {
        if let Some(raw) = settings::snapshot(dirs)? {
            items.push(publish(out, Kind::Settings, SETTINGS_ID, &[(SETTINGS_FILE, &raw)], &[])?);
        }
    }
    Ok(items)
}

/// La fila de relleno de lo que no es una reunión.
fn filler(id: String, title: String) -> Recording {
    let mut recording = Recording::new(Utc::now());
    recording.id = id;
    recording.title = title;
    recording
}

fn captures(dirs: &AppDirs) -> Result<Vec<Item>> {
    let mut parts: Vec<Vec<FileInfo>> = Vec::new();
    let mut bytes = 0;
    for file in folder_files(&dirs.captures_dir())?.into_iter().filter(|file| is_media(&file.name)) {
        let full = parts.last().is_none_or(|part| part.len() >= CAPTURES_PER_ITEM || bytes + file.size > CAPTURES_BYTES_PER_ITEM);
        if full {
            parts.push(Vec::new());
            bytes = 0;
        }
        bytes += file.size;
        if let Some(part) = parts.last_mut() {
            part.push(file);
        }
    }
    Ok(parts
        .into_iter()
        .enumerate()
        .map(|(n, files)| Item { kind: Kind::Captures, recording: filler(captures_id(n), String::new()), files, phone_id: None })
        .collect())
}

/// Deja en `out/<id>-<huella>/` los archivos que se van a mandar: los `written`
/// se escriben y los `linked` (imágenes, que no cambian) se enlazan.
fn publish(out: &Path, kind: Kind, id: &str, written: &[(&str, &[u8])], linked: &[(String, PathBuf, u64)]) -> Result<Item> {
    let mut hasher = DefaultHasher::new();
    for (name, bytes) in written {
        (name, bytes).hash(&mut hasher);
    }
    for (name, _, size) in linked {
        (name, size).hash(&mut hasher);
    }
    let token = format!("{id}-{:016x}", hasher.finish());
    let dir = out.join(&token);
    std::fs::create_dir_all(&dir)?;
    let mut files = Vec::new();
    for (name, bytes) in written {
        let path = dir.join(name);
        if std::fs::metadata(&path).map_or(true, |meta| meta.len() != bytes.len() as u64) {
            crate::write_atomic(&path, bytes)?;
        }
        files.push(FileInfo { name: name.to_string(), size: bytes.len() as u64 });
    }
    for (name, from, size) in linked {
        let to = dir.join(name);
        if std::fs::metadata(&to).map_or(true, |meta| meta.len() != *size) {
            let _ = std::fs::remove_file(&to);
            if std::fs::hard_link(from, &to).is_err() {
                copy_beside(from, &to)?;
            }
        }
        files.push(FileInfo { name: name.clone(), size: *size });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Item { kind, recording: filler(id.to_string(), token), files, phone_id: None })
}

/// Copia a un temporal al lado y recién ahí toma su nombre.
fn copy_beside(from: &Path, to: &Path) -> std::io::Result<()> {
    let tmp = to.with_file_name(".migrate.tmp");
    std::fs::copy(from, &tmp)
        .and_then(|_| std::fs::rename(&tmp, to))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

// --- Lo que falta, de dónde sale y cómo entra -------------------------------------

/// Lo que se pide. De los JSON no se sabe si traen algo nuevo sin verlos: se
/// piden siempre y `import` contesta `AlreadyThere`.
pub(super) fn wanted(dirs: &AppDirs, item: &Item) -> Vec<String> {
    let mut names = HashSet::new();
    let files: Vec<String> = item
        .files
        .iter()
        .filter(|file| allowed_name(item.kind, &file.name) && names.insert(file.name.to_lowercase()))
        .filter(|file| item.kind != Kind::Captures || std::fs::symlink_metadata(dirs.captures_dir().join(&file.name)).is_err())
        .map(|file| file.name.clone())
        .collect();
    match item.kind {
        Kind::Board if !files.iter().any(|name| name == BOARD_FILE) => Vec::new(),
        _ => files,
    }
}

pub(super) fn source_dir(dirs: &AppDirs, item: &Item, out: &Path) -> Result<PathBuf> {
    if item.kind == Kind::Captures {
        return Ok(dirs.captures_dir());
    }
    let token = &item.recording.title;
    if !is_safe_name(token) {
        return Err(invalid("archivo", token));
    }
    Ok(out.join(token))
}

pub(super) fn import(dirs: &AppDirs, item: &Item, want: &Want, staged: &Path) -> Result<Imported> {
    let mut seen = HashSet::new();
    let mut offered = Vec::new();
    for name in &want.files {
        let file = item
            .files
            .iter()
            .find(|file| file.name == *name)
            .filter(|_| allowed_name(item.kind, name) && seen.insert(name.to_lowercase()))
            .ok_or_else(|| invalid("archivo", name))?;
        offered.push(file);
    }
    if item.kind == Kind::Captures {
        return import_captures(dirs, &offered, staged);
    }
    for file in &offered {
        check_staged(staged, file)?;
    }
    let json = |name: &str| -> Result<Value> {
        let path = staged.join(name);
        if !want.files.iter().any(|wanted| wanted == name) {
            return Err(invalid("archivo", name));
        }
        read_json(&path)?.ok_or_else(|| invalid("archivo", name))
    };
    match item.kind {
        Kind::Texts => import_texts(dirs, &json(TEXTS_FILE)?),
        Kind::Board => import_board(dirs, json(BOARD_FILE)?, staged),
        Kind::Settings => settings::import(dirs, &json(SETTINGS_FILE)?),
        Kind::Meeting | Kind::Captures => Err(invalid("id", &item.recording.id)),
    }
}

fn check_staged(staged: &Path, file: &FileInfo) -> Result<()> {
    let name = &file.name;
    let meta = std::fs::symlink_metadata(staged.join(name))
        .map_err(|error| IoError::new(error.kind(), format!("no llegó {name}: {error}")))?;
    if !meta.is_file() || meta.len() != file.size {
        return Err(IoError::new(ErrorKind::InvalidData, format!("{name} llegó incompleto o con otro tamaño")).into());
    }
    Ok(())
}

/// Un JSON; `None` si no está. Uno que no se entiende es un error: quien llama
/// no le escribe encima.
pub(super) fn read_json(path: &Path) -> Result<Option<Value>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut raw = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut raw)?;
    match serde_json::from_slice(&raw) {
        Ok(value) if raw.len() as u64 <= MAX_JSON => Ok(Some(value)),
        _ => Err(unreadable(path)),
    }
}

pub(super) fn unreadable(path: &Path) -> Error {
    IoError::new(ErrorKind::InvalidData, format!("no se entiende {}: no se toca", path.display())).into()
}

/// Lo mismo para armar la oferta: lo que no se entiende se deja fuera.
pub(super) fn read_source(path: &Path) -> Option<Value> {
    read_json(path).unwrap_or_else(|error| {
        tracing::warn!(%error, "se deja fuera de lo que se pasa");
        None
    })
}

fn import_captures(dirs: &AppDirs, offered: &[&FileInfo], staged: &Path) -> Result<Imported> {
    let dir = dirs.captures_dir();
    let mut pending = Vec::new();
    for file in offered {
        // Ya está: no se reemplaza.
        if std::fs::symlink_metadata(dir.join(&file.name)).is_ok() {
            continue;
        }
        check_staged(staged, file)?;
        pending.push(file.name.as_str());
    }
    if pending.is_empty() {
        return Ok(Imported::AlreadyThere);
    }
    std::fs::create_dir_all(&dir)?;
    let mut moved = Vec::new();
    let mut apply = || -> Result<()> {
        for &name in &pending {
            // La limpieza de capturas mira la fecha del archivo: cuenta desde que llegó.
            std::fs::File::options().write(true).open(staged.join(name))?.set_modified(SystemTime::now())?;
            move_file(&staged.join(name), &dir.join(name))?;
            moved.push(name);
        }
        Ok(())
    };
    if let Err(error) = apply() {
        for name in moved {
            if move_file(&dir.join(name), &staged.join(name)).is_err() {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
        return Err(error);
    }
    Ok(Imported::Added)
}

// --- Textos -----------------------------------------------------------------------

/// Un fragmento, con la forma que exige la pill: uno mal formado le haría
/// descartar el archivo entero.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snippet {
    id: String,
    name: String,
    body: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    updated_at_ms: u64,
}

#[derive(Default, Deserialize)]
struct LocalSnippets {
    #[serde(default)]
    added: Vec<Snippet>,
    #[serde(default)]
    hidden: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pad {
    #[serde(default)]
    body: String,
    #[serde(default)]
    updated_at_ms: u64,
}

struct TextFiles {
    local: PathBuf,
    atic: PathBuf,
    pad: PathBuf,
}

fn text_files(dirs: &AppDirs) -> TextFiles {
    TextFiles {
        local: dirs.data_dir().join("pill").join("snippets-local.json"),
        atic: dirs.snippets_dir().join("snippets.json"),
        pad: dirs.snippets_dir().join("scratchpad.json"),
    }
}

/// Los fragmentos bien formados de una lista.
fn snippets_in(value: &Value) -> Vec<Snippet> {
    let list = value.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|entry| Snippet::deserialize(entry).ok())
        .filter(|s| !s.id.is_empty() && s.id.len() <= 200)
        .collect()
}

/// Los que se ven (sin los borrados ni repetidos) y el bloc, en un solo archivo.
fn texts_snapshot(dirs: &AppDirs) -> Result<Option<Vec<u8>>> {
    let files = text_files(dirs);
    let local = read_source(&files.local).and_then(|value| LocalSnippets::deserialize(value).ok()).unwrap_or_default();
    let mut all = read_source(&files.atic).map(|value| snippets_in(&value)).unwrap_or_default();
    all.extend(local.added);
    let mut seen: HashSet<String> = local.hidden.into_iter().collect();
    all.retain(|s| seen.insert(s.id.clone()));
    let pad = read_source(&files.pad).and_then(|value| Pad::deserialize(value).ok()).filter(|pad| !pad.body.trim().is_empty());
    if all.is_empty() && pad.is_none() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_vec_pretty(&json!({ "snippets": all, "pad": pad }))?))
}

/// Los fragmentos de `incoming` que no están en `have`: ni su id ni su nombre con
/// el mismo texto.
fn missing_snippets(have: &[Snippet], hidden: &[String], incoming: Vec<Snippet>) -> Vec<Snippet> {
    let mut ids: HashSet<String> = have.iter().map(|s| s.id.clone()).chain(hidden.iter().cloned()).collect();
    let mut same: HashSet<(String, String)> = have.iter().map(|s| (s.name.clone(), s.body.clone())).collect();
    incoming
        .into_iter()
        .filter(|s| ids.insert(s.id.clone()) && same.insert((s.name.clone(), s.body.clone())))
        .collect()
}

/// El bloc con `incoming` al final, si no estaba ya.
fn appended_pad(have: &str, incoming: &str) -> Option<String> {
    let extra = incoming.trim();
    if extra.is_empty() || have.contains(extra) {
        return None;
    }
    Some(match have.trim_end() {
        "" => incoming.to_string(),
        have => format!("{have}\n\n{extra}"),
    })
}

fn import_texts(dirs: &AppDirs, incoming: &Value) -> Result<Imported> {
    let files = text_files(dirs);
    // Primero se lee todo lo de aquí: con algo ilegible no se escribe nada.
    let local_raw = read_json(&files.local)?;
    let had_local = local_raw.is_some();
    let mut local_raw = local_raw.unwrap_or_else(|| json!({}));
    // `is_object`: serde también lee un arreglo como struct, y ahí no se puede escribir.
    let local = LocalSnippets::deserialize(&local_raw).ok().filter(|_| local_raw.is_object()).ok_or_else(|| unreadable(&files.local))?;
    let pad_raw = read_json(&files.pad)?;
    let had_pad = pad_raw.is_some();
    let mut pad_raw = pad_raw.unwrap_or_else(|| json!({}));
    let pad = Pad::deserialize(&pad_raw).ok().filter(|_| pad_raw.is_object()).ok_or_else(|| unreadable(&files.pad))?;

    // Uno ilegible de Atic se ve como vacío, igual que en la pill: no se escribe.
    let mut have = read_source(&files.atic).map(|value| snippets_in(&value)).unwrap_or_default();
    have.extend(local.added);
    let new = missing_snippets(&have, &local.hidden, snippets_in(&incoming["snippets"]));
    let body = appended_pad(&pad.body, incoming["pad"]["body"].as_str().unwrap_or_default());
    if new.is_empty() && body.is_none() {
        return Ok(Imported::AlreadyThere);
    }
    if !new.is_empty() {
        let mut added = local_raw["added"].as_array().cloned().unwrap_or_default();
        for snippet in &new {
            added.push(serde_json::to_value(snippet)?);
        }
        local_raw["added"] = added.into();
        crate::write_atomic_str(&files.local, &serde_json::to_string_pretty(&local_raw)?)?;
    }
    if let Some(body) = body {
        pad_raw["body"] = body.into();
        pad_raw["updatedAtMs"] = u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default().into();
        crate::write_atomic_str(&files.pad, &serde_json::to_string_pretty(&pad_raw)?)?;
    }
    Ok(if had_local || had_pad || !have.is_empty() { Imported::Completed } else { Imported::Added })
}

// --- Tablero ----------------------------------------------------------------------

fn board_dir(dirs: &AppDirs) -> PathBuf {
    dirs.notes_dir().join(BOARD_ID)
}

fn pages(note: &Value) -> &[Value] {
    note["pages"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn page_blocks(page: &Value) -> &[Value] {
    page["blocks"].as_array().map(Vec::as_slice).unwrap_or_default()
}

/// Todos los bloques, de todas las páginas.
fn all_blocks(note: &Value) -> impl Iterator<Item = &Value> {
    pages(note).iter().flat_map(page_blocks)
}

/// La nota y las imágenes que menciona.
fn board(dirs: &AppDirs, out: &Path) -> Result<Option<Item>> {
    let dir = board_dir(dirs);
    let Some(note) = read_source(&dir.join(BOARD_FILE)) else {
        return Ok(None);
    };
    if all_blocks(&note).next().is_none() {
        return Ok(None);
    }
    let assets = dir.join("assets");
    let mut seen = HashSet::new();
    let mut linked = Vec::new();
    for name in all_blocks(&note).filter_map(|block| block["asset"].as_str()) {
        if !is_transferable(name) || name.eq_ignore_ascii_case(BOARD_FILE) || !seen.insert(name.to_lowercase()) {
            continue;
        }
        let path = assets.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => linked.push((name.to_string(), path, meta.len())),
            _ => tracing::warn!(name, "falta una imagen del tablero"),
        }
    }
    if linked.len() > BOARD_ASSETS {
        tracing::warn!(total = linked.len(), "demasiadas imágenes en el tablero: van las primeras");
        linked.truncate(BOARD_ASSETS);
    }
    let raw = serde_json::to_vec_pretty(&note)?;
    publish(out, Kind::Board, BOARD_ID, &[(BOARD_FILE, &raw)], &linked).map(Some)
}

fn import_board(dirs: &AppDirs, incoming: Value, staged: &Path) -> Result<Imported> {
    if !incoming["pages"].is_array() {
        return Err(invalid("archivo", BOARD_FILE));
    }
    let dir = board_dir(dirs);
    let file = dir.join(BOARD_FILE);
    let local = read_json(&file)?;
    if local.as_ref().is_some_and(|note| !note.is_object()) {
        return Err(unreadable(&file));
    }
    let had = local.is_some();
    let mut created = Vec::new();
    let result = merge_board(local, incoming, staged, &dir.join("assets"), &mut created).and_then(|merged| {
        let Some(note) = merged else {
            return Ok(Imported::AlreadyThere);
        };
        crate::write_atomic_str(&file, &serde_json::to_string_pretty(&note)?)?;
        Ok(if had { Imported::Completed } else { Imported::Added })
    });
    if result.is_err() {
        for path in created {
            let _ = std::fs::remove_file(path);
        }
    }
    result
}

fn is_ink(block: &Value) -> bool {
    block["kind"] == "ink"
}

fn strokes(block: &Value) -> &[Value] {
    block["strokes"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn points(stroke: &Value) -> Vec<(f64, f64)> {
    let list = stroke["points"].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter().filter_map(|p| Some((p[0].as_f64()?, p[1].as_f64()?))).collect()
}

/// El mismo trazo, aunque esté corrido páginas enteras (así se suman): repetir
/// el traspaso no lo duplica.
fn same_stroke(a: &Value, b: &Value) -> bool {
    let (pa, pb) = (points(a), points(b));
    if pa.is_empty() || pa.len() != pb.len() {
        return a == b;
    }
    let shift = pa[0].0 - pb[0].0;
    let rest = shift.rem_euclid(PAGE_W);
    a["color"] == b["color"]
        && a["width"] == b["width"]
        && (rest < 0.5 || PAGE_W - rest < 0.5)
        && pa.iter().zip(&pb).all(|(p, q)| (p.0 - q.0 - shift).abs() < 0.5 && (p.1 - q.1).abs() < 0.5)
}

/// El ancho que ocupa un trazo.
fn span(stroke: &Value) -> Option<(f64, f64)> {
    points(stroke).iter().fold(None, |span, &(x, _)| Some(span.map_or((x, x), |(min, max): (f64, f64)| (min.min(x), max.max(x)))))
}

fn frame(block: &Value) -> Option<(f64, f64)> {
    let (w, h) = (block["w"].as_f64().unwrap_or(0.0), block["h"].as_f64().unwrap_or(0.0));
    (w > 0.0 && h > 0.0).then(|| (block["x"].as_f64().unwrap_or(0.0), w))
}

fn page_of(center: f64) -> i64 {
    (center / PAGE_W).floor().max(0.0) as i64
}

/// El bloque del que se sabe que no es el mismo que ninguno de aquí.
fn is_new_block(block: &Value, here: &[Value]) -> bool {
    match block["id"].as_str() {
        Some(id) => !here.iter().any(|other| other["id"] == id),
        None => {
            let bare = |value: &Value| {
                let mut value = value.clone();
                if let Some(object) = value.as_object_mut() {
                    object.remove("x");
                    object.remove("y");
                }
                value
            };
            let block = bare(block);
            !here.iter().any(|other| bare(other) == block)
        }
    }
}

/// Deja la imagen del bloque en `into`; `false` si el bloque no se puede traer
/// (apunta fuera de su carpeta).
fn adopt_asset(block: &mut Value, from: &Path, into: &Path, created: &mut Vec<PathBuf>) -> Result<bool> {
    let Some(name) = block["asset"].as_str().map(str::to_string) else {
        return Ok(true);
    };
    if !is_safe_name(&name) {
        return Ok(false);
    }
    let source = from.join(&name);
    if std::fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_file()) {
        block["asset"] = bring(&source, into, &name, created)?.into();
    }
    Ok(true)
}

/// Copia `source` a `into` sin pisar nada: con el nombre ocupado por otra imagen,
/// prueba `nombre-2`, `nombre-3`…
fn bring(source: &Path, into: &Path, name: &str, created: &mut Vec<PathBuf>) -> Result<String> {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, format!(".{extension}")),
        None => (name, String::new()),
    };
    for n in 1..1000 {
        let candidate = if n == 1 { name.to_string() } else { format!("{stem}-{n}{extension}") };
        let target = into.join(&candidate);
        match std::fs::symlink_metadata(&target) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                std::fs::create_dir_all(into)?;
                copy_beside(source, &target)?;
                created.push(target);
                return Ok(candidate);
            }
            Err(error) => return Err(error.into()),
            Ok(meta) if meta.is_file() && same_content(&target, source)? => return Ok(candidate),
            Ok(_) => {}
        }
    }
    Err(invalid("archivo", name))
}

pub(crate) fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0; 64 * 1024], vec![0; 64 * 1024]);
    loop {
        let read = a.read(&mut left)?;
        if read == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

/// Suma a `local` lo que `incoming` trae y no está: `None` si no hay nada.
///
/// Sin tablero aquí (o vacío) entra tal cual. Si no, los bloques nuevos van en
/// páginas a la derecha, sin mover los de aquí, y los trazos se juntan en el
/// bloque de tinta que ya hay (la pill solo edita uno).
fn merge_board(
    local: Option<Value>,
    mut incoming: Value,
    from: &Path,
    into: &Path,
    created: &mut Vec<PathBuf>,
) -> Result<Option<Value>> {
    let Some(mut note) = local.filter(|note| all_blocks(note).next().is_some()) else {
        if all_blocks(&incoming).next().is_none() {
            return Ok(None);
        }
        for page in incoming["pages"].as_array_mut().into_iter().flatten() {
            let Some(blocks) = page["blocks"].as_array_mut() else {
                continue;
            };
            let mut kept = Vec::new();
            for mut block in std::mem::take(blocks) {
                if adopt_asset(&mut block, from, into, created)? {
                    kept.push(block);
                }
            }
            *blocks = kept;
        }
        return Ok(Some(incoming));
    };

    // El tablero es la página sin título.
    let board = |page: &Value| page["title"].as_str().is_some_and(str::is_empty);
    let theirs = pages(&incoming).iter().find(|page| board(page)).map(page_blocks).unwrap_or_default();
    let here: Vec<Value> = all_blocks(&note).cloned().collect();
    let mine = pages(&note).iter().find(|page| board(page)).map(page_blocks).unwrap_or_default();
    let my_strokes: Vec<&Value> = mine.iter().filter(|b| is_ink(b)).flat_map(strokes).collect();

    let new_blocks: Vec<Value> = theirs.iter().filter(|b| !is_ink(b) && is_new_block(b, &here)).cloned().collect();
    let new_strokes: Vec<Value> = theirs
        .iter()
        .filter(|b| is_ink(b))
        .flat_map(strokes)
        .filter(|stroke| !my_strokes.iter().any(|have| same_stroke(have, stroke)))
        .cloned()
        .collect();
    if new_blocks.is_empty() && new_strokes.is_empty() {
        return Ok(None);
    }

    // Cuántas páginas ocupa lo de aquí y desde cuál viene lo de allá.
    let right = mine
        .iter()
        .filter(|b| !is_ink(b))
        .filter_map(frame)
        .map(|(x, w)| x + w)
        .chain(my_strokes.iter().filter_map(|s| span(s)).map(|(_, max)| max))
        .fold(None::<f64>, |max, x| Some(max.map_or(x, |max| max.max(x))));
    let used = right.map_or(0, |right| (right / PAGE_W).ceil().max(1.0) as i64);
    let first = new_blocks
        .iter()
        .filter_map(frame)
        .map(|(x, w)| page_of(x + w / 2.0))
        .chain(new_strokes.iter().filter_map(span).map(|(min, max)| page_of((min + max) / 2.0)))
        .min()
        .unwrap_or(0);
    // Con el tablero lleno, lo que no cabe queda en la última página.
    let shift = |page: i64| ((page - first + used).min(MAX_PAGES - 1) - page) as f64 * PAGE_W;

    let template = theirs.iter().find(|b| is_ink(b)).cloned();
    let mut placed = Vec::new();
    let mut loose = 0;
    for mut block in new_blocks {
        if !adopt_asset(&mut block, from, into, created)? || !block.is_object() {
            continue;
        }
        match frame(&block) {
            Some((x, w)) => block["x"] = (x + shift(page_of(x + w / 2.0))).into(),
            // Sin marco la pill lo apilaría en la primera página, encima de lo de aquí.
            None => {
                block["x"] = (used.min(MAX_PAGES - 1) as f64 * PAGE_W + MARGIN).into();
                block["y"] = (MARGIN + loose as f64 * 112.0).into();
                block["w"] = 280.0.into();
                block["h"] = 96.0.into();
                loose += 1;
            }
        }
        placed.push(block);
    }
    let moved: Vec<Value> = new_strokes
        .into_iter()
        .map(|mut stroke| {
            let Some((min, max)) = span(&stroke) else {
                return stroke;
            };
            let dx = shift(page_of((min + max) / 2.0));
            for point in stroke["points"].as_array_mut().into_iter().flatten() {
                if let Some(x) = point[0].as_f64() {
                    point[0] = (x + dx).into();
                }
            }
            stroke
        })
        .collect();

    let secs = Utc::now().timestamp();
    if !note["pages"].is_array() {
        note["pages"] = json!([]);
    }
    let Some(list) = note["pages"].as_array_mut() else {
        return Ok(None);
    };
    let index = match list.iter().position(board) {
        Some(index) => index,
        None => {
            list.push(json!({ "id": format!("atic-page-{secs}"), "title": "", "blocks": [] }));
            list.len() - 1
        }
    };
    let page = &mut list[index];
    let mut blocks = page["blocks"].as_array().cloned().unwrap_or_default();
    blocks.extend(placed);
    if !moved.is_empty() {
        match blocks.iter_mut().find(|b| is_ink(b)) {
            Some(ink) => {
                let mut all = strokes(ink).to_vec();
                all.extend(moved);
                ink["strokes"] = all.into();
            }
            None => {
                let mut ink = template.unwrap_or_else(|| json!({ "kind": "ink", "height": 0 }));
                let mut id = ink["id"].as_str().unwrap_or("ink").to_string();
                while here.iter().any(|b| b["id"] == id.as_str()) {
                    id.push_str("-t");
                }
                ink["id"] = id.into();
                ink["x"] = 0.0.into();
                ink["y"] = 0.0.into();
                ink["w"] = (MAX_PAGES as f64 * PAGE_W).into();
                ink["h"] = PAGE_H.into();
                ink["strokes"] = moved.into();
                blocks.push(ink);
            }
        }
    }
    page["blocks"] = blocks.into();
    page["updated_at"] = secs.into();
    note["updated_at"] = secs.into();
    Ok(Some(note))
}

// --- Sumar sobre una copia anterior ------------------------------------------------

/// Al guardar encima de una copia, la foto de ahora (`new`) recibe lo que la
/// copia (`old`) tenía y aquí ya no está: nada de lo guardado se pierde. Lo que
/// está en los dos queda como está ahora. `same_computer`: la copia es de este
/// equipo, y su bloc es una versión vieja del mismo.
pub(crate) fn fold_previous(kind: Kind, old: &Path, new: &Path, same_computer: bool) -> Result<()> {
    let file = match kind {
        Kind::Texts => TEXTS_FILE,
        Kind::Board => BOARD_FILE,
        Kind::Settings => SETTINGS_FILE,
        Kind::Meeting | Kind::Captures => return Ok(()),
    };
    let (Some(before), Some(now)) = (read_json(&old.join(file))?, read_json(&new.join(file))?) else {
        return Ok(());
    };
    let folded = match kind {
        Kind::Texts => {
            let mut all = snippets_in(&now["snippets"]);
            let gone = missing_snippets(&all, &[], snippets_in(&before["snippets"]));
            all.extend(gone);
            let mine = now["pad"]["body"].as_str().unwrap_or_default();
            let theirs = before["pad"]["body"].as_str().unwrap_or_default();
            let body = match appended_pad(mine, theirs) {
                _ if same_computer && !mine.trim().is_empty() => mine.to_string(),
                Some(body) => body,
                None => mine.to_string(),
            };
            let pad = (!body.trim().is_empty()).then(|| json!({ "body": body, "updatedAtMs": now["pad"]["updatedAtMs"].as_u64().unwrap_or_default() }));
            Some(json!({ "snippets": all, "pad": pad }))
        }
        Kind::Board => merge_board(Some(now), before, old, new, &mut Vec::new())?,
        _ => Some(settings::fold(before, now)),
    };
    if let Some(folded) = folded {
        let raw = serde_json::to_vec_pretty(&folded)?;
        if std::fs::read(new.join(file))? != raw {
            crate::write_atomic(&new.join(file), &raw)?;
        }
    }
    Ok(())
}
