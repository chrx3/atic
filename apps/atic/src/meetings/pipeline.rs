//! El trabajo pesado de Reuniones fuera del hilo de la ventana: transcribir
//! (Groq), resumir (el proveedor de Atic, con streaming), guardar lo editado,
//! renombrar, borrar y mandar el resumen por correo. Portado de
//! `src-tauri/src/{transcription,summarization,mail,commands}.rs` sin Tauri:
//! en vez de eventos, cada trabajo largo devuelve un canal con sus avances.
//!
//! Todo lee la configuración y la base en cada llamada (como `data`): Atic
//! puede cambiarlas mientras esta ventana está abierta.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;

use atic_core::{secrets, Config, RecordingStatus, SecretKind, Speaker, Summary, Transcript};
use atic_mailer::{self as mailer, OutgoingMail, SmtpConfig};
use atic_summarize::{self as summarize, SummarizerConfig, SummaryTemplate};
use atic_transcribe::track::track_path;
use atic_transcribe::TrackInput;
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};

use super::data::Paths;
use super::text;
use crate::i18n::{t, tf};

/// Lo que va llegando de un trabajo largo.
#[derive(Clone)]
pub enum Update {
    /// La base ya dice «Transcribiendo»/«Resumiendo»: hay que releer la lista.
    Started,
    /// Transcripción: de 0 a 1.
    Progress(f32),
    /// Resumen por partes (Groq o cupos chicos).
    Stage(Stage),
    /// Resumen: el texto nuevo que escribió el modelo.
    Delta(String),
    /// El final, siempre el último.
    Done(Result<Option<Summary>, Failure>),
    /// La transcripción salió de la cola sin correr (se borró la reunión): no
    /// llega `Done`.
    Dropped,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// Sin llave de Groq: la ventana ofrece conseguirla y pegarla ahí mismo.
    MissingGroqKey,
    Message(String),
}

impl Failure {
    pub fn text(&self) -> String {
        match self {
            Failure::MissingGroqKey => {
                t("pill.meetings.pipeline.needKey").into()
            }
            Failure::Message(text) => text.clone(),
        }
    }
}

