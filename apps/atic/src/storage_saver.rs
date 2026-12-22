//! El ahorro de espacio automático (`compress_storage`), sin perder calidad:
//! el audio de las reuniones pasa a FLAC (`atic_transcribe::track`), los PNG de
//! capturas y del portapapeles se recomprimen sin cambiar un píxel
//! (`atic_capture::recompress`) y se borran las miniaturas que ya no son de
//! nadie. Los videos no se tocan.
//!
//! Va en un hilo de baja prioridad, de a una cosa, y se hace a un lado mientras
//! se graba, transcribe, importa o copia, o con poco disco. En desarrollo no
//! corre salvo con `PILL_COMPRESS=1` (ver `plan::allowed`).

#[path = "storage_saver_plan.rs"]
pub mod plan;

use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use atic_core::{AppDirs, Config, RecordingStatus};
use atic_transcribe::track;
use gpui::Context;
use serde::{Deserialize, Serialize};

use crate::clipboard::ocr_index;
use crate::meetings::data::Paths;
use crate::meetings::pipeline;

/// Al abrir, la pill termina de arrancar antes de ponerse a ordenar.
const START_DELAY: Duration = Duration::from_secs(3 * 60);
/// Cada cuánto se vuelve a mirar (y además tras cada transcripción).
const INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Cada cuánto se vuelve a preguntar mientras hay que esperar.
const BUSY_WAIT: Duration = Duration::from_secs(5);
/// Las cuentas, en la carpeta de la pill.
const LEDGER_FILE: &str = "storage-saver.json";

static QUIT: AtomicBool = AtomicBool::new(false);
/// Hay una tanda en curso (al salir se la espera un momento).
static WORKING: AtomicBool = AtomicBool::new(false);
/// Grabando o importando: solo la interfaz lo sabe (ver `watch`).
static UI_BUSY: AtomicBool = AtomicBool::new(false);
/// Alguien pidió una tanda antes de su hora.
static NUDGED: Mutex<bool> = Mutex::new(false);
static BELL: Condvar = Condvar::new();
/// Sube con cada cambio de lo que se muestra.
static VERSION: AtomicU64 = AtomicU64::new(0);
static VIEW: Mutex<View> = Mutex::new(View { meetings: 0, meetings_bytes: 0, progress: None, moved: 0 });
static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct View {
    meetings: usize,
    meetings_bytes: u64,
    progress: Option<Progress>,
    moved: u64,
}

/// Cuánto lleva la tanda, en bytes revisados.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    /// Esperando a que termine algo más importante.
    pub paused: bool,
}

/// Lo que se le cuenta al usuario.
#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    /// Todo lo ahorrado hasta ahora.
    pub saved: u64,
    /// Lo que ya se contó (se cerró con «Listo»).
    pub announced: u64,
    /// Las reuniones comprimidas que siguen ahí y lo que ocupan sus pistas.
    pub meetings: usize,
    pub meetings_bytes: u64,
    pub progress: Option<Progress>,
    /// Sube cada vez que una pista cambia de formato.
    pub moved: u64,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Sizes {
    before: u64,
    after: u64,
}

impl Sizes {
    fn add(&mut self, before: u64, after: u64) {
        self.before += before;
        self.after += after;
    }

