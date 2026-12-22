//! La copia en una carpeta (disco externo, AirDrop): lo mismo que `migrate.rs`
//! pasa por la red, para cuando los dos equipos no se ven. La lectura y la
//! escritura de la carpeta son de `atic_core::backup`; aquí están el estado que
//! muestra la UI (`backup_ui.rs`) y los hilos propios que tocan el disco.
//!
//! Arriba, lo que va de la copia ([`Work`]), puro. Una copia o un traspaso a la
//! vez. Cancelar (o salir de la app) deja lo que ya pasó: repetir solo pasa lo que
//! falta.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::backup::{self as disk, Backup, Progress, Summary};
use atic_core::migrate::{FileInfo, Item, Kind, Scope, Selection, Want};
use atic_core::{AppDirs, Db, MutexExt, Recording};
use chrono::{DateTime, Utc};

use crate::i18n::tf;
use crate::migrate::{self, Ask, Checks, Cleanup, Tally};

/// Lo que se deja libre además de la copia: la carpeta puede ser un pendrive chico.
const SPARE: u64 = 64 * 1024 * 1024;
/// Cuánto se espera al salir a que la copia quede ordenada.
const QUIT_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Save,
    Load,
}

/// Por qué no se pudo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Hay un traspaso andando.
    Busy,
    /// No se pudieron leer los datos de este equipo.
    Read,
    NotACopy,
    Empty,
    /// Falta este espacio.
    Space(u64),
    /// La carpeta elegida está dentro de los datos de Atic.
    Inside,
    Write,
    Import,
    /// No se pudo apagar la limpieza automática que borraría lo que llega.
    Cleanup,
    /// Lo que explica `atic_core`: la copia quedó a medias, no hay espacio, se
    /// desconectó el disco…
    Core(String),
}

/// El mensaje de `atic_core`, ya en el idioma de la app; de un error del sistema no,
/// que viene sin contexto: ahí vale `or`.
fn explained(error: &atic_core::Error, or: Reason) -> Reason {
    match error {
        atic_core::Error::Io(_) => or,
        other => {
            let message = other.to_ui(crate::i18n::english());
            let mut chars = message.chars();
            Reason::Core(chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default())
        }
    }
}

/// Una copia leída, antes de traerla.
#[derive(Clone, Debug)]
pub struct Review {
    pub dir: PathBuf,
    pub backup: Arc<Backup>,
    /// Lo que le falta a este equipo de todo lo que trae.
    pub want: Arc<Vec<Want>>,
    pub selection: Selection,
    pub free: Option<u64>,
    pub cleanup: Cleanup,
    /// Flip está abierto: pisaría el tablero que se traiga.
    pub board_open: bool,
    /// Hay un traspaso andando: todavía no se puede traer.
    pub busy: bool,
}

/// Lo elegido de una clase.
fn picks(selection: &Selection, kind: Kind) -> bool {
    match kind {
        Kind::Meeting => selection.meetings.is_some(),
        Kind::Captures => selection.captures,
        Kind::Texts => selection.texts,
        Kind::Board => selection.board,
        Kind::Settings => selection.settings,
    }
}

/// De lo pedido, lo que es de las clases elegidas.
fn chosen(items: &[Item], want: &[Want], selection: &Selection) -> Vec<Want> {
    let ids: HashSet<&str> =
        items.iter().filter(|item| picks(selection, item.kind)).map(|item| item.recording.id.as_str()).collect();
    want.iter().filter(|w| ids.contains(w.id.as_str())).cloned().collect()
}

impl Review {
    pub fn chosen(&self) -> Vec<Want> {
        chosen(&self.backup.items, &self.want, &self.selection)
    }

    /// Lo mismo que dice la tarjeta del traspaso, con lo elegido aquí.
    pub fn ask(&self, now: DateTime<Utc>) -> Ask {
        let want = self.chosen();
        let items: Vec<Item> = self.backup.items.iter().filter(|i| picks(&self.selection, i.kind)).cloned().collect();
        let arriving = Tally::wanted(&items, &want);
        let bytes = atic_core::migrate::wanted_bytes(&items, &want);
        let (expiring, expiring_captures) = migrate::expiring(self.cleanup, &items, &want, now);
        Ask {
            arriving,
            already: Tally::already(&items, &want),
            bytes,
            checks: Checks {
                missing: migrate::shortage(self.free, bytes),
                expiring,
                expiring_captures,
                board_open: self.board_open && arriving.board,
            },
        }
    }
}