fn fail(text: impl Into<String>) -> Failure {
    Failure::Message(text.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stage {
    pub kind: StageKind,
    pub part: u32,
    pub of: u32,
    pub wait_secs: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageKind {
    Map,
    Wait,
    Reduce,
}

impl Stage {
    /// La línea corta bajo el resumen que se escribe.
    pub fn label(&self) -> String {
        match self.kind {
            StageKind::Reduce => t("pill.meetings.pipeline.joining").into(),
            StageKind::Wait if self.wait_secs > 0 => {
                tf("pill.meetings.pipeline.waitSecs", &[("secs", &self.wait_secs)])
            }
            StageKind::Wait => t("pill.meetings.pipeline.wait").into(),
            StageKind::Map if self.of > 1 => tf("pill.meetings.pipeline.part", &[("part", &self.part), ("of", &self.of)]),
            StageKind::Map => t("pill.meetings.pipeline.reading").into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Transcribe,
    Summarize,
}

/// En qué estado queda la grabación al terminar un trabajo. Un resumen que
/// falla no deja la reunión «con error»: la transcripción sigue sirviendo, y
/// si ya había un resumen anterior, ese sigue ahí.
pub fn status_after(job: Job, ok: bool, has_summary: bool) -> RecordingStatus {
    match (job, ok) {
        (Job::Transcribe, true) => RecordingStatus::Transcribed,
        (Job::Transcribe, false) => RecordingStatus::Error,
        (Job::Summarize, true) => RecordingStatus::Summarized,
        (Job::Summarize, false) if has_summary => RecordingStatus::Summarized,
        (Job::Summarize, false) => RecordingStatus::Transcribed,
    }
}

/// Cómo queda una reunión según lo que tiene en disco: al fallar de nuevo
/// una transcripción, la anterior sigue sirviendo, y un trabajo que se cae a
/// medias no la deja «Transcribiendo» para siempre.
pub fn settled(has_transcript: bool, has_summary: bool) -> RecordingStatus {
    match (has_transcript, has_summary) {
        (_, true) => RecordingStatus::Summarized,
        (true, false) => RecordingStatus::Transcribed,
        (false, false) => RecordingStatus::Error,
    }
}

fn settled_on_disk(paths: &Paths, id: &str) -> RecordingStatus {
    settled(paths.transcript_path(id).exists(), paths.summary_path(id).exists())
}

/// Las reuniones con un trabajo en curso en este proceso. La pill y la
/// ventana lanzan los suyos cada una por su lado: sin esto, la misma reunión
/// se podía transcribir dos veces a la vez (doble cupo de Groq).
static RUNNING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// La que tiene tomada el ahorro de espacio y si un trabajo ya la está pidiendo.
static HELD: Mutex<Option<(String, bool)>> = Mutex::new(None);

fn take_running(id: &str) -> bool {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    running.get_or_insert_with(HashSet::new).insert(id.to_string())
}

fn free_running(id: &str) {
    if let Some(running) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        running.remove(id);
    }
}

/// Si la tiene el ahorro de espacio, le pide que la suelte.
fn ask_to_give_way(id: &str) -> bool {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    match held.as_mut().filter(|(held, _)| held == id) {
        Some((_, wanted)) => {
            *wanted = true;
            true
        }
        None => false,
    }
}

/// El mismo candado de [`Claim`] para el ahorro de espacio (`storage_saver`):
/// nadie transcribe ni resume esa reunión mientras tanto. No toca su estado.
pub(crate) struct Hold(String);

/// `None` si la reunión ya tiene un trabajo en curso.
pub(crate) fn hold(id: &str) -> Option<Hold> {
    if !take_running(id) {
        return None;
    }
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some((id.to_string(), false));
    Some(Hold(id.to_string()))
}

impl Hold {
    /// Alguien quiere transcribirla o resumirla: hay que soltarla.
    pub(crate) fn wanted(&self) -> bool {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(id, wanted)| *wanted && *id == self.0)
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        *HELD.lock().unwrap_or_else(|e| e.into_inner()) = None;
        free_running(&self.0);
    }
}

/// ¿Se está transcribiendo o resumiendo algo? (Sin contar lo que tiene el ahorro.)
pub(crate) fn working() -> bool {
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(id, _)| id.clone());
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    running.as_ref().is_some_and(|running| running.iter().any(|id| Some(id) != held.as_ref()))
}

/// El trabajo de una reunión mientras dura. Al soltarse (también si el hilo
/// entra en pánico) la libera y, si la base quedó en «Transcribiendo» o
/// «Resumiendo», la deja como dice el disco.
struct Claim {
    paths: Paths,
    id: String,
}

impl Claim {
    /// Se llama desde el hilo del trabajo: puede esperar un momento a que el
    /// ahorro de espacio suelte la reunión.
    fn take(paths: &Paths, id: &str) -> Result<Self, Failure> {
        for _ in 0..200 {
            if take_running(id) {
                return Ok(Self { paths: paths.clone(), id: id.to_string() });
            }
            if !ask_to_give_way(id) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(50));
        }
        Err(fail(t("pill.meetings.pipeline.alreadyRunning")))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let stuck = self
            .paths
            .db()
            .ok()
            .and_then(|db| db.get_recording(&self.id).ok().flatten())
            .is_some_and(|rec| busy(rec.status));
        if stuck {
            set_status(&self.paths, &self.id, settled_on_disk(&self.paths, &self.id));
        }
        free_running(&self.id);
        // Recién transcrita, su audio ya puede ocupar menos.
        crate::storage_saver::nudge();
    }
}

/// Corre un trabajo sin dejar escapar un pánico: quien espera siempre recibe su
/// `Done` y la ventana no se queda con «Transcribiendo…».
fn caught<T>(job: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
        .unwrap_or_else(|_| Err(fail(t("pill.meetings.pipeline.crashed"))))
}

// --- Cola de transcripción -------------------------------------------------------

/// Cuántas transcripciones corren a la vez en toda la app.
const MAX_TRANSCRIPTIONS: usize = 2;

/// Las transcripciones que esperan y las que corren. Pura: lo que acompaña a
/// cada una (`T`) y los hilos van aparte. Las pedidas a mano van antes que las
/// automáticas; entre iguales, por orden de llegada.
struct Queue<T> {
    waiting: VecDeque<Waiting<T>>,
    running: HashMap<String, T>,
}

struct Waiting<T> {
    id: String,
    item: T,
    manual: bool,
    /// Eliminada con «Deshacer» a la vista: no parte mientras tanto.
    shelved: bool,
}

impl<T: Clone> Queue<T> {
    fn new() -> Self {
        Self { waiting: VecDeque::new(), running: HashMap::new() }
    }

    /// Entra a la cola, o devuelve lo que ya tenía si está esperando o
    /// corriendo: la misma reunión no se transcribe dos veces.
    fn push(&mut self, id: &str, manual: bool, item: impl FnOnce() -> T) -> T {
        if let Some(item) = self.get(id) {
            if manual {
                self.hurry(id);
            }
            return item;
        }
        let item = item();
        self.insert(Waiting { id: id.to_string(), item: item.clone(), manual, shelved: false });
        item
    }

    fn insert(&mut self, entry: Waiting<T>) {
        let at = if entry.manual {
            self.waiting.iter().position(|w| !w.manual).unwrap_or(self.waiting.len())
        } else {
            self.waiting.len()
        };
        self.waiting.insert(at, entry);
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.waiting.iter().position(|w| w.id == id)
    }

    fn get(&self, id: &str) -> Option<T> {
        self.running.get(id).or_else(|| self.waiting.iter().find(|w| w.id == id).map(|w| &w.item)).cloned()
    }

    /// Una automática que el usuario pide a mano pasa adelante.
    fn hurry(&mut self, id: &str) {
        let Some(at) = self.position(id).filter(|&at| !self.waiting[at].manual) else {
            return;
        };
        if let Some(mut entry) = self.waiting.remove(at) {
            entry.manual = true;
            self.insert(entry);
        }
    }

    fn shelve(&mut self, id: &str, shelved: bool) {
        if let Some(at) = self.position(id) {
            self.waiting[at].shelved = shelved;
        }
    }

    /// La que parte ahora, si queda cupo.
    fn start(&mut self, cap: usize) -> Option<(String, T)> {
        if self.running.len() >= cap {
            return None;
        }
        let at = self.waiting.iter().position(|w| !w.shelved)?;
        let Waiting { id, item, .. } = self.waiting.remove(at)?;
        self.running.insert(id.clone(), item.clone());
        Some((id, item))
    }

    /// Terminó (bien, mal o con pánico): deja su cupo.
    fn release(&mut self, id: &str) {
        self.running.remove(id);
    }

    /// Saca una que todavía espera.
    fn remove(&mut self, id: &str) -> Option<T> {
        let at = self.position(id)?;
        self.waiting.remove(at).map(|w| w.item)
    }

    fn is_waiting(&self, id: &str) -> bool {
        self.position(id).is_some()
    }

    fn can_hurry(&self, id: &str) -> bool {
        self.position(id).is_some_and(|at| !self.waiting[at].manual)
    }

    fn ids(&self) -> Vec<String> {
        self.running.keys().cloned().chain(self.waiting.iter().map(|w| w.id.clone())).collect()
    }
}

/// Una transcripción en la cola y quienes esperan sus avisos.
struct Ticket {
    paths: Paths,
    listeners: Mutex<Listeners>,
}

#[derive(Default)]
struct Listeners {
    senders: Vec<UnboundedSender<Update>>,
    /// Lo último, para quien llega a mitad de camino.
    started: bool,
    progress: Option<f32>,
}

impl Ticket {
    fn listeners(&self) -> MutexGuard<'_, Listeners> {
        self.listeners.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn listen(&self) -> UnboundedReceiver<Update> {
        let (tx, rx) = unbounded();
        let mut listeners = self.listeners();
        if listeners.started {
            let _ = tx.unbounded_send(Update::Started);
        }
        if let Some(progress) = listeners.progress {
            let _ = tx.unbounded_send(Update::Progress(progress));
        }
        listeners.senders.push(tx);
        rx
    }

    fn tell(&self, update: Update) {
        let mut listeners = self.listeners();
        match &update {
            Update::Started => listeners.started = true,
            Update::Progress(p) => listeners.progress = Some(*p),
            _ => {}
        }
        listeners.senders.retain(|tx| tx.unbounded_send(update.clone()).is_ok());
    }
}

static QUEUE: LazyLock<Mutex<Queue<Arc<Ticket>>>> = LazyLock::new(|| Mutex::new(Queue::new()));

fn queue() -> MutexGuard<'static, Queue<Arc<Ticket>>> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lanza las que quepan.
fn pump() {
    loop {
        let Some((id, ticket)) = queue().start(MAX_TRANSCRIPTIONS) else {
            return;
        };
        thread::spawn(move || {
            let slot = Slot(id);
            let result = caught(|| run_transcribe(&ticket.paths, &slot.0, &ticket)).map(|()| None);
            // Primero el cupo: quien reaccione al `Done` ya no la ve en la cola.
            drop(slot);
            ticket.tell(Update::Done(result));
        });
    }
}

/// El cupo de una transcripción. Se devuelve al soltarlo, pase lo que pase.
struct Slot(String);

impl Drop for Slot {
    fn drop(&mut self) {
        queue().release(&self.0);
        pump();
    }
}

/// ¿Espera su turno para transcribirse?
pub(super) fn queued(id: &str) -> bool {
    queue().is_waiting(id)
}

/// ¿Espera y todavía se puede pasar adelante?
pub(super) fn can_hurry(id: &str) -> bool {
    queue().can_hurry(id)
}

pub(super) fn hurry(id: &str) {
    queue().hurry(id);
}

/// Las que corren y las que esperan.
pub(super) fn transcriptions() -> Vec<String> {
    queue().ids()
}

/// Los avisos de una que ya está en la cola o corriendo.
pub(super) fn follow(id: &str) -> Option<UnboundedReceiver<Update>> {
    queue().get(id).map(|ticket| ticket.listen())
}

/// Mientras se puede deshacer una eliminación, su transcripción no parte.
pub(super) fn shelve(id: &str, shelved: bool) {
    queue().shelve(id, shelved);
    if !shelved {
        pump();
    }
}

pub(super) fn unqueue(id: &str) {
    let ticket = queue().remove(id);
    if let Some(ticket) = ticket {
        ticket.tell(Update::Dropped);
    }
}

/// ¿Hay un trabajo de Atic en curso según la base? Sirve para no ofrecer
/// «Transcribir» mientras la app vieja ya lo está haciendo.
pub fn busy(status: RecordingStatus) -> bool {
    matches!(status, RecordingStatus::Transcribing | RecordingStatus::Summarizing)
}

// --- Transcribir ----------------------------------------------------------------

/// Transcribe en un hilo: con Groq, con el modelo local (`"parakeet"`,
/// `local_stt.rs`) o en Mac con la voz de macOS (en el equipo). El Whisper
/// local de Atic no está en la pill: `meeting_backend = "local"` va con Groq
/// en Windows y con la voz de macOS en Mac, o la primera grabación fallaría
/// sin remedio.
///
/// Pasa por la cola (a lo más [`MAX_TRANSCRIPTIONS`] a la vez). Esta es la que
/// pide el usuario: va antes que las automáticas.
pub fn transcribe(paths: Paths, id: String) -> UnboundedReceiver<Update> {
    enqueue(paths, id, true)
}

/// La que se lanza sola al grabar o importar: espera su turno.
pub fn transcribe_auto(paths: Paths, id: String) -> UnboundedReceiver<Update> {
    enqueue(paths, id, false)
}

fn enqueue(paths: Paths, id: String, manual: bool) -> UnboundedReceiver<Update> {
    let rx = {
        let mut queue = queue();
        queue.push(&id, manual, || Arc::new(Ticket { paths, listeners: Mutex::default() })).listen()
    };
    pump();
    rx
}

fn groq_key() -> Result<String, Failure> {
    secrets::get_secret(SecretKind::GroqApiKey)
        .map_err(|e| fail(tf("pill.meetings.pipeline.keychainFailed", &[("error", &e)])))?
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .ok_or(Failure::MissingGroqKey)
}

fn run_transcribe(
    paths: &Paths,
    id: &str,
    ticket: &Arc<Ticket>,
) -> Result<(), Failure> {
    let _claim = Claim::take(paths, id)?;
    let cfg = Config::load(&paths.config_path());
    let local = cfg.meeting_backend == "parakeet";
    if local && !crate::local_stt::ready() {
        return Err(fail(t("pill.meetings.pipeline.needModel")));
    }
    let apple = !local && use_apple(&cfg.meeting_backend);
    let key = if apple || local { String::new() } else { groq_key()? };
    let db = paths.db().map_err(|e| fail(tf("pill.meetings.import.dbFailed", &[("error", &e)])))?;
    let rec = db
        .get_recording(id)
        .map_err(|e| fail(e.to_string()))?
        .ok_or_else(|| fail(t("pill.meetings.pipeline.gone")))?;

    let want = cfg.effective_transcribe_tracks();
    let dir = paths.recording_dir(id);
    // Mientras se leen no se comprimen ni cambian de nombre.
    let held = atic_core::housekeeping::hold_tracks();
    let mic = (want != "system" && rec.mic_path.is_some()).then(|| track_path(&dir, "mic")).flatten();
    let system = (want != "mic" && rec.system_path.is_some()).then(|| track_path(&dir, "system")).flatten();
    let mut tracks = Vec::new();
    for (path, speaker) in [(&mic, Speaker::Me), (&system, Speaker::Others)] {
        if let Some(wav) = path.as_deref() {
            tracks.push(TrackInput { wav, speaker });
        }
    }
    if tracks.is_empty() {
        return Err(fail(t("pill.meetings.pipeline.noTracks")));
    }

    // Los nombres que el usuario les puso a los hablantes pasan a la nueva.
    let previous = Transcript::load(&paths.transcript_path(id)).ok().flatten();

    db.update_status(id, RecordingStatus::Transcribing).map_err(|e| fail(e.to_string()))?;
    drop(db);
    ticket.tell(Update::Started);

    let last = AtomicI32::new(-1);
    let progress_ticket = ticket.clone();
    let on_progress = move |p: f32| {
        // Un aviso por punto porcentual: Groq manda muchos más.
        let pct = (p * 100.0) as i32;
        if last.swap(pct, Ordering::Relaxed) != pct {
            progress_ticket.tell(Update::Progress(p.clamp(0.0, 1.0)));
        }
    };
    let language = cfg.whisper_language();
    let result = if local {
        local_transcribe(&tracks, language.as_deref(), on_progress)
    } else if apple {
        apple_transcribe(&tracks, language.as_deref(), on_progress)
    } else {
        atic_transcribe::transcribe_groq_recording(&key, &tracks, language.as_deref(), &cfg.meeting_groq_model, on_progress)
            .map_err(|e| e.to_ui(false))
    };
    // Sin texto no es un error: una grabación en silencio queda transcrita
    // (vacía o con lo que Whisper inventa) y la lista la marca «Sin voz».
    let outcome = match result {
        Ok(mut t) => {
            if let Some(previous) = &previous {
                carry_speaker_names(previous, &mut t);
            }
            let saved = t.save(&paths.transcript_path(id))
                .map_err(|e| fail(tf("pill.meetings.pipeline.saveTranscriptFailed", &[("error", &e)])));
            // Los trozos de Groq se guardan hasta que la completa está en disco.
            if saved.is_ok() {
                atic_transcribe::discard_groq_partials(&tracks);
            }
            saved
        }
        Err(e) => Err(fail(e)),
    };
    // Si falla, la transcripción anterior (y su resumen) siguen ahí.
    let status = if outcome.is_ok() { status_after(Job::Transcribe, true, false) } else { settled_on_disk(paths, id) };
    set_status(paths, id, status);
    drop(held);
    outcome
}

/// Los nombres de hablante de una transcripción anterior, en la nueva: se
/// renombra por pista (`speakers::rename`), así que cada pista con un solo
/// nombre lo conserva. Una pista con nombres mezclados no se toca.
fn carry_speaker_names(previous: &Transcript, next: &mut Transcript) {
    for speaker in [Speaker::Me, Speaker::Others] {
        let mut names = previous.segments.iter().filter(|s| s.speaker == speaker).map(|s| &s.speaker_name);
        let Some(first) = names.next() else {
            continue;
        };
        if first.is_none() || !names.all(|n| n == first) {
            continue;
        }
        for segment in next.segments.iter_mut().filter(|s| s.speaker == speaker) {
            segment.speaker_name = first.clone();
        }
    }
}

/// Lo que el modelo local transcribe de una vez: trozos de 30 s no le piden
/// más memoria de la cuenta en una reunión de una hora.
const LOCAL_CHUNK_SECS: usize = 30;

/// Cada pista con el modelo local, por trozos: sus frases con el tiempo del
/// trozo sumado y el hablante de la pista. Se carga una pista, se transcribe y
/// se suelta antes de la siguiente: son ~230 MB por hora cada una.
fn local_transcribe(tracks: &[TrackInput<'_>], language: Option<&str>, progress: impl Fn(f32)) -> Result<Transcript, String> {
    let rate = crate::local_stt::RATE as usize;
    // El avance es sobre las dos pistas: sus largos salen de los encabezados.
    let lengths = tracks
        .iter()
        .map(|t| atic_transcribe::decode::wav_len_16k(t.wav).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let total: usize = lengths.iter().sum::<usize>().max(1);
    let mut done = 0usize;
    let mut transcript = Transcript { language: language.map(str::to_string), segments: Vec::new() };
    for track in tracks {
        let samples = atic_transcribe::decode::load_wav_mono_16k(track.wav).map_err(|e| e.to_string())?;
        for (ix, chunk) in samples.chunks(rate * LOCAL_CHUNK_SECS).enumerate() {
            let offset = (ix * LOCAL_CHUNK_SECS) as f32;
            let (text, phrases) = crate::local_stt::transcribe_segments(chunk)?;
            let segments = local_segments(track.speaker, offset, chunk.len() as f32 / rate as f32, text, phrases);
            transcript.segments.extend(segments);
            done += chunk.len();
            progress(done as f32 / total as f32);
        }
    }
    transcript.sort();
    Ok(transcript)
}

/// Las frases de un trozo con el tiempo de la reunión. Sin frases (el modelo
/// solo dio el texto), una sola del largo del trozo.
fn local_segments(speaker: Speaker, offset: f32, len: f32, text: String, phrases: Vec<(f32, f32, String)>) -> Vec<atic_core::Segment> {
    let ms = |secs: f32| ((offset + secs.max(0.0)) * 1000.0) as i64;
    let segment = |start: f32, end: f32, text: String| atic_core::Segment { start_ms: ms(start), end_ms: ms(end), speaker, speaker_name: None, text };
    let phrases: Vec<_> = phrases.into_iter().filter(|(_, _, t)| !t.trim().is_empty()).collect();
    if phrases.is_empty() {
        return if text.trim().is_empty() { Vec::new() } else { vec![segment(0.0, len, text.trim().to_string())] };
    }
    phrases.into_iter().map(|(start, end, t)| segment(start, end, t.trim().to_string())).collect()
}

/// ¿Va con la voz de macOS? En Mac, todo lo que no sea Groq, si está el ayudante.
#[cfg(target_os = "macos")]
fn use_apple(backend: &str) -> bool {
    backend != "groq" && crate::platform::apple::installed()
}

#[cfg(not(target_os = "macos"))]
fn use_apple(_: &str) -> bool {
    false
}

/// Cada pista con la voz de macOS: sus frases con el tiempo y el hablante de la
/// pista, ordenadas como las de Groq.
#[cfg(target_os = "macos")]
fn apple_transcribe(tracks: &[TrackInput<'_>], language: Option<&str>, progress: impl Fn(f32)) -> Result<Transcript, String> {
    let count = tracks.len().max(1) as f32;
    let mut phrases = Vec::new();
    for (ix, track) in tracks.iter().enumerate() {
        let done = crate::platform::apple::transcribe(track.wav, language, true)?;
        phrases.push((track.speaker, done.phrases));
        progress((ix + 1) as f32 / count);
    }
    Ok(merge_tracks(language, phrases))
}

#[cfg(not(target_os = "macos"))]
fn apple_transcribe(_: &[TrackInput<'_>], _: Option<&str>, _: impl Fn(f32)) -> Result<Transcript, String> {
    Err(t("pill.meetings.pipeline.macOnly").into())
}

#[cfg(target_os = "macos")]
fn merge_tracks(language: Option<&str>, tracks: Vec<(Speaker, Vec<crate::platform::apple::Phrase>)>) -> Transcript {
    let mut transcript = Transcript { language: language.map(str::to_string), segments: Vec::new() };
    for (speaker, phrases) in tracks {
        transcript.segments.extend(phrases.into_iter().map(|p| atic_core::Segment {
            start_ms: p.start_ms,
            end_ms: p.end_ms,
            speaker,
            speaker_name: None,
            text: p.text,
        }));
    }
    transcript.sort();
    transcript
}

fn set_status(paths: &Paths, id: &str, status: RecordingStatus) {
    if let Err(error) = paths.db().and_then(|db| Ok(db.update_status(id, status)?)) {
        eprintln!("reuniones: no se pudo guardar el estado de {id}: {error}");
    }
}

// --- Resumir --------------------------------------------------------------------

pub fn template_label(template: SummaryTemplate) -> &'static str {
    match template {
        SummaryTemplate::SummaryKeyPoints => t("pill.meetings.tplKeyPoints"),
        SummaryTemplate::ExecutiveMinutes => t("pill.meetings.tplMinutes"),
        SummaryTemplate::ActionItems => t("pill.meetings.tplTasks"),
        SummaryTemplate::FollowupEmail => t("pill.meetings.tplFollowup"),
    }
}

/// Lo que se le pasa al modelo: sin lo que Whisper inventa sobre el silencio
/// («gracias gracias gracias», «[música]»), que en un resumen se lee como
/// algo que alguien dijo, y en orden.
pub fn prepare_transcript(transcript: &Transcript) -> Transcript {
    let mut out = Transcript {
        language: transcript.language.clone(),
        segments: transcript
            .segments
            .iter()
            .filter(|s| !text::is_junk(&s.text))
            .cloned()
            .map(|mut s| {
                s.text = s.text.trim().to_string();
                s
            })
            .collect(),
    };
    out.sort();
    out
}

/// ¿Se puede resumir sin configurar nada más? Sin la llave del proveedor, la
/// ventana ofrece «Copiar para Claude» en vez de un «Resumir» que fallaría.
/// Si el llavero no responde se dice que sí: el error se verá al resumir.
pub fn summary_ready(paths: &Paths) -> bool {
    let cfg = Config::load(&paths.config_path());
    let needs_key = summarize::find_provider(&cfg.summary_backend).is_none_or(|p| p.needs_api_key);
    let Some(kind) = SecretKind::for_summary_provider(&cfg.summary_backend).filter(|_| needs_key) else {
        return true;
    };
    // Lo que ya está leído: se llama desde la ventana y el llavero puede tardar.
    // Sin leer todavía, se dice que sí (el error, si lo hay, sale al resumir).
    secrets::peek_secret(kind).map_or(true, |key| key.is_some_and(|k| !k.trim().is_empty()))
}

fn summarizer_config(cfg: &Config) -> Result<SummarizerConfig, Failure> {
    // Fallo del llavero ≠ no hay llave: tragarlo pediría una llave que sí está.
    let api_key = match SecretKind::for_summary_provider(&cfg.summary_backend) {
        Some(kind) => secrets::get_secret(kind)
            .map_err(|e| fail(tf("pill.meetings.pipeline.keychainFailed", &[("error", &e)])))?,
        None => None,
    };
    Ok(SummarizerConfig {
        backend: cfg.summary_backend.clone(),
        api_key,
        model: cfg.summary_model.clone(),
        base_url: cfg.summary_base_url.clone(),
        english: cfg.resolved_ui_language() == "en",
        instructions: None,
    })
}

/// Si el modelo guardado ya no existe en el proveedor, usa uno que sí (como
/// `heal_summarizer_model` de Atic, pero sin reescribir su configuración).
fn heal_model(cfg: &mut SummarizerConfig) {
    let Some(info) = summarize::find_provider(&cfg.backend) else {
        return;
    };
    let base = if cfg.base_url.trim().is_empty() { info.default_base_url } else { cfg.base_url.as_str() };
    if let Ok(models) = summarize::list_remote_models(info.kind, info.id, base, cfg.api_key.as_deref()) {
        if !models.is_empty() && !cfg.model.trim().is_empty() {
            cfg.model = summarize::pick_available_model(&cfg.model, &models, info.default_model);
        }
    }
}

/// Los modelos que ofrece el menú de Resumir: los sugeridos del proveedor de
/// Ajustes, con el elegido ahí si no está entre ellos. Devuelve también el de
/// Ajustes y el proveedor (para decir qué tal es cada uno).
pub fn summary_models(paths: &Paths) -> (Vec<String>, String, String) {
    let cfg = Config::load(&paths.config_path());
    let info = summarize::find_provider(&cfg.summary_backend);
    let configured = if cfg.summary_model.trim().is_empty() {
        info.map(|i| i.default_model.to_string()).unwrap_or_default()
    } else {
        cfg.summary_model.clone()
    };
    let mut models: Vec<String> = info.map(|i| i.suggested_models.iter().map(|m| m.to_string()).collect()).unwrap_or_default();
    if !configured.is_empty() && !models.contains(&configured) {
        models.insert(0, configured.clone());
    }
    (models, configured, cfg.summary_backend)
}

/// Qué resumen pedir: una plantilla de Atic o un prompt propio (nombre y
/// texto), y el modelo si se eligió otro que el de Ajustes.
#[derive(Clone, Default)]
pub struct SummaryRequest {
    pub template: Option<SummaryTemplate>,
    pub custom: Option<(String, String)>,
    pub model: Option<String>,
}

impl From<SummaryTemplate> for SummaryRequest {
    fn from(template: SummaryTemplate) -> Self {
        Self { template: Some(template), ..Self::default() }
    }
}

pub fn summarize(paths: Paths, id: String, request: impl Into<SummaryRequest>) -> UnboundedReceiver<Update> {
    let (tx, rx) = unbounded();
    let request = request.into();
    thread::spawn(move || {
        let result = caught(|| run_summarize(&paths, &id, &request, &tx)).map(Some);
        let _ = tx.unbounded_send(Update::Done(result));
    });
    rx
}

fn run_summarize(
    paths: &Paths,
    id: &str,
    request: &SummaryRequest,
    tx: &UnboundedSender<Update>,
) -> Result<Summary, Failure> {
    let _claim = Claim::take(paths, id)?;
    let cfg = Config::load(&paths.config_path());
    let mut summarizer_cfg = summarizer_config(&cfg)?;
    let template = request.template.unwrap_or(SummaryTemplate::SummaryKeyPoints);
    if let Some(model) = request.model.as_ref().filter(|m| !m.trim().is_empty()) {
        summarizer_cfg.model = model.clone();
    }
    summarizer_cfg.instructions = request.custom.as_ref().map(|(_, text)| text.clone());
    let english = summarizer_cfg.english;
    // Validar antes de marcar el estado: sin llave no hay nada que esperar.
    summarize::build_summarizer(&summarizer_cfg).map_err(|e| fail(e.to_ui(english)))?;
    let db = paths.db().map_err(|e| fail(tf("pill.meetings.import.dbFailed", &[("error", &e)])))?;
    let rec = db
        .get_recording(id)
        .map_err(|e| fail(e.to_string()))?
        .ok_or_else(|| fail(t("pill.meetings.pipeline.gone")))?;
    let transcript = Transcript::load(&paths.transcript_path(id))
        .map_err(|e| fail(tf("pill.meetings.transcriptFailed", &[("error", &e)])))?
        .ok_or_else(|| fail(t("pill.meetings.pipeline.noTranscript")))?;
    let transcript = prepare_transcript(&transcript);
    if transcript.segments.is_empty() {
        return Err(fail(t("pill.meetings.pipeline.nothingToSummarize")));
    }
    let summary_path = paths.summary_path(id);
    let had_summary = summary_path.exists();

    db.update_status(id, RecordingStatus::Summarizing).map_err(|e| fail(e.to_string()))?;
    drop(db);
    let _ = tx.unbounded_send(Update::Started);

    let result = (|| {
        heal_model(&mut summarizer_cfg);
        let summarizer = summarize::build_summarizer(&summarizer_cfg)?;
        let mut on_delta = |delta: &str| {
            let _ = tx.unbounded_send(Update::Delta(delta.to_string()));
        };
        let mut on_progress = |p: &summarize::SummarizeProgress| {
            let kind = match p.stage {
                "wait" => StageKind::Wait,
                "reduce" => StageKind::Reduce,
                _ => StageKind::Map,
            };
            let _ = tx.unbounded_send(Update::Stage(Stage {
                kind,
                part: p.part,
                of: p.of,
                wait_secs: p.wait_secs,
            }));
        };
        summarizer.summarize_with_progress(&transcript, template, &rec.title, &mut on_delta, &mut on_progress)
    })();
    // Con un prompt propio, el resumen lleva su nombre (no el de la plantilla).
    let result = result.map(|mut summary| {
        if let Some((name, _)) = &request.custom {
            summary.title = format!("{name} — {}", rec.title);
        }
        summary
    });
    let outcome = match result {
        Ok(summary) => summary
            .save(&summary_path)
            .map(|()| summary)
            .map_err(|e| fail(tf("pill.meetings.pipeline.saveSummaryFailed", &[("error", &e)]))),
        Err(e) => Err(fail(e.to_ui(english))),
    };
    set_status(paths, id, status_after(Job::Summarize, outcome.is_ok(), had_summary));
    if let Ok(summary) = &outcome {
        // Sus próximos pasos llegan al tiro a las tareas de Textos.
        let added = crate::tasks::import_summary(id, &rec.title, summary);
        if added > 0 {
            println!("reuniones: {added} tareas del resumen de «{}» a Textos", rec.title);
        }
        auto_title(paths, id, summary);
        // Las automatizaciones (cuando termine el resumen…) lo reciben con el título que quedó.
        let title = if is_factory_title(&rec.title) { title_from_summary(summary).unwrap_or_else(|| rec.title.clone()) } else { rec.title.clone() };
        crate::events::emit("meeting.summarized", serde_json::json!({ "id": id, "title": title, "summary": summary.body }));
    }
    outcome
}

/// Si la reunión sigue con el título de fábrica, le pone uno sacado del
/// resumen. Se relee la base justo antes: un nombre que el usuario puso
/// mientras se resumía no se pisa.
fn auto_title(paths: &Paths, id: &str, summary: &Summary) {
    let Some(title) = title_from_summary(summary) else {
        return;
    };
    let result = paths.db().and_then(|db| {
        if let Some(rec) = db.get_recording(id)? {
            if is_factory_title(&rec.title) {
                db.update_title(id, &title)?;
            }
        }
        Ok(())
    });
    if let Err(error) = result {
        eprintln!("reuniones: no se pudo poner el título de {id}: {error}");
    }
}

/// «Grabación 2026-10-04 18:42»: el que ponen `recorder::local_title` y
/// `Recording::new`. Cualquier otro lo eligió alguien.
pub fn is_factory_title(title: &str) -> bool {
    title
        .strip_prefix("Grabación ")
        .or_else(|| title.strip_prefix("Recording "))
        .is_some_and(|rest| chrono::NaiveDateTime::parse_from_str(rest, "%Y-%m-%d %H:%M").is_ok())
}

const TITLE_MAX: usize = 60;

/// Un título corto para la reunión, sin otra llamada al modelo. El `title`
/// que arma `atic-summarize` es «plantilla — título actual» (no dice nada),
/// así que sale del asunto del correo de seguimiento o, si no, de la primera
/// frase de la sección Resumen.
pub fn title_from_summary(summary: &Summary) -> Option<String> {
    if let Some(subject) = summary.subject.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let subject = ["Seguimiento:", "Follow-up:", "Follow up:", "Resumen:", "Re:"]
            .iter()
            .find_map(|p| strip_prefix_ci(subject, p))
            .unwrap_or(subject);
        return shorten(subject);
    }
    let sections = super::summary::parse(&summary.body, t("page.summary.title"));
    let section = sections
        .iter()
        .find(|s| s.kind == super::summary::Kind::Summary && !s.blocks.is_empty())
        .or_else(|| sections.iter().find(|s| !s.blocks.is_empty()))?;
    let text = match section.blocks.first()? {
        super::summary::Block::Paragraph(text) => text.as_str(),
        super::summary::Block::List { items, .. } => items.first()?.text.as_str(),
    };
    shorten(first_sentence(text))
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| text[prefix.len()..].trim_start())
}

fn first_sentence(text: &str) -> &str {
    let text = text.trim();
    let mut prev_lower = false;
    for (ix, c) in text.char_indices() {
        // Fin de frase tras una minúscula y antes de un espacio: así «v2.1»
        // no corta, ni una abreviatura como «Sr.» o «Ing.».
        if matches!(c, '.' | '!' | '?' | ';' | ':')
            && prev_lower
            && text[ix + c.len_utf8()..].starts_with(char::is_whitespace)
        {
            let word = text[..ix].rsplit(char::is_whitespace).next().unwrap_or("");
            let abbreviation = c == '.'
                && word.chars().count() <= 3
                && word.chars().next().is_some_and(char::is_uppercase);
            if !abbreviation {
                return &text[..ix];
            }
        }
        prev_lower = c.is_lowercase() || c.is_numeric() || c == ')';
    }
    text
}

/// «reunión», «sesión»…: lo que el resumen dice de sí mismo al empezar.
const MEETING: [&str; 7] = ["reunión", "sesión", "llamada", "junta", "meeting", "call", "session"];

/// Los verbos con que el modelo abre («se revisó…», «trató sobre…»).
const VERBS: [&str; 24] = [
    "revisó", "revisaron", "discutió", "discutieron", "trató", "trataron", "habló", "hablaron",
    "abordó", "abordaron", "analizó", "analizaron", "presentó", "presentaron", "centró", "planificó",
    "planificaron", "conversó", "conversaron", "discussed", "reviewed", "covered", "focused", "addressed",
];

/// Palabras que no cierran bien un título cortado.
const DANGLING: [&str; 22] = [
    "y", "e", "o", "de", "del", "la", "el", "los", "las", "en", "con", "a", "al", "para", "por",
    "que", "un", "una", "su", "and", "the", "of",
];

/// Quita la entrada que no dice de qué fue la reunión: «En la sesión se
/// revisó el presupuesto» → «el presupuesto». Si no la reconoce entera, no
/// toca nada (así «La reunión anual de ventas» queda igual).
fn strip_lead_in<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    let w = |i: usize| -> String {
        words.get(i).map(|w| w.trim_end_matches(',').to_lowercase()).unwrap_or_default()
    };
    let is = |i: usize, list: &[&str]| list.contains(&w(i).as_str());
    let mut i = 0;
    let mut context = false;
    if is(0, &["en", "durante", "in", "during"]) && is(1, &["la", "esta", "esa", "the", "this"]) && is(2, &MEETING) {
        i = 3;
        context = true;
    } else if is(0, &["la", "esta", "the"]) && is(1, &MEETING) || is(0, &["the"]) && is(1, &["team"]) {
        i = 2;
    } else if is(0, &["we"]) {
        i = 1;
    }
    let mut verb = false;
    if w(i) == "se" && is(i + 1, &VERBS) {
        i += 2;
        verb = true;
    } else if is(i, &VERBS) {
        i += 1;
        verb = true;
    }
    if verb && is(i, &["de", "sobre", "en", "on"]) {
        i += 1;
    }
    // «En la reunión, Ana presentó…»: sin verbo, solo se va el «en la reunión».
    let keep = if verb { i } else if context { 3 } else { 0 };
    if keep >= words.len() { words } else { &words[keep..] }
}

fn shorten(text: &str) -> Option<String> {
    let all: Vec<&str> = text.split_whitespace().collect();
    let mut text = strip_lead_in(&all).join(" ");
    // Larga y con una coma a tiempo: el título es la primera cláusula.
    if text.chars().count() > TITLE_MAX {
        let cut = text
            .char_indices()
            .enumerate()
            .filter(|&(n, (_, c))| c == ',' && (15..=TITLE_MAX).contains(&n))
            .map(|(_, (ix, _))| ix)
            .last();
        if let Some(ix) = cut {
            text.truncate(ix);
        }
    }
    let mut words: Vec<&str> = Vec::new();
    let mut len = 0;
    for word in text.split(' ') {
        let add = word.chars().count() + usize::from(!words.is_empty());
        if len + add > TITLE_MAX {
            // Cortado: que no termine en «de», «y»…
            while words.last().is_some_and(|w| DANGLING.contains(&w.to_lowercase().as_str())) {
                words.pop();
            }
            break;
        }
        len += add;
        words.push(word);
    }
    let title = words.join(" ");
    let title = title.trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '…' | '-' | '—'));
    let mut chars = title.chars();
    let first = chars.next()?;
    let title: String = first.to_uppercase().chain(chars).collect();
    (title.chars().count() >= 3).then_some(title)
}