    fn saved(&self) -> u64 {
        self.before.saturating_sub(self.after)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Ledger {
    /// Lo ya revisado (`clase/nombre` → largo), para no repetirlo.
    checked: BTreeMap<String, u64>,
    /// Antes y después de cada reunión comprimida.
    meetings: BTreeMap<String, Sizes>,
    captures: Sizes,
    clipboard: Sizes,
    announced: u64,
}

impl Ledger {
    fn saved(&self) -> u64 {
        self.meetings.values().map(Sizes::saved).sum::<u64>() + self.captures.saved() + self.clipboard.saved()
    }

    fn save(&self) {
        let Some(path) = crate::paths::file(LEDGER_FILE) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::other)
            .and_then(|raw| atic_core::write_atomic(&path, &raw));
        if let Err(error) = written {
            tracing::warn!(%error, "ahorro de espacio: no se pudieron guardar las cuentas");
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Las cuentas, leídas la primera vez.
fn with_ledger<T>(f: impl FnOnce(&mut Ledger) -> T) -> T {
    let mut slot = lock(&LEDGER);
    let ledger = slot.get_or_insert_with(|| {
        crate::paths::file(LEDGER_FILE)
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    });
    f(ledger)
}

fn publish(f: impl FnOnce(&mut View)) {
    f(&mut lock(&VIEW));
    VERSION.fetch_add(1, Ordering::Release);
}

/// Cambia cuando hay algo nuevo que mostrar.
pub fn version() -> u64 {
    VERSION.load(Ordering::Acquire)
}

pub fn snapshot() -> Snapshot {
    if let Some(demo) = demo() {
        return demo_snapshot(demo);
    }
    let (saved, announced) = with_ledger(|ledger| (ledger.saved(), ledger.announced));
    let view = *lock(&VIEW);
    Snapshot {
        saved,
        announced,
        meetings: view.meetings,
        meetings_bytes: view.meetings_bytes,
        progress: view.progress,
        moved: view.moved,
    }
}

/// «Listo» de la tarjeta: lo ahorrado queda contado.
pub fn dismiss() {
    if demo().is_some() {
        DEMO_DISMISSED.store(true, Ordering::Relaxed);
    } else {
        with_ledger(|ledger| {
            ledger.announced = ledger.saved();
            ledger.save();
        });
    }
    VERSION.fetch_add(1, Ordering::Release);
}

// --- El hilo ----------------------------------------------------------------------

fn allowed() -> bool {
    #[cfg(target_os = "macos")]
    let dev_app = crate::platform::bundle_id().is_none_or(|id| id.starts_with("com.ciat.atic.pill"));
    #[cfg(not(target_os = "macos"))]
    let dev_app = false;
    let env = std::env::var("PILL_COMPRESS").ok();
    plan::allowed(cfg!(debug_assertions), dev_app || crate::dev::on(), env.as_deref())
}

pub fn start() {
    if demo().is_some() {
        return;
    }
    if let Err(error) = std::thread::Builder::new().name("ahorro-espacio".into()).spawn(run) {
        tracing::warn!(%error, "no arrancó el ahorro de espacio");
    }
}

/// Que mire de nuevo sin esperar su hora (terminó una transcripción).
pub fn nudge() {
    *lock(&NUDGED) = true;
    BELL.notify_all();
}

/// Al salir: que corte, y un momento para que limpie lo que dejó a medias.
pub fn stop() {
    QUIT.store(true, Ordering::Relaxed);
    BELL.notify_all();
    for _ in 0..40 {
        if !WORKING.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Grabando (reunión o pantalla) o importando: se mira desde la pill, que es
/// quien lo sabe.
pub(crate) fn watch(cx: &mut Context<crate::Pill>) {
    if demo().is_some() || !allowed() {
        return;
    }
    cx.spawn(async move |pill, cx| loop {
        cx.background_executor().timer(Duration::from_secs(2)).await;
        let alive = pill.update(cx, |pill, cx| {
            let studio = crate::meetings::studio(cx);
            let busy = !matches!(studio.read(cx).stage(), crate::meetings::Stage::Idle)
                || pill.screen_rec.active()
                // Guardando la grabación de pantalla (o dibujando su cursor).
                || pill.screen_rec.clock().is_some()
                || crate::meetings::importing(cx);
            UI_BUSY.store(busy, Ordering::Relaxed);
        });
        if alive.is_err() {
            break;
        }
    })
    .detach();
}

fn quitting() -> bool {
    QUIT.load(Ordering::Relaxed)
}

/// Duerme `time` (o hasta un aviso, con `wake`). `false`: se está saliendo.
fn sleep(time: Duration, wake: bool) -> bool {
    let nudged = lock(&NUDGED);
    let (mut nudged, _) = BELL
        .wait_timeout_while(nudged, time, |nudged| !(quitting() || (wake && *nudged)))
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if wake {
        *nudged = false;
    }
    !quitting()
}

fn run() {
    ocr_index::lower_priority();
    let (Ok(dirs), Ok(paths)) = (AppDirs::new(), Paths::resolve()) else {
        return;
    };
    refresh_meetings(&paths);
    if !allowed() || !sleep(START_DELAY, false) {
        return;
    }
    loop {
        if enabled(&dirs) {
            pass(&dirs, &paths);
        }
        if !sleep(INTERVAL, true) {
            break;
        }
    }
}

fn enabled(dirs: &AppDirs) -> bool {
    Config::load(&dirs.config_path()).compress_storage
}

/// Hay algo más importante en curso, o no queda disco.
fn busy(dirs: &AppDirs) -> bool {
    UI_BUSY.load(Ordering::Relaxed)
        || pipeline::working()
        || crate::migrate::busy()
        || crate::backup::working()
        || crate::system::free_space(&dirs.data_dir()).is_some_and(|free| free < plan::MIN_FREE)
}

/// Espera a que no haya nada más importante. `false`: dejar la tanda.
fn wait_turn(dirs: &AppDirs, progress: Option<Progress>) -> bool {
    loop {
        if quitting() || !enabled(dirs) {
            return false;
        }
        let paused = busy(dirs);
        let now = progress.map(|progress| Progress { paused, ..progress });
        if lock(&VIEW).progress != now {
            publish(|view| view.progress = now);
        }
        if !paused {
            return true;
        }
        if !sleep(BUSY_WAIT, false) {
            return false;
        }
    }
}

// --- La tanda ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Captures,
    Clipboard,
}

impl Class {
    fn folder(self) -> &'static str {
        match self {
            Class::Captures => "captures",
            Class::Clipboard => "clipboard",
        }
    }
}

enum Job {
    Track { id: String, path: PathBuf, stem: &'static str },
    Image { class: Class, path: PathBuf },
}

struct Item {
    job: Job,
    bytes: u64,
}

fn pass(dirs: &AppDirs, paths: &Paths) {
    WORKING.store(true, Ordering::Release);
    let mut items = tracks(paths);
    // El portapapeles primero: es lo que más imágenes junta.
    items.extend(images(&dirs.clipboard_dir(), Class::Clipboard));
    items.extend(images(&dirs.captures_dir(), Class::Captures));
    let total: u64 = items.iter().map(|item| item.bytes).sum();
    let before = with_ledger(|ledger| ledger.saved());
    let show = total >= plan::SHOW_PROGRESS;
    let mut done = 0;
    let mut ix = 0;
    while ix < items.len() {
        let progress = show.then_some(Progress { done, total, paused: false });
        if !wait_turn(dirs, progress) {
            break;
        }
        let item = &items[ix];
        let finished = match &item.job {
            Job::Track { id, path, stem } => compress_track(dirs, paths, id, path, stem),
            Job::Image { class, path } => {
                recompress_image(*class, path);
                true
            }
        };
        // Cortada a medias (llegó una transcripción, una grabación…): la misma, después.
        if finished {
            done += item.bytes;
            ix += 1;
        } else if !sleep(Duration::from_secs(1), false) {
            break;
        }
    }
    if !quitting() && enabled(dirs) {
        clean_thumbs(dirs);
    }
    let saved = with_ledger(|ledger| ledger.saved()).saturating_sub(before);
    if saved > 0 {
        tracing::info!(saved, "ahorro de espacio: tanda terminada");
    }
    publish(|view| view.progress = None);
    WORKING.store(false, Ordering::Release);
}

fn age(at: std::io::Result<SystemTime>) -> Duration {
    at.ok().and_then(|at| SystemTime::now().duration_since(at).ok()).unwrap_or_default()
}

/// Las pistas WAV que ya se pueden pasar a FLAC.
fn tracks(paths: &Paths) -> Vec<Item> {
    let recordings = match paths.db().and_then(|db| Ok(db.list_recordings()?)) {
        Ok(recordings) => recordings,
        Err(error) => {
            tracing::warn!(%error, "ahorro de espacio: no se leyeron las reuniones");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for rec in recordings {
        let stage = stage_of(rec.status);
        let ended = rec.started_at + chrono::Duration::seconds(rec.duration_secs.max(0));
        let ended = (chrono::Utc::now() - ended).to_std().unwrap_or_default();
        let dir = paths.recording_dir(&rec.id);
        for stem in ["mic", "system"] {
            let Some(path) = track::track_path(&dir, stem).filter(|path| path.extension().is_some_and(|e| e == "wav")) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let key = track_key(&rec.id, stem);
            if !plan::meeting_ready(stage, ended, age(meta.modified()))
                || with_ledger(|ledger| ledger.checked.get(&key) == Some(&meta.len()))
            {
                continue;
            }
            out.push(Item { job: Job::Track { id: rec.id.clone(), path, stem }, bytes: meta.len() });
        }
    }
    out
}

fn stage_of(status: RecordingStatus) -> plan::Meeting {
    match status {
        RecordingStatus::Transcribed | RecordingStatus::Summarized => plan::Meeting::Done,
        RecordingStatus::Recorded | RecordingStatus::Error => plan::Meeting::Pending,
        RecordingStatus::Transcribing | RecordingStatus::Summarizing => plan::Meeting::Busy,
    }
}

fn track_key(id: &str, stem: &str) -> String {
    format!("recordings/{id}/{stem}")
}

/// Una pista a FLAC. `false`: se cortó a medias y hay que volver a intentarlo.
fn compress_track(dirs: &AppDirs, paths: &Paths, id: &str, wav: &Path, stem: &str) -> bool {
    // El mismo candado que la transcripción: no pueden chocar.
    let Some(hold) = pipeline::hold(id) else {
        return true;
    };
    // Con el candado tomado se mira de nuevo: pudo borrarse o empezar otro trabajo.
    let ready = paths
        .db()
        .ok()
        .and_then(|db| db.get_recording(id).ok().flatten())
        .is_some_and(|rec| stage_of(rec.status) != plan::Meeting::Busy);
    if !ready || crate::meetings::track_playing(wav) {
        return true;
    }
    // Una copia o una transcripción que retiene las pistas va primero.
    let Some(_turn) = atic_core::housekeeping::compress_turn() else {
        return false;
    };
    let cut = Cell::new(false);
    let checked: Cell<Option<Instant>> = Cell::new(None);
    let keep_going = || {
        let mut go = !quitting()
            && !hold.wanted()
            && !atic_core::housekeeping::tracks_held() && !crate::meetings::track_playing(wav);
        // Lo demás toca disco: una vez por segundo basta.
        if go && checked.get().is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
            checked.set(Some(Instant::now()));
            // `busy` no cuenta el candado propio (ver `pipeline::working`).
            go = !busy(dirs) && enabled(dirs);
        }
        if !go {
            cut.set(true);
        }
        go && !cut.get()
    };
    let key = track_key(id, stem);
    match track::compress(wav, &keep_going) {
        Ok(Some(done)) => {
            with_ledger(|ledger| {
                ledger.meetings.entry(id.to_string()).or_default().add(done.before, done.after);
                ledger.checked.remove(&key);
                ledger.save();
            });
            publish(|view| view.moved += 1);
            refresh_meetings(paths);
        }
        Ok(None) if cut.get() => return false,
        Ok(None) => {
            // No convenía: no se vuelve a probar mientras no cambie.
            if let Ok(meta) = std::fs::metadata(wav) {
                with_ledger(|ledger| {
                    ledger.checked.insert(key, meta.len());
                    ledger.save();
                });
            }
        }
        Err(error) => tracing::warn!(%error, path = %wav.display(), "ahorro de espacio: la pista no se comprimió"),
    }
    true
}

/// Los PNG de una carpeta que todavía no se revisaron. De paso bota los
/// temporales de una vez que se cortó y olvida lo revisado que ya no está.
fn images(dir: &Path, class: Class) -> Vec<Item> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let prefix = format!("{}/", class.folder());
    let mut present = HashSet::new();
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if name.ends_with(atic_capture::recompress::TEMP_SUFFIX) {
            if age(meta.modified()) >= plan::SETTLED {
                let _ = std::fs::remove_file(entry.path());
            }
            continue;
        }
        if !name.to_ascii_lowercase().ends_with(".png") || (class == Class::Clipboard && !name.starts_with("img-")) {
            continue;
        }
        present.insert(format!("{prefix}{name}"));
        if age(meta.modified()) >= plan::SETTLED {
            found.push((format!("{prefix}{name}"), entry.path(), meta.len()));
        }
    }
    with_ledger(|ledger| {
        ledger.checked.retain(|key, _| !key.starts_with(&prefix) || present.contains(key));
        found
            .into_iter()
            .filter(|(key, _, len)| ledger.checked.get(key) != Some(len))
            .map(|(_, path, bytes)| Item { job: Job::Image { class, path }, bytes })
            .collect()
    })
}

/// Un PNG más chico con los mismos píxeles, llevándose su miniatura y el texto
/// que ya se le leyó (los dos van por el largo del archivo).
fn recompress_image(class: Class, path: &Path) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let (len, Ok(modified)) = (meta.len(), meta.modified()) else {
        return;
    };
    let Ok(original) = std::fs::read(path) else {
        return;
    };
    if original.len() as u64 != len {
        return;
    }
    let key = format!("{}/{name}", class.folder());
    let Some(small) = atic_capture::recompress::recompress_png(&original) else {
        with_ledger(|ledger| {
            ledger.checked.insert(key, len);
            ledger.save();
        });
        return;
    };
    let new_len = small.len() as u64;
    // Antes de cambiar el archivo, para que no haya un momento sin ellos.
    let old_thumb = crate::clipboard::thumbnail_for(path, len);
    let new_thumb = crate::clipboard::thumbnail_for(path, new_len);
    let carried = match (&old_thumb, &new_thumb) {
        (Some(old), Some(new)) => old.is_file() && std::fs::copy(old, new).is_ok(),
        _ => false,
    };
    if let Some(text) = ocr_index::text(&ocr_index::key("", name, len)) {
        ocr_index::store(&ocr_index::key("", name, new_len), &text);
    }
    match atic_capture::recompress::replace_unchanged(path, &small, len, modified) {
        Ok(true) => {
            if let Some(old) = old_thumb.filter(|_| carried) {
                let _ = std::fs::remove_file(old);
            }
            crate::clipboard::forget_previews();
            with_ledger(|ledger| {
                match class {
                    Class::Captures => ledger.captures.add(len, new_len),
                    Class::Clipboard => ledger.clipboard.add(len, new_len),
                }
                ledger.checked.insert(key, new_len);
                ledger.save();
            });
            VERSION.fetch_add(1, Ordering::Release);
        }
        // Se borró, cambió o no se pudo escribir: queda como estaba.
        result => {
            if let Some(new) = new_thumb.filter(|_| carried) {
                let _ = std::fs::remove_file(new);
            }
            if let Err(error) = result {
                tracing::warn!(%error, path = %path.display(), "ahorro de espacio: la imagen no se reescribió");
            }
        }
    }
}

/// Todas las imágenes que pueden tener miniatura, por nombre sin extensión y
/// largo. `None` si algo no se pudo leer: ahí no se borra nada.
fn live_images(dirs: &AppDirs) -> Option<HashSet<(String, u64)>> {
    let mut live = HashSet::new();
    let mut add = |path: &Path| {
        if let (Some(stem), Ok(meta)) = (path.file_stem(), std::fs::metadata(path)) {
            live.insert((stem.to_string_lossy().into_owned(), meta.len()));
        }
    };
    let videos = crate::screen_recording::recordings_dir();
    for dir in [Some(dirs.captures_dir()), Some(dirs.clipboard_dir()), videos].into_iter().flatten() {
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    add(&entry.ok()?.path());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    // El historial puede apuntar a imágenes de otras carpetas: el de ahora y el
    // de versiones anteriores.
    for (path, _) in atic_clipboard::Store::open(&dirs.clipboard_dir()).ok()?.images().ok()? {
        add(Path::new(&path));
    }
    match std::fs::read(dirs.clipboard_dir().join("history.json")) {
        Ok(raw) => {
            let items: Vec<serde_json::Value> = serde_json::from_slice(&raw).ok()?;
            for path in items.iter().filter_map(|item| item.get("image_path")?.as_str()) {
                add(Path::new(path));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some(live)
}

/// Borra las miniaturas que no son de ninguna imagen.
fn clean_thumbs(dirs: &AppDirs) {
    let Some(thumbs) = crate::paths::file("thumbs") else {
        return;
    };
    let (Ok(entries), Some(live)) = (std::fs::read_dir(thumbs), live_images(dirs)) else {
        return;
    };
    let mut deleted = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let name = entry.file_name();
        if meta.is_file()
            && plan::orphan_thumb(&name.to_string_lossy(), age(meta.modified()), &live)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            deleted += 1;
        }
    }
    if deleted > 0 {
        crate::clipboard::forget_previews();
        tracing::info!(deleted, "ahorro de espacio: miniaturas sin imagen");
    }
}

/// Cuántas reuniones comprimidas siguen ahí y cuánto ocupan sus pistas.
fn refresh_meetings(paths: &Paths) {
    let ids: Vec<String> = with_ledger(|ledger| ledger.meetings.keys().cloned().collect());
    let (mut count, mut bytes) = (0, 0);
    for id in ids {
        let dir = paths.recording_dir(&id);
        let size: u64 = ["mic", "system"]
            .iter()
            .filter_map(|stem| track::track_path(&dir, stem))
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len())
            .sum();
        if size > 0 {
            count += 1;
            bytes += size;
        }
    }
    publish(|view| {
        view.meetings = count;
        view.meetings_bytes = bytes;
    });
}

// --- Cuánto ocupa todo (Ajustes) ---------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub meetings: u64,
    pub captures: u64,
    pub clipboard: u64,
    pub videos: u64,
}

/// Recorre las carpetas: lento, solo en un hilo de fondo.
pub fn measure() -> Usage {
    if demo().is_some() {
        return Usage { meetings: 1_825_000_000, captures: 214_000_000, clipboard: 486_000_000, videos: 3_435_000_000 };
    }
    let Ok(dirs) = AppDirs::new() else {
        return Usage::default();
    };
    Usage {
        meetings: folder_size(&dirs.recordings_dir()),
        captures: folder_size(&dirs.captures_dir()),
        clipboard: folder_size(&dirs.clipboard_dir()),
        videos: crate::screen_recording::recordings_dir().map_or(0, |dir| folder_size(&dir)),
    }
}

fn folder_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?, entry)))
        .map(|(meta, entry)| if meta.is_dir() { folder_size(&entry.path()) } else { meta.len() })
        .sum()
}