/// En qué va la copia, como la muestra la UI.
#[derive(Clone, Debug)]
pub enum Stage {
    /// Contando lo de aquí o leyendo la carpeta.
    Preparing(Task),
    /// Leída la copia: falta confirmar.
    Review(Review),
    Copying { task: Task, progress: Progress, stopping: bool },
    Done {
        task: Task,
        /// Lo que quedó en la copia, o lo que llegó.
        moved: Tally,
        summary: Summary,
        /// El tablero no entró.
        board_skipped: bool,
        /// Dónde quedó la copia, para mostrarla.
        folder: Option<PathBuf>,
    },
    Failed { task: Task, reason: Reason },
}

/// El número de una vuelta y su aviso de cancelar: lo que lleva cada hilo.
#[derive(Clone, Debug)]
pub struct Ticket {
    run: u64,
    cancel: Arc<AtomicBool>,
}

impl Ticket {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Lo que va de la copia. Puro: sin disco ni hilos.
pub struct Work {
    stage: Option<Stage>,
    run: u64,
    cancel: Option<Arc<AtomicBool>>,
}

impl Work {
    pub const fn new() -> Self {
        Work { stage: None, run: 0, cancel: None }
    }

    /// Leyendo o copiando.
    pub fn busy(&self) -> bool {
        matches!(self.stage, Some(Stage::Preparing(_) | Stage::Copying { .. }))
    }

    fn ticket(&mut self) -> Ticket {
        self.run += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        Ticket { run: self.run, cancel }
    }

    pub fn begin(&mut self, task: Task) -> Option<Ticket> {
        if self.busy() {
            return None;
        }
        self.stage = Some(Stage::Preparing(task));
        Some(self.ticket())
    }

    /// No se puede empezar (hay un traspaso andando).
    pub fn refuse(&mut self, task: Task, reason: Reason) {
        if !self.busy() {
            self.stage = Some(Stage::Failed { task, reason });
        }
    }

    pub fn reviewed(&mut self, run: u64, review: Review) {
        if run == self.run && matches!(self.stage, Some(Stage::Preparing(Task::Load))) {
            self.stage = Some(Stage::Review(review));
        }
    }

    pub fn select(&mut self, selection: Selection) {
        if let Some(Stage::Review(review)) = self.stage.as_mut() {
            review.selection = selection;
        }
    }

    /// Lo que se acaba de mirar en este equipo, con la copia a la vista.
    pub fn looked(&mut self, seen: &Review) {
        if let Some(Stage::Review(review)) = self.stage.as_mut() {
            if review.dir == seen.dir {
                review.free = seen.free;
                review.cleanup = seen.cleanup;
                review.board_open = seen.board_open;
                review.busy = seen.busy;
            }
        }
    }

    /// «Traer»: la copia a la vista pasa a copiarse; dos veces no.
    pub fn confirm(&mut self) -> Option<(Ticket, Review)> {
        let Some(Stage::Review(review)) = self.stage.clone() else { return None };
        self.stage = Some(Stage::Copying { task: Task::Load, progress: Progress::default(), stopping: false });
        Some((self.ticket(), review))
    }

    pub fn progress(&mut self, run: u64, progress: Progress) {
        if run != self.run {
            return;
        }
        let (task, stopping) = match self.stage {
            Some(Stage::Preparing(task)) => (task, false),
            Some(Stage::Copying { task, stopping, .. }) => (task, stopping),
            _ => return,
        };
        self.stage = Some(Stage::Copying { task, progress, stopping });
    }

    /// El hilo de la vuelta `run` terminó.
    pub fn ended(&mut self, run: u64, stage: Stage) {
        if run == self.run && self.busy() {
            self.stage = Some(stage);
        }
    }