/// ¿La transcripción no tiene a nadie hablando? Vacía o solo lo que Whisper
/// inventa sobre el silencio.
pub fn is_silent(transcript: &Transcript) -> bool {
    transcript.segments.iter().all(|s| text::is_junk(&s.text))
}

/// El resumen editado a mano: queda como `manual` (así lo dice la línea de
/// abajo) y la reunión, con resumen.
pub fn edited_summary(previous: Option<&Summary>, body: &str, template: SummaryTemplate, title: &str) -> Summary {
    Summary {
        template: previous.map_or_else(|| template.as_str().to_string(), |s| s.template.clone()),
        title: previous.map_or_else(|| format!("Resumen · {title}"), |s| s.title.clone()),
        body: body.trim_end().to_string(),
        subject: previous.and_then(|s| s.subject.clone()),
        backend: "manual".into(),
        created_at: chrono::Utc::now(),
    }
}

pub fn save_summary(paths: &Paths, id: &str, summary: &Summary) -> Result<(), String> {
    let db = paths.db().map_err(|e| e.to_string())?;
    db.get_recording(id)
        .map_err(|e| e.to_string())?
        .ok_or(t("pill.meetings.pipeline.gone"))?;
    summary.save(&paths.summary_path(id)).map_err(|e| e.to_string())?;
    db.update_status(id, RecordingStatus::Summarized).map_err(|e| e.to_string())
}