// --- Revisión sin datos reales -----------------------------------------------------

/// `PILL_SAVER_DEMO=anuncio|avance|ajustes` (solo en debug): datos falsos, sin
/// tocar el disco.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demo {
    Card,
    Progress,
    Settings,
}

static DEMO_DISMISSED: AtomicBool = AtomicBool::new(false);

pub fn demo() -> Option<Demo> {
    static DEMO: LazyLock<Option<Demo>> = LazyLock::new(|| {
        if !cfg!(debug_assertions) {
            return None;
        }
        match std::env::var("PILL_SAVER_DEMO").ok().as_deref() {
            Some("anuncio") => Some(Demo::Card),
            Some("avance") => Some(Demo::Progress),
            Some("ajustes") => Some(Demo::Settings),
            _ => None,
        }
    });
    *DEMO
}

fn demo_snapshot(demo: Demo) -> Snapshot {
    const GB: u64 = 1 << 30;
    let full = Snapshot {
        saved: 23 * GB + GB / 10,
        announced: 0,
        meetings: 67,
        meetings_bytes: GB + 7 * GB / 10,
        progress: None,
        moved: 0,
    };
    match demo {
        Demo::Card if DEMO_DISMISSED.load(Ordering::Relaxed) => Snapshot { announced: full.saved, ..full },
        Demo::Progress => Snapshot {
            saved: 40 << 20,
            meetings: 3,
            progress: Some(Progress { done: 10 * GB, total: 25 * GB, paused: false }),
            ..full
        },
        _ => full,
    }
}