    /// «Cancelar» o «Listo». Copiando, se le avisa al hilo y se espera a que termine.
    pub fn cancel(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        match self.stage.as_mut() {
            Some(Stage::Copying { stopping, .. }) => *stopping = true,
            _ => self.stage = None,
        }
    }
}

// --- El pegamento -------------------------------------------------------------------

static WORK: Mutex<Work> = Mutex::new(Work::new());
/// Cambia con cada cosa que la UI tenga que volver a dibujar.
static VERSION: AtomicU64 = AtomicU64::new(0);
static THREADS: AtomicUsize = AtomicUsize::new(0);

fn change<T>(apply: impl FnOnce(&mut Work) -> T) -> T {
    let out = apply(&mut WORK.lock_or_recover());
    VERSION.fetch_add(1, Ordering::SeqCst);
    out
}

pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

/// Si se está leyendo o copiando (entonces no hay traspaso y no se duerme).
pub(crate) fn working() -> bool {
    demo().is_none() && WORK.lock_or_recover().busy()
}

/// La copia a la vista, si hay.
pub fn view() -> Option<Stage> {
    match demo() {
        Some(demo) => demo.stage(),
        None => WORK.lock_or_recover().stage.clone(),
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> bool {
    THREADS.fetch_add(1, Ordering::SeqCst);
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        work();
        THREADS.fetch_sub(1, Ordering::SeqCst);
    });
    if let Err(error) = &spawned {
        THREADS.fetch_sub(1, Ordering::SeqCst);
        tracing::warn!(%error, "copia: no arrancó un hilo");
    }
    spawned.is_ok()
}

fn start(task: Task) -> Option<Ticket> {
    if migrate::busy() {
        change(|work| work.refuse(task, Reason::Busy));
        return None;
    }
    let ticket = change(|work| work.begin(task));
    migrate::sync_awake();
    ticket
}

fn ended(run: u64, stage: Stage) {
    change(|work| work.ended(run, stage));
    migrate::sync_awake();
}

/// «Guardar una copia»: escribe lo elegido en `folder`.
pub fn save(selection: Selection, folder: PathBuf) {
    if demo().is_some() {
        return;
    }
    let Some(ticket) = start(Task::Save) else { return };
    let run = ticket.run;
    let spawned = spawn("copia-guardar", move || {
        let end = write(&ticket, selection, &folder).unwrap_or_else(|reason| Stage::Failed { task: Task::Save, reason });
        ended(ticket.run, end);
    });
    if !spawned {
        ended(run, Stage::Failed { task: Task::Save, reason: Reason::Write });
    }
}

/// «Traer una copia»: la lee y la muestra, sin tocar nada.
pub fn load(folder: PathBuf) {
    if demo().is_some() {
        return;
    }
    let Some(ticket) = start(Task::Load) else { return };
    let run = ticket.run;
    let spawned = spawn("copia-leer", move || {
        match read(folder) {
            Ok(review) => change(|work| work.reviewed(ticket.run, review)),
            Err(reason) => change(|work| work.ended(ticket.run, Stage::Failed { task: Task::Load, reason })),
        }
        migrate::sync_awake();
    });
    if !spawned {
        ended(run, Stage::Failed { task: Task::Load, reason: Reason::Read });
    }
}

/// Lo que se elige en la copia a la vista.
pub fn select(selection: Selection) {
    change(|work| work.select(selection));
}

/// Vuelve a mirar este equipo: el espacio, la limpieza, Flip y si hay un traspaso.
fn look(review: &mut Review) -> bool {
    let Ok(dirs) = AppDirs::new() else { return false };
    review.free = crate::system::free_space(&dirs.data_dir());
    review.cleanup = Cleanup::load(&dirs);
    review.board_open = crate::flip_board::board_open();
    review.busy = migrate::busy();
    true
}

/// «Revisar de nuevo» y «Traer»: con `then_bring`, si nada lo impide, se trae.
fn review_again(then_bring: bool) {
    if demo().is_some() {
        return;
    }
    let Some(Stage::Review(mut review)) = view() else { return };
    spawn("copia-traer", move || {
        if !look(&mut review) {
            return;
        }
        change(|work| work.looked(&review));
        let checks = review.ask(Utc::now()).checks;
        if !then_bring || review.busy || checks.missing > 0 || checks.board_open {
            return;
        }
        let Some((ticket, review)) = change(Work::confirm) else { return };
        migrate::sync_awake();
        let end = bring(&ticket, &review).unwrap_or_else(|reason| Stage::Failed { task: Task::Load, reason });
        ended(ticket.run, end);
    });
}

pub fn recheck() {
    review_again(false);
}

pub fn confirm() {
    review_again(true);
}

/// «Cancelar» y «Listo».
pub fn cancel() {
    if demo().is_some() {
        return;
    }
    change(Work::cancel);
    migrate::sync_awake();
}

/// Al salir de la app: se cancela y se espera un poco a que quede ordenado.
pub fn quit() {
    if !working() {
        return;
    }
    cancel();
    let until = Instant::now() + QUIT_WAIT;
    while THREADS.load(Ordering::SeqCst) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Si se llama como las carpetas que crea «Guardar una copia».
fn named_as_copy(dir: &Path) -> bool {
    dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("Atic copia ") || n.starts_with("Atic copy "))
}

/// Dónde se escribe: la carpeta elegida si ya es una copia; si no, «`name`» adentro,
/// sin meterse en la de otro equipo. `owner`: de quién es la copia que hay en una
/// carpeta, si hay.
fn target(chosen: &Path, name: &str, computer: &str, owner: impl Fn(&Path) -> Option<String>) -> PathBuf {
    // Una copia cortada puede no leerse todavía: se reconoce por el nombre.
    if named_as_copy(chosen) || owner(chosen).is_some() {
        return chosen.to_path_buf();
    }
    let mut dir = chosen.join(name);
    for n in 2..100 {
        match owner(&dir) {
            Some(other) if other != computer => dir = chosen.join(format!("{name} ({n})")),
            _ => break,
        }
    }
    dir
}

/// Lo que falta escribir: los archivos de `items` que no están ya en `existing`.
fn missing_bytes(items: &[Item], existing: &[Item]) -> u64 {
    let have: HashSet<(Kind, &str, &str)> = existing
        .iter()
        .flat_map(|item| item.files.iter().map(move |file| (item.kind, item.recording.id.as_str(), file.name.as_str())))
        .collect();
    items
        .iter()
        .flat_map(|item| item.files.iter().filter(|file| !have.contains(&(item.kind, item.recording.id.as_str(), file.name.as_str()))))
        .fold(0u64, |sum, file| sum.saturating_add(file.size))
}

fn library() -> Result<(AppDirs, Db), Reason> {
    migrate::library().map_err(|error| {
        tracing::warn!(%error, "copia: no se pudo abrir la base");
        Reason::Read
    })
}

fn write(ticket: &Ticket, selection: Selection, folder: &Path) -> Result<Stage, Reason> {
    let (dirs, db) = library()?;
    if folder.starts_with(dirs.data_dir()) {
        return Err(Reason::Inside);
    }
    let items = atic_core::migrate::inventory_all(&db, &dirs, &selection).map_err(|error| {
        tracing::warn!(%error, "copia: no se pudieron leer los datos");
        Reason::Read
    })?;
    let done = |summary, folder| Stage::Done { task: Task::Save, moved: Tally::of(&items), summary, board_skipped: false, folder };
    if items.is_empty() {
        return Ok(done(Summary::default(), None));
    }
    let computer = crate::computers::status().this_name;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let name = tf("pill.backup.folder", &[("date", &today)]);
    let dest = target(folder, &name, &computer, |dir| {
        disk::open(dir).ok().filter(|backup| !backup.items.is_empty()).map(|backup| backup.computer)
    });
    let existing = disk::open(&dest).map(|backup| backup.items).unwrap_or_default();
    let missing = shortage(crate::system::free_space(folder), missing_bytes(&items, &existing));
    if missing > 0 {
        return Err(Reason::Space(missing));
    }
    if ticket.cancelled() {
        return Ok(done(Summary { cancelled: true, ..Summary::default() }, None));
    }
    std::fs::create_dir_all(&dest).map_err(|error| {
        tracing::warn!(%error, "copia: no se pudo crear la carpeta");
        Reason::Write
    })?;
    let mut report = |progress: Progress| {
        change(|work| work.progress(ticket.run, progress));
        !ticket.cancelled()
    };
    let summary = disk::export(&db, &dirs, &selection, &computer, &dest, &mut report).map_err(|error| {
        tracing::warn!(%error, "copia: no se pudo escribir");
        explained(&error, Reason::Write)
    })?;
    Ok(done(summary, Some(dest)))
}

fn shortage(free: Option<u64>, bytes: u64) -> u64 {
    match free {
        Some(free) if bytes > 0 => bytes.saturating_add(SPARE).saturating_sub(free),
        _ => 0,
    }
}

/// La copia más nueva que haya directamente dentro de `folder`: es fácil elegir el
/// disco en vez de la carpeta «Atic copia…».
fn copy_inside(folder: &Path) -> Option<(PathBuf, Backup)> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| named_as_copy(path))
        .filter_map(|path| disk::open(&path).ok().map(|backup| (path, backup)))
        .max_by_key(|(_, backup)| backup.created_at)
}