// --- Renombrar y borrar ---------------------------------------------------------

/// El título limpio, o `None` si no queda nada.
pub fn clean_title(raw: &str) -> Option<String> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = title.chars().take(200).collect();
    (!title.is_empty()).then_some(title)
}

pub fn rename(paths: &Paths, id: &str, title: &str) -> Result<(), String> {
    paths.db().map_err(|e| e.to_string())?.update_title(id, title).map_err(|e| e.to_string())
}

/// Borra la fila y la carpeta. La ruta sale de una grabación que existe en la
/// base, nunca del id a secas (como `delete_recording` de Atic).
pub fn delete(paths: &Paths, id: &str) -> Result<(), String> {
    let db = paths.db().map_err(|e| e.to_string())?;
    let rec = db
        .get_recording(id)
        .map_err(|e| e.to_string())?
        .ok_or(t("pill.meetings.pipeline.gone"))?;
    let dir = paths.recording_dir(&rec.id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| tf("pill.meetings.pipeline.deleteFolderFailed", &[("error", &e)]))?;
    }
    db.delete_recording(&rec.id).map_err(|e| e.to_string())?;
    // Si esperaba su turno para transcribirse, ya no lo espera.
    unqueue(&rec.id);
    Ok(())
}

// --- Correo ---------------------------------------------------------------------