fn read(folder: PathBuf) -> Result<Review, Reason> {
    let mut folder = folder;
    let opened = disk::open(&folder).or_else(|error| match error {
        atic_core::Error::Backup(disk::Problem::NotACopy) => {
            let (inside, backup) = copy_inside(&folder).ok_or(error)?;
            folder = inside;
            Ok(backup)
        }
        other => Err(other),
    });
    let backup = opened.map_err(|error| {
        tracing::warn!(%error, "copia: la carpeta no se pudo leer como copia");
        explained(&error, Reason::NotACopy)
    })?;
    if backup.items.is_empty() {
        return Err(Reason::Empty);
    }
    let (dirs, db) = library()?;
    let want = atic_core::migrate::wanted(&db, &dirs, &backup.items).map_err(|error| {
        tracing::warn!(%error, "copia: no se pudo revisar lo que ya había");
        Reason::Read
    })?;
    let mut review = Review {
        dir: folder,
        backup: Arc::new(backup),
        want: Arc::new(want),
        // Todo menos los ajustes, que cambian algo de este equipo.
        selection: Selection { settings: false, ..migrate::everything() },
        free: None,
        cleanup: Cleanup::default(),
        board_open: false,
        busy: false,
    };
    look(&mut review);
    Ok(review)
}

/// Lo que se trae, en orden: se va de a una cosa, para saber cuál entró, cuál ya
/// estaba y cuál falló, y para que los textos y el tablero tomen sus candados solo
/// lo que dura lo suyo. Los ajustes al final.
fn turns<'a>(items: &'a [Item], want: &'a [Want]) -> Vec<(&'a Item, &'a Want)> {
    let mut turns: Vec<(&Item, &Want)> =
        want.iter().filter_map(|asked| items.iter().find(|item| item.recording.id == asked.id).map(|item| (item, asked))).collect();
    turns.sort_by_key(|(item, _)| match item.kind {
        Kind::Meeting => 0,
        Kind::Captures => 1,
        Kind::Texts => 2,
        Kind::Board => 3,
        Kind::Settings => 4,
    });
    turns
}