/// Los destinatarios escritos en un campo: separados por coma, punto y coma o
/// espacios. Devuelve el primero que no parece una dirección.
pub fn parse_recipients(raw: &str) -> Result<Vec<String>, String> {
    let list: Vec<String> = raw
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|a| a.trim().trim_start_matches('<').trim_end_matches('>').to_string())
        .filter(|a| !a.is_empty())
        .collect();
    if list.is_empty() {
        return Err(t("pill.meetings.pipeline.needRecipient").into());
    }
    if let Some(bad) = list.iter().find(|a| !looks_like_address(a)) {
        return Err(tf("pill.meetings.pipeline.badAddress", &[("address", &bad)]));
    }
    Ok(list)
}

fn looks_like_address(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
}

pub enum MailOutcome {
    /// Se mandó por SMTP; el texto es para el aviso.
    Sent(String),
    /// Hay que abrir esta URL `mailto:` (el borrador en el cliente de correo).
    Draft(String),
}

/// Manda por SMTP si Atic lo tiene configurado; si no, arma el `mailto:`.
/// Bloquea (SMTP): se llama desde un hilo.
pub fn send_mail(paths: &Paths, mail: &OutgoingMail) -> Result<MailOutcome, String> {
    let cfg = Config::load(&paths.config_path());
    send_mail_with(&cfg, mail)
}