/// El avance de lo que se está trayendo (`part`) dentro del total.
fn offset(base: Progress, part: Progress) -> Progress {
    Progress {
        done: base.done.saturating_add(part.done).min(base.total),
        bytes: base.bytes.saturating_add(part.bytes).min(base.total_bytes),
        ..base
    }
}

fn bring(ticket: &Ticket, review: &Review) -> Result<Stage, Reason> {
    let (dirs, db) = library()?;
    let items = &review.backup.items;
    let want = review.chosen();
    if !migrate::protect(&dirs, items, &want) {
        return Err(Reason::Cleanup);
    }
    let turns = turns(items, &want);
    let mut base = Progress { done: 0, total: turns.len(), bytes: 0, total_bytes: atic_core::migrate::wanted_bytes(items, &want) };
    change(|work| work.progress(ticket.run, base));
    let (mut summary, mut moved, mut board_skipped) = (Summary::default(), Tally::default(), false);
    // Lo que corta todo: se desconectó el disco, no queda espacio…
    let mut why = None;
    for (item, asked) in turns {
        if ticket.cancelled() {
            summary.cancelled = true;
            break;
        }
        let one = Backup { items: vec![item.clone()], created_at: review.backup.created_at, computer: review.backup.computer.clone() };
        let (item, asked) = (std::slice::from_ref(item), std::slice::from_ref(asked));
        let mut report = |part: Progress| {
            change(|work| work.progress(ticket.run, offset(base, part)));
            !ticket.cancelled()
        };
        let result = migrate::guarded(item[0].kind, || {
            disk::import(&db, &dirs, &review.dir, &one, &review.selection, &mut report).map_err(|error| {
                why = Some(explained(&error, Reason::Import));
                error.to_string()
            })
        });
        match result {
            Ok(part) => {
                summary.passed += part.passed;
                summary.already += part.already;
                summary.failed += part.failed;
                if part.passed > 0 {
                    moved.merge(Tally::wanted(item, asked));
                }
                if part.cancelled {
                    summary.cancelled = true;
                    break;
                }
            }
            Err(error) => {
                tracing::warn!(%error, kind = ?item[0].kind, "copia: no se pudo traer");
                summary.failed += 1;
                board_skipped |= item[0].kind == Kind::Board;
                if matches!(why, Some(Reason::Core(_))) {
                    break;
                }
            }
        }
        base.done += 1;
        base.bytes = base.bytes.saturating_add(atic_core::migrate::wanted_bytes(item, asked));
    }
    if review.selection.settings {
        // Los ajustes que llegan pueden volver a prender la limpieza que se apagó.
        migrate::protect(&dirs, items, &want);
        migrate::settings_changed();
    }
    migrate::mark_imported();
    match why {
        Some(why @ Reason::Core(_)) => Err(why),
        // No entró nada y todo falló: se dice como fallo.
        Some(why) if summary.passed == 0 && summary.already == 0 && !board_skipped => Err(why),
        _ => Ok(Stage::Done { task: Task::Load, moved, summary, board_skipped, folder: None }),
    }
}

// --- Revisión sin otra copia --------------------------------------------------------

/// `PILL_BACKUP_DEMO=guardar|copiando|listo|traer` (solo en debug): cada estado con
/// datos falsos, sin tocar el disco.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demo {
    Save,
    Copying,
    Done,
    Load,
}

impl Demo {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "guardar" => Some(Demo::Save),
            "copiando" => Some(Demo::Copying),
            "listo" => Some(Demo::Done),
            "traer" => Some(Demo::Load),
            _ => None,
        }
    }

    /// La copia falsa; «guardar» no tiene: es el diálogo de antes de empezar.
    pub(crate) fn stage(self) -> Option<Stage> {
        Some(match self {
            Demo::Save => return None,
            Demo::Copying => Stage::Copying {
                task: Task::Save,
                progress: Progress { done: 40, total: 190, bytes: 3_100_000_000, total_bytes: 15_600_000_000 },
                stopping: false,
            },
            Demo::Done => Stage::Done {
                task: Task::Save,
                moved: Tally { meetings: 67, captures: 120, texts: true, board: true, settings: false },
                summary: Summary { passed: 190, ..Summary::default() },
                board_skipped: false,
                folder: Some(PathBuf::from("/Volumes/Disco/Atic copia 2026-12-22")),
            },
            Demo::Load => Stage::Review(demo_review()),
        })
    }
}

fn demo_item(id: &str, kind: Kind, files: Vec<FileInfo>) -> Item {
    let mut recording = Recording::new(Utc::now());
    recording.id = id.to_string();
    Item { kind, recording, files, phone_id: None }
}