fn send_mail_with(cfg: &Config, mail: &OutgoingMail) -> Result<MailOutcome, String> {
    let smtp = if cfg.mail_backend == "smtp" {
        let password = secrets::get_secret(SecretKind::SmtpPassword)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        Some(SmtpConfig {
            host: cfg.smtp_host.clone(),
            port: cfg.smtp_port,
            username: cfg.smtp_username.clone(),
            password,
            from: if cfg.smtp_from.is_empty() { cfg.smtp_username.clone() } else { cfg.smtp_from.clone() },
            use_starttls: cfg.smtp_use_tls,
        })
    } else {
        None
    };
    let backend = mailer::build_mailer(&cfg.mail_backend, smtp).map_err(|e| e.to_ui(false))?;
    let message = backend.send(mail).map_err(|e| e.to_ui(false))?;
    Ok(if backend.name() == "mailto" {
        MailOutcome::Draft(message)
    } else {
        MailOutcome::Sent(tf("pill.meetings.pipeline.sentTo", &[("to", &mail.to.join(", "))]))
    })
}

pub fn mail_subject(summary: Option<&Summary>, title: &str) -> String {
    summary
        .and_then(|s| s.subject.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| tf("pill.meetings.pipeline.followupSubject", &[("title", &title)]))
}

#[cfg(test)]
mod tests {