fn demo_review() -> Review {
    static REVIEW: LazyLock<Review> = LazyLock::new(|| {
        let file = |name: String, size| vec![FileInfo { name, size }];
        let mut items: Vec<Item> =
            (0..67).map(|n| demo_item(&format!("demo-{n}"), Kind::Meeting, file("mic.wav".into(), 230_000_000))).collect();
        let shots = (0..120).map(|n| FileInfo { name: format!("{n}.png"), size: 1_700_000 }).collect();
        items.push(demo_item("demo-capturas", Kind::Captures, shots));
        items.push(demo_item("demo-textos", Kind::Texts, file("scratchpad.json".into(), 12_000)));
        items.push(demo_item("demo-tablero", Kind::Board, file("note.json".into(), 3_200_000)));
        items.push(demo_item("demo-ajustes", Kind::Settings, file("config.json".into(), 4_000)));
        // Las primeras 12 reuniones ya estaban.
        let want = items
            .iter()
            .skip(12)
            .map(|item| Want { id: item.recording.id.clone(), files: item.files.iter().map(|f| f.name.clone()).collect() })
            .collect();
        Review {
            dir: PathBuf::from("demo"),
            backup: Arc::new(Backup {
                items,
                created_at: Utc::now() - chrono::Duration::days(2),
                computer: migrate::DEMO_NAME.to_string(),
            }),
            want: Arc::new(want),
            selection: Selection { meetings: Some(Scope::Full), captures: true, texts: true, board: true, settings: false },
            free: Some(500_000_000_000),
            cleanup: Cleanup { meeting_days: 0, capture_hours: 24 },
            board_open: false,
            busy: false,
        }
    });
    REVIEW.clone()
}

pub fn demo() -> Option<Demo> {
    static DEMO: LazyLock<Option<Demo>> = LazyLock::new(|| {
        if !cfg!(debug_assertions) {
            return None;
        }
        std::env::var("PILL_BACKUP_DEMO").ok().as_deref().and_then(Demo::parse)
    });
    *DEMO
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, kind: Kind, files: &[(&str, u64)]) -> Item {
        demo_item(id, kind, files.iter().map(|(name, size)| FileInfo { name: name.to_string(), size: *size }).collect())
    }

    fn review() -> Review {
        demo_review()
    }

    fn done() -> Stage {
        Stage::Done { task: Task::Save, moved: Tally::default(), summary: Summary::default(), board_skipped: false, folder: None }
    }

    #[test]
    fn una_copia_a_la_vez_y_lo_que_llega_tarde_no_cuenta() {
        let mut work = Work::new();
        let first = work.begin(Task::Save).unwrap();
        assert!(work.busy() && work.begin(Task::Load).is_none());
        work.progress(first.run, Progress { done: 1, total: 2, bytes: 5, total_bytes: 10 });
        assert!(matches!(work.stage, Some(Stage::Copying { task: Task::Save, stopping: false, .. })));
        work.ended(first.run + 1, done());
        assert!(work.busy());
        work.ended(first.run, done());
        assert!(matches!(work.stage, Some(Stage::Done { .. })) && !work.busy());
        // «Listo» la quita.
        work.cancel();
        assert!(work.stage.is_none());
    }

    #[test]
    fn cancelar_a_media_copia_avisa_al_hilo_y_espera_a_que_termine() {
        let mut work = Work::new();
        let ticket = work.begin(Task::Save).unwrap();
        work.progress(ticket.run, Progress::default());
        work.cancel();
        assert!(ticket.cancelled() && work.busy());
        assert!(matches!(work.stage, Some(Stage::Copying { stopping: true, .. })));
        work.progress(ticket.run, Progress { done: 1, ..Progress::default() });
        assert!(matches!(work.stage, Some(Stage::Copying { stopping: true, .. })));
        work.ended(ticket.run, done());
        assert!(!work.busy());
    }

    #[test]
    fn la_copia_leida_se_confirma_una_sola_vez() {
        let mut work = Work::new();
        assert!(work.confirm().is_none());
        let ticket = work.begin(Task::Load).unwrap();
        work.reviewed(ticket.run, review());
        assert!(matches!(work.stage, Some(Stage::Review(_))) && !work.busy());
        assert!(work.confirm().is_some());
        assert!(work.confirm().is_none() && work.busy());
    }

    #[test]
    fn cancelar_mientras_se_lee_no_muestra_nada() {
        let mut work = Work::new();
        let ticket = work.begin(Task::Load).unwrap();
        work.cancel();
        work.reviewed(ticket.run, review());
        assert!(ticket.cancelled() && work.stage.is_none());
    }

    #[test]
    fn lo_elegido_de_la_copia_define_lo_que_llega() {
        let mut review = review();
        let now = Utc::now();
        let all = review.ask(now);
        assert_eq!(all.arriving, Tally { meetings: 55, captures: 120, texts: true, board: true, settings: false });
        assert_eq!(all.already, Tally { meetings: 12, ..Tally::default() });
        assert!(all.checks.expiring_captures);
        review.selection = Selection { meetings: None, captures: false, texts: true, board: true, settings: true };
        review.board_open = true;
        let some = review.ask(now);
        assert_eq!(some.arriving, Tally { texts: true, board: true, settings: true, ..Tally::default() });
        assert_eq!(some.bytes, 12_000 + 3_200_000 + 4_000);
        assert!(!some.checks.expiring_captures && some.checks.board_open);
        review.free = Some(0);
        assert!(review.ask(now).checks.missing > 0);
    }

    #[test]
    fn si_se_elige_el_disco_se_encuentra_la_copia_que_tiene() {
        let disk_dir = std::env::temp_dir().join(format!("atic-disco-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&disk_dir);
        let put = |name: &str, day: &str| {
            let dir = disk_dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let raw = format!(r#"{{"format":1,"created_at":"{day}T10:00:00Z","computer":"A","items":[]}}"#);
            std::fs::write(dir.join("atic-copia.json"), raw).unwrap();
        };
        assert!(copy_inside(&disk_dir).is_none());
        put("Atic copia 2026-12-20", "2026-12-20");
        put("Atic copy 2026-12-22", "2026-12-22");
        put("Otra carpeta", "2026-12-23");
        std::fs::create_dir_all(disk_dir.join("Atic copia rota")).unwrap();
        let found = copy_inside(&disk_dir).unwrap().0;
        let _ = std::fs::remove_dir_all(&disk_dir);
        assert!(found.ends_with("Atic copy 2026-12-22"));
    }

    #[test]
    fn se_trae_de_a_una_cosa_con_los_ajustes_al_final() {
        let review = review();
        let want: Vec<Want> = review.want.iter().rev().cloned().collect();
        let kinds: Vec<Kind> = turns(&review.backup.items, &want).iter().map(|(item, _)| item.kind).collect();
        assert_eq!(kinds.len(), want.len());
        assert_eq!(&kinds[kinds.len() - 4..], [Kind::Captures, Kind::Texts, Kind::Board, Kind::Settings]);
        let base = Progress { done: 2, total: 5, bytes: 10, total_bytes: 40 };
        let part = Progress { done: 9, total: 9, bytes: 5, total_bytes: 5 };
        assert_eq!(offset(base, part), Progress { done: 5, total: 5, bytes: 15, total_bytes: 40 });
    }

    #[test]
    fn la_copia_va_en_su_propia_carpeta_o_se_suma_a_la_elegida() {
        let owner = |dir: &Path| -> Option<String> {
            // Como rutas y no como texto: en Windows `join` pone `\`.
            if dir == Path::new("/disco/mia") {
                Some("Mac".to_string())
            } else if dir == Path::new("/otro/Atic copia 2026-12-22") {
                Some("PC".to_string())
            } else {
                None
            }
        };
        let at = |chosen: &str| target(Path::new(chosen), "Atic copia 2026-12-22", "Mac", &owner);
        assert_eq!(at("/disco"), Path::new("/disco/Atic copia 2026-12-22"));
        assert_eq!(at("/disco/mia"), Path::new("/disco/mia"));
        assert_eq!(at("/disco/Atic copia 2026-01-01"), Path::new("/disco/Atic copia 2026-01-01"));
        // La de ese nombre es de otro equipo: no se mezcla.
        assert_eq!(at("/otro"), Path::new("/otro/Atic copia 2026-12-22 (2)"));
    }

    #[test]
    fn para_sumar_a_una_copia_solo_hace_falta_lo_que_no_esta() {
        let items = [item("a", Kind::Meeting, &[("mic.wav", 100), ("transcript.json", 5)])];
        let there = [item("a", Kind::Meeting, &[("transcript.json", 5)])];
        assert_eq!(missing_bytes(&items, &[]), 105);
        assert_eq!(missing_bytes(&items, &there), 100);
        assert_eq!(missing_bytes(&items, &items), 0);
        assert_eq!(shortage(Some(SPARE + 100), 100), 0);
        assert_eq!(shortage(Some(SPARE), 100), 100);
        assert_eq!(shortage(None, 100), 0);
    }
}