    #[test]
    fn el_modelo_local_suma_el_tiempo_del_trozo() {
        let phrases = vec![(0.5, 2.0, " Hola ".to_string()), (2.0, 2.5, "  ".to_string()), (3.0, 4.0, "chao".to_string())];
        let got = super::local_segments(Speaker::Others, 30.0, 30.0, "Hola chao".into(), phrases);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].start_ms, got[0].end_ms, got[0].text.as_str()), (30_500, 32_000, "Hola"));
        assert_eq!(got[1].speaker, Speaker::Others);
        // Sin frases: una del largo del trozo; sin texto, nada.
        let only = super::local_segments(Speaker::Me, 0.0, 12.0, "todo".into(), Vec::new());
        assert_eq!((only[0].start_ms, only[0].end_ms), (0, 12_000));
        assert!(super::local_segments(Speaker::Me, 0.0, 12.0, " ".into(), Vec::new()).is_empty());
    }
    use super::*;
    use atic_core::Segment;

    #[cfg(target_os = "macos")]
    #[test]
    fn las_pistas_de_la_voz_de_macos_quedan_intercaladas() {
        use crate::platform::apple::Phrase;
        let phrase = |start_ms, text: &str| Phrase { start_ms, end_ms: start_ms + 900, text: text.into() };
        let t = merge_tracks(
            Some("es"),
            vec![
                (Speaker::Me, vec![phrase(0, "Hola."), phrase(5000, "¿Me escuchan?")]),
                (Speaker::Others, vec![phrase(2500, "Sí, hola.")]),
            ],
        );
        let order: Vec<(&str, Speaker)> = t.segments.iter().map(|s| (s.text.as_str(), s.speaker)).collect();
        assert_eq!(order, vec![("Hola.", Speaker::Me), ("Sí, hola.", Speaker::Others), ("¿Me escuchan?", Speaker::Me)]);
        assert_eq!(t.language.as_deref(), Some("es"));
    }

    /// Una cola con un número como lo que acompaña a cada una.
    fn cola(entradas: &[(&str, bool)]) -> Queue<usize> {
        let mut queue = Queue::new();
        for (n, (id, manual)) in entradas.iter().enumerate() {
            queue.push(id, *manual, || n);
        }
        queue
    }

    fn partir(queue: &mut Queue<usize>, cap: usize) -> Vec<String> {
        std::iter::from_fn(|| queue.start(cap).map(|(id, _)| id)).collect()
    }

    #[test]
    fn la_cola_respeta_el_tope_y_el_orden_de_llegada() {
        let mut queue = cola(&[("a", false), ("b", false), ("c", false), ("d", false)]);
        assert_eq!(partir(&mut queue, 2), ["a", "b"]);
        assert!(queue.is_waiting("c") && !queue.is_waiting("a"));
        queue.release("a");
        assert_eq!(partir(&mut queue, 2), ["c"]);
    }

    #[test]
    fn lo_pedido_a_mano_va_primero() {
        let mut queue = cola(&[("a", false), ("b", false), ("m1", true), ("m2", true)]);
        assert_eq!(partir(&mut queue, 10), ["m1", "m2", "a", "b"]);
        // Una automática que se pide a mano pasa adelante, sin duplicarse.
        let mut queue = cola(&[("a", false), ("b", false), ("c", false)]);
        assert!(queue.can_hurry("c"));
        assert_eq!(queue.push("c", true, || 99), 2);
        assert!(!queue.can_hurry("c"));
        assert_eq!(partir(&mut queue, 10), ["c", "a", "b"]);
        // Pedir de nuevo una que corre no la vuelve a encolar.
        assert_eq!(queue.push("c", true, || 99), 2);
        assert!(!queue.is_waiting("c"));
    }

    #[test]
    fn borrar_saca_de_la_cola_y_un_fallo_libera_el_cupo() {
        let mut queue = cola(&[("a", false), ("b", false), ("c", false)]);
        assert_eq!(partir(&mut queue, 1), ["a"]);
        assert_eq!(queue.remove("b"), Some(1));
        // La que corre no se saca así.
        assert_eq!(queue.remove("a"), None);
        queue.release("a");
        assert_eq!(partir(&mut queue, 1), ["c"]);
        assert!(queue.ids() == ["c"]);
    }

    #[test]
    fn una_apartada_espera_sin_tapar_a_las_demas() {
        let mut queue = cola(&[("a", false), ("b", false)]);
        queue.shelve("a", true);
        assert_eq!(partir(&mut queue, 1), ["b"]);
        queue.release("b");
        assert!(partir(&mut queue, 1).is_empty());
        queue.shelve("a", false);
        assert_eq!(partir(&mut queue, 1), ["a"]);
    }

    #[test]
    fn estados_al_terminar() {
        use RecordingStatus::*;
        assert_eq!(status_after(Job::Transcribe, true, false), Transcribed);
        assert_eq!(status_after(Job::Transcribe, false, true), Error);
        assert_eq!(status_after(Job::Summarize, true, false), Summarized);
        assert_eq!(status_after(Job::Summarize, false, false), Transcribed);
        // Regenerar y fallar no esconde el resumen anterior.
        assert_eq!(status_after(Job::Summarize, false, true), Summarized);
        assert!(busy(Transcribing) && busy(Summarizing) && !busy(Error));
        // Lo que queda según el disco (un fallo al volver a transcribir, un pánico).
        assert_eq!(settled(true, true), Summarized);
        assert_eq!(settled(true, false), Transcribed);
        assert_eq!(settled(false, false), Error);
    }

    #[test]
    fn volver_a_transcribir_conserva_los_nombres() {
        let named = |speaker, name: Option<&str>| Segment { start_ms: 0, end_ms: 1000, speaker, speaker_name: name.map(Into::into), text: "x".into() };
        let previous = Transcript {
            language: None,
            segments: vec![
                named(Speaker::Others, Some("Ana")),
                named(Speaker::Others, Some("Ana")),
                named(Speaker::Me, Some("Carlos")),
                named(Speaker::Me, None),
            ],
        };
        let mut next = Transcript { language: None, segments: vec![named(Speaker::Others, None), named(Speaker::Me, None)] };
        carry_speaker_names(&previous, &mut next);
        assert_eq!(next.segments[0].speaker_name.as_deref(), Some("Ana"));
        // «Yo» tenía nombres mezclados: no se adivina.
        assert_eq!(next.segments[1].speaker_name, None);
    }

    fn seg(start_ms: i64, text: &str) -> Segment {
        Segment { start_ms, end_ms: start_ms + 1000, speaker: Speaker::Others, speaker_name: None, text: text.into() }
    }

    #[test]
    fn el_texto_para_resumir_va_sin_basura_y_en_orden() {
        let t = Transcript {
            language: Some("es".into()),
            segments: vec![
                seg(5_000, "  Cerramos el acta.  "),
                seg(0, "Partamos."),
                seg(2_000, "..."),
                seg(3_000, "gracias gracias gracias gracias gracias gracias"),
                seg(4_000, "[Music]"),
            ],
        };
        let out = prepare_transcript(&t);
        let texts: Vec<_> = out.segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, ["Partamos.", "Cerramos el acta."]);
        assert_eq!(out.language.as_deref(), Some("es"));
    }

    #[test]
    fn destinatarios() {
        assert_eq!(
            parse_recipients("ana@x.cl, <bo@y.com>;  cy@z.org\n").unwrap(),
            ["ana@x.cl", "bo@y.com", "cy@z.org"]
        );
        assert!(parse_recipients("  ,; ").unwrap_err().contains("al menos"));
        assert!(parse_recipients("ana@x.cl, bo").unwrap_err().contains("«bo»"));
        for bad in ["@x.cl", "a@x", "a@.cl", "a@x.", "a@@x.cl", "a@x..cl"] {
            assert!(parse_recipients(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn el_correo_sin_smtp_arma_el_mailto_sin_abrirlo() {
        let cfg = Config::default();
        assert_eq!(cfg.mail_backend, "mailto");
        let mail = OutgoingMail {
            to: vec!["ana@x.cl".into(), "bo@y.com".into()],
            subject: "Seguimiento: Q4".into(),
            body: "## Resumen\nTodo bien & listo".into(),
        };
        match send_mail_with(&cfg, &mail).unwrap() {
            MailOutcome::Draft(url) => {
                assert!(url.starts_with("mailto:ana@x.cl,bo@y.com?subject=Seguimiento"));
                assert!(url.contains("%26"));
            }
            MailOutcome::Sent(_) => panic!("sin SMTP no se manda nada"),
        }
    }

    #[test]
    fn asunto_y_titulo() {
        assert_eq!(mail_subject(None, "Q4"), "Seguimiento: Q4");
        assert_eq!(clean_title("  Plan \n  Q4 "), Some("Plan Q4".into()));
        assert_eq!(clean_title(" \t "), None);
        let s = edited_summary(None, "Hola\n\n", SummaryTemplate::ActionItems, "Q4");
        assert_eq!((s.backend.as_str(), s.template.as_str(), s.body.as_str()), ("manual", "action_items", "Hola"));
    }

    /// De punta a punta contra Groq y el proveedor de resumen, sobre una
    /// carpeta de prueba: `MEETINGS_DATA_DIR=<carpeta> MEETINGS_E2E_ID=<id>
    /// cargo test e2e -- --ignored --nocapture`. Nunca con los datos reales.
    #[test]
    #[ignore]
    fn e2e_transcribir_y_resumir() {
        assert!(std::env::var_os("MEETINGS_DATA_DIR").is_some(), "solo con una carpeta de prueba");
        let id = std::env::var("MEETINGS_E2E_ID").unwrap();
        let paths = super::super::data::Source::open().unwrap().paths().unwrap().clone();
        let run = |rx: UnboundedReceiver<Update>| {
            let (mut progress, mut deltas) = (0, 0);
            for update in futures::executor::block_on_stream(rx) {
                match update {
                    Update::Started => println!("empezó"),
                    Update::Progress(_) => progress += 1,
                    Update::Stage(s) => println!("etapa: {}", s.label()),
                    Update::Delta(_) => deltas += 1,
                    Update::Dropped => panic!("salió de la cola"),
                    Update::Done(r) => {
                        println!("avances: {progress}, trozos: {deltas}");
                        return r;
                    }
                }
            }
            panic!("el canal se cerró sin Done");
        };
        // `MEETINGS_E2E_ONLY_SUMMARY=1`: no gastar Groq otra vez.
        if std::env::var_os("MEETINGS_E2E_ONLY_SUMMARY").is_none() {
            run(transcribe(paths.clone(), id.clone())).expect("transcribir");
        }
        let t = Transcript::load(&paths.transcript_path(&id)).unwrap().unwrap();
        println!("{}", t.to_plain_text());
        let db = paths.db().unwrap();
        assert_eq!(db.get_recording(&id).unwrap().unwrap().status, RecordingStatus::Transcribed);
        let summary = run(summarize(paths.clone(), id.clone(), SummaryTemplate::ExecutiveMinutes))
            .expect("resumir")
            .unwrap();
        println!("--- {} ({})
{}", summary.title, summary.backend, summary.body);
        assert_eq!(db.get_recording(&id).unwrap().unwrap().status, RecordingStatus::Summarized);
        assert!(paths.summary_path(&id).exists());
    }

    fn summary(body: &str, subject: Option<&str>) -> Summary {
        Summary {
            template: "summary_key_points".into(),
            title: "Puntos clave — Grabación 2026-10-04 18:42".into(),
            body: body.into(),
            subject: subject.map(Into::into),
            backend: "groq".into(),
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn titulo_de_fabrica() {
        assert!(is_factory_title("Grabación 2026-10-04 18:42"));
        assert!(!is_factory_title("Grabación 2026-10-04 18:42 con Ana"));
        assert!(!is_factory_title("Grabación del lunes"));
        assert!(!is_factory_title("Plan Q4"));
        assert!(!is_factory_title("grabación 2026-10-04 18:42"));
    }

    #[test]
    fn titulo_desde_el_resumen() {
        let s = summary("## Resumen\nSe revisó el presupuesto del trimestre. Luego se habló de contratar.\n\n## Tareas\n- Ana: enviar acta", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("El presupuesto del trimestre"));
        // Sin sección Resumen: la primera que tenga algo, aunque sea lista.
        let s = summary("## Tareas\n- **Cerrar** el contrato con Kora.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("Cerrar el contrato con Kora"));
        // El correo de seguimiento trae su asunto.
        let s = summary("Hola equipo,", Some("Seguimiento: lanzamiento de la app"));
        assert_eq!(title_from_summary(&s).as_deref(), Some("Lanzamiento de la app"));
        assert_eq!(title_from_summary(&summary("  \n", None)), None);
        // «Sr. Pérez» y «v2.1» no son fin de frase.
        let s = summary("Reunión con el Sr. Pérez sobre la v2.1 del portal. Otra cosa.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("Reunión con el Sr. Pérez sobre la v2.1 del portal"));
        // Lo que escribió Groq de verdad (gpt-oss-120b, puntos clave).
        let s = summary("## Resumen\nEn la sesión se revisó el reproductor de la ventana nueva, destacando que permite saltar a cualquier punto.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("El reproductor de la ventana nueva"));
        let s = summary("La reunión se centró en el cierre del trimestre.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("El cierre del trimestre"));
        let s = summary("En la reunión, Ana presentó el plan de ventas.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("Ana presentó el plan de ventas"));
        let s = summary("La reunión anual de ventas terminó temprano.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("La reunión anual de ventas terminó temprano"));
        let s = summary("Se planificó el trabajo del cuarto trimestre, identificando que los clientes piden resúmenes.", None);
        assert_eq!(title_from_summary(&s).as_deref(), Some("El trabajo del cuarto trimestre"));
    }

    #[test]
    fn titulo_largo_se_corta_en_palabra() {
        let s = summary(
            "## Resumen\nEl equipo de operaciones revisó el estado de los contratos de mantención de las plantas del norte y acordó plazos",
            None,
        );
        let title = title_from_summary(&s).unwrap();
        assert!(title.chars().count() <= TITLE_MAX, "{title}");
        assert_eq!(title, "El equipo de operaciones revisó el estado de los contratos");
    }

    #[test]
    fn silencio() {
        let t = |texts: &[&str]| Transcript {
            language: None,
            segments: texts.iter().enumerate().map(|(i, x)| seg(i as i64 * 1000, x)).collect(),
        };
        assert!(is_silent(&t(&[])));
        assert!(is_silent(&t(&["...", " [BLANK_AUDIO] ", "gracias gracias gracias gracias gracias gracias"])));
        assert!(!is_silent(&t(&["...", "Partamos con el acta."])));
    }

    #[test]
    fn etapas() {
        let st = Stage { kind: StageKind::Map, part: 2, of: 3, wait_secs: 0 };
        assert_eq!(st.label(), "Leyendo la parte 2 de 3…");
        let st = Stage { kind: StageKind::Wait, part: 2, of: 3, wait_secs: 7 };
        assert!(st.label().contains("7 s"));
    }
}
