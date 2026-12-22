//! Grabar, como `start_capture`/`stop_capture` de
//! `src-tauri/src/state.rs`: la misma configuración de Atic
//! (`config.json`: pistas, micrófono, supresión de ruido, subtítulos), los
//! mismos WAV (`recordings/<id>/{mic,system}.wav`) y la misma fila en la base.
//!
//! La grabadora es una sola para toda la app (`Studio`, un global): la usan la
//! ventana de Reuniones y la pill, y sigue grabando aunque la ventana se
//! cierre. Al detenerla, si la ventana está abierta, ella elige la reunión y la
//! transcribe; si no, lo hace la grabadora, para que la pill muestre el avance.
//!
//! Abrir y cerrar el audio (enumerar dispositivos, esperar a que el stream
//! arranque, cerrar los WAV, escribir la base) va fuera del hilo de UI. Lo que
//! se mueve mientras se graba (cronómetro, niveles, el punto que late) pide
//! cuadros a ~20 fps solo mientras hay grabación; quieto, nada.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use atic_audio::{CaptureConfig, CaptureEvent, CaptureHandle, CaptureSession, CaptureSummary};
use atic_core::{Recording, RecordingStatus};
use atic_summarize::SummaryTemplate;
use chrono::{DateTime, Local, Utc};
use futures::StreamExt;
use gpui::{
    actions, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Entity, EventEmitter,
    FontWeight, Global, KeyBinding, SharedString, Window,
};

use super::data::{Paths, Source};
use super::detect::{self, Call};
use super::live::{self, Plan};
use super::pipeline::{self, Job, Update};
use super::{chime, hsla, text, MeetingsView};
use super::{BLUE, ITEM, LILAC, MUTED, RED, SURFACE_ON, TEXT};
use crate::hover::{self, HoverExt};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use crate::i18n::{t, tf};

actions!(meetings, [ToggleRecording]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(&crate::keymap::primary("ctrl-r"), ToggleRecording, Some(super::KEY_CONTEXT))]);
}

/// Cada cuánto se redibuja mientras se graba: basta para que los medidores
/// se sientan vivos sin redibujar la ventana entera a 60 fps una hora.
const FRAME: Duration = Duration::from_millis(50);
/// Margen de la tarjeta dentro del panel de la lista: su radio es el del
/// panel menos este margen, para que las esquinas queden paralelas.
pub(super) const CARD_INSET: f32 = 8.0;

pub(super) fn inner_radius() -> f32 {
    (super::panel_radius() - CARD_INSET).max(0.)
}
/// Segmentos de cada medidor.
const SEGMENTS: usize = 22;
/// Subtítulos a la vista (más la parcial).
const CAPTION_LINES: usize = 3;
/// Bajo este RMS de pico una pista se considera muda (el umbral de Atic).
const SILENT_RMS: f32 = 0.0015;
/// Reuniones recientes que se guardan para la pill.
const RECENT: usize = 3;

/// La grabadora de la app y lo que pasó después: los trabajos que lanzó ella
/// (sin la ventana abierta), las reuniones recientes y la llamada detectada.
pub struct Studio {
    paths: Option<Paths>,
    phase: Phase,
    /// Lo que quedó de la última grabación (pista muda) o por qué no empezó.
    notice: Option<Notice>,
    /// Los niveles a la vista, suavizados (0..1).
    shown: (f32, f32),
    ticking: bool,
    /// Trabajos lanzados por la grabadora: id → trabajo y avance (0..1).
    jobs: HashMap<String, (Job, f32)>,
    /// Las últimas reuniones, con la primera línea de su resumen si tienen.
    recent: Vec<(Recording, Option<String>)>,
    call: detect::Seen,
    _quit: Option<gpui::Subscription>,
}

/// Lo que avisa la grabadora.
pub enum StudioEvent {
    /// Se guardó una grabación nueva.
    Saved(String),
}

impl EventEmitter<StudioEvent> for Studio {}

struct GlobalStudio(Entity<Studio>);

impl Global for GlobalStudio {}

/// La grabadora de la app; se crea la primera vez que alguien la pide.
pub fn studio(cx: &mut App) -> Entity<Studio> {
    if let Some(global) = cx.try_global::<GlobalStudio>() {
        return global.0.clone();
    }
    let entity = cx.new(Studio::new);
    cx.set_global(GlobalStudio(entity.clone()));
    entity
}

/// En qué está la grabadora, para dibujarla.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Idle,
    /// Pregunta por el Bluetooth.
    Confirm,
    Starting,
    Recording,
    Stopping,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// El micrófono es Bluetooth y abrirlo pasa los audífonos a manos
    /// libres: se pregunta antes de grabar.
    Confirm(String),
    Starting,
    Recording(Box<Active>),
    /// Cerrando los WAV y escribiendo la base; el cronómetro queda quieto.
    Stopping(Duration),
}

struct Notice {
    text: String,
    error: bool,
}

/// Lo que la captura publica desde su hilo: niveles RMS y avisos no fatales.
#[derive(Default)]
struct Levels {
    mic: AtomicU32,
    system: AtomicU32,
    warning: Mutex<Option<(String, Instant)>>,
}

/// Una grabación en curso. Si se suelta sin `finish` (se cerró la ventana o
/// la app grabando), se detiene y se guarda igual: el audio no se pierde.
struct Active {
    handle: Option<CaptureHandle>,
    recording: Recording,
    paths: Paths,
    started: Instant,
    levels: Arc<Levels>,
    tracks: Tracks,
    live: Option<live::Worker>,
    /// Aviso de la tarjeta: subtítulos que no corren, Bluetooth aceptado.
    note: Option<String>,
    beep: Option<Beep>,
}

#[derive(Clone)]
struct Beep {
    stop_voice: String,
    output: String,
}

struct Saved {
    id: String,
    warning: Option<&'static str>,
}

enum StartError {
    Bluetooth(String),
    Failed(String),
}

impl Active {
    /// Detiene la captura y deja la fila en la base. Una sola vez.
    fn finish(&mut self) -> Option<Result<Saved, String>> {
        let handle = self.handle.take()?;
        // Primero el audio: los subtítulos no tienen que demorar el cierre.
        let summary = handle.stop();
        self.live = None;
        let mut rec = self.recording.clone();
        // Una pista que no se cerró bien (disco lleno, un pánico en la
        // captura) igual se queda si su WAV tiene audio: el escritor deja el
        // encabezado al día cada pocos segundos.
        let dir = self.paths.recording_dir(&rec.id);
        let (mic, system) = (dir.join("mic.wav"), dir.join("system.wav"));
        // Cortada a la mala, el encabezado puede ir atrasado.
        for (written, path) in [(summary.mic_written, &mic), (summary.system_written, &system)] {
            if !written {
                let _ = atic_audio::repair_wav_header(path);
            }
        }
        if !summary.mic_written && !has_audio(&mic) {
            rec.mic_path = None;
        }
        if !summary.system_written && !has_audio(&system) {
            rec.system_path = None;
        }
        rec.duration_secs =
            kept_duration(summary.duration_secs, [wav_secs(&mic), wav_secs(&system)]).round() as i64;
        rec.status = RecordingStatus::Recorded;
        let saved = self
            .paths
            .db()
            .and_then(|db| Ok(db.insert_recording(&rec)?))
            .map(|()| Saved { id: rec.id.clone(), warning: silent_warning(&summary) })
            .map_err(|e| e.to_string());
        if let Some(beep) = &self.beep {
            chime::play(chime::SoundAction::RecordingStop, &beep.stop_voice, &beep.output);
        }
        Some(saved)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(Err(error)) = self.finish() {
            eprintln!("reuniones: no se pudo guardar la grabación al cerrar: {error}");
        }
    }
}

/// Cada cuánto se redibuja Reuniones, como mucho, con la grabadora andando y la
/// ventana atrás.
const BACKGROUND_TICK: Duration = Duration::from_millis(250);
/// Lo mismo con la ventana adelante: los medidores a 10 fps se ven igual de vivos.
const ACTIVE_TICK: Duration = Duration::from_millis(100);

/// Lo que muestra la tarjeta de la grabación (`recording_card`), resumido: el
/// segundo del reloj, los segmentos encendidos, la nota y los subtítulos.
fn card_key(studio: &Studio) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    studio.elapsed().map(|e| e.as_secs()).hash(&mut hasher);
    let ((mic, system), tracks) = studio.levels().unwrap_or(((0.0, 0.0), Tracks { mic: false, system: false }));
    (lit(mic, tracks.mic), lit(system, tracks.system)).hash(&mut hasher);
    studio.live_note().hash(&mut hasher);
    if let Some((lines, partial, error)) = studio.captions(CAPTION_LINES) {
        for line in lines.iter().chain(partial.iter()) {
            (line.me, &line.text).hash(&mut hasher);
        }
        error.hash(&mut hasher);
    }
    hasher.finish()
}

/// Si Reuniones se redibuja con este aviso de la grabadora. Grabando llegan ~20
/// por segundo (los medidores) y cada aviso rehace la ventana entera: solo si
/// cambió lo que muestra la tarjeta, y a lo más cada `every`. Lo que se salte lo
/// trae el tick siguiente. Fuera de la grabación cada aviso es un cambio de verdad
/// y no viene otro detrás: siempre. `fading`: un subtítulo todavía entra con su fundido
/// (`fade::Lines`); se sigue redibujando al mismo ritmo hasta que termine.
fn recorder_redraw(last: Option<(Stage, Instant, u64)>, stage: Stage, key: u64, fading: bool, every: Duration, now: Instant) -> bool {
    match last {
        Some((was, at, drawn)) if stage == Stage::Recording && was == stage => (drawn != key || fading) && now.duration_since(at) >= every,
        _ => true,
    }
}

// --- Lógica pura ------------------------------------------------------------------

/// Si el WAV se puede leer y tiene al menos una muestra (solo el encabezado).
fn has_audio(path: &std::path::Path) -> bool {
    hound::WavReader::open(path).is_ok_and(|reader| reader.len() > 0)
}

/// El largo del audio de un WAV según su encabezado.
fn wav_secs(path: &std::path::Path) -> Option<f64> {
    let reader = hound::WavReader::open(path).ok()?;
    let rate = reader.spec().sample_rate;
    (rate > 0).then(|| f64::from(reader.duration()) / f64::from(rate))
}

/// La duración que se guarda: lo que duró la sesión, sin pasar de la pista más
/// larga (una que se cortó por disco lleno tiene menos audio).
fn kept_duration(session: f64, tracks: [Option<f64>; 2]) -> f64 {
    session.min(tracks.into_iter().flatten().fold(0.0, f64::max))
}

/// Antes las pistas iban en float32 y pasados los 4 GiB (unas 3 h) el
/// encabezado daba la vuelta: se leen como de minutos. Se corrigen hasta donde
/// alcanza, sin cortar el audio.
fn repair_oversized(recordings: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(recordings) else {
        return;
    };
    for entry in entries.flatten() {
        for name in ["mic.wav", "system.wav"] {
            let path = entry.path().join(name);
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.len() > u64::from(u32::MAX)) {
                continue;
            }
            match atic_audio::repair_wav_header(&path) {
                Ok(true) => tracing::info!(path = %path.display(), "WAV de más de 4 GiB recuperado"),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "no se pudo recuperar el WAV")
                }
            }
        }
    }
}

/// Cuánto tapa un problema de la captura a los subtítulos.
const WARNING_OVER_CAPTIONS: Duration = Duration::from_secs(30);

/// La única línea bajo los medidores (vistazo y notch): un problema de la
/// captura gana a los subtítulos; si no, la última frase y, sin ella, la nota.
/// El `bool` dice si la frase es mía.
pub(super) fn card_line(
    problem: Option<String>,
    caption: Option<(bool, String)>,
    note: Option<String>,
) -> Option<(Option<bool>, String)> {
    match (problem, caption) {
        (Some(problem), _) => Some((None, problem)),
        (None, Some((me, text))) => Some((Some(me), text)),
        (None, None) => note.map(|note| (None, note)),
    }
}

/// El título por omisión, con la hora local (el de `Recording::new` usa UTC).
/// Mismo formato que Atic, para que la lista se lea pareja.
pub fn local_title(started: DateTime<Local>) -> String {
    tf("pill.meetings.recorder.defaultTitle", &[("when", &started.format("%Y-%m-%d %H:%M"))])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tracks {
    pub mic: bool,
    pub system: bool,
}

/// Qué pistas grabar según `effective_record_tracks` (`mic`/`system`/`both`).
pub fn tracks(effective: &str) -> Tracks {
    Tracks {
        mic: matches!(effective, "both" | "mic"),
        system: matches!(effective, "both" | "system"),
    }
}

/// Las pistas que quedaron mudas, como avisa Atic (con menos de 2 s no se
/// juzga: no alcanzó a entrar nada).
pub fn silent_warning(summary: &CaptureSummary) -> Option<&'static str> {
    if summary.duration_secs < 2.0 {
        return None;
    }
    let mic = summary.mic_written && summary.mic_peak_rms < SILENT_RMS;
    let system = summary.system_written && summary.system_peak_rms < SILENT_RMS;
    Some(match (mic, system) {
        (true, true) => t("pill.meetings.recorder.silentBoth"),
        (true, false) => t("pill.meetings.recorder.silentMic"),
        (false, true) => t("pill.meetings.recorder.silentOthers"),
        (false, false) => return None,
    })
}

/// El cronómetro: «03:12» o, pasada la hora, «1:03:12».
pub fn stopwatch(elapsed: Duration) -> String {
    text::clock(elapsed.as_millis() as i64)
}

/// RMS lineal → 0..1 a oído: el habla vive entre −60 y −20 dB (como el
/// `Waveform` de Atic); lineal, el medidor quedaría casi plano.
pub fn meter(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 60.0) / 40.0).clamp(0.0, 1.0)
}

/// Sube rápido y cae despacio, como un vúmetro.
pub(super) fn ease(shown: f32, target: f32) -> f32 {
    let k = if target > shown { 0.6 } else { 0.22 };
    shown + (target - shown) * k
}

/// La primera línea con texto de un resumen, sin marcas de Markdown.
fn first_line(body: &str) -> Option<String> {
    body.lines()
        .map(|l| l.trim().trim_start_matches(['#', '-', '*', '•']).trim())
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

fn first_upper(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

// --- Arrancar (fuera del hilo de UI) ----------------------------------------------

/// ¿Sigue conectado el micrófono guardado? Vacío es el del sistema; si no se
/// pueden listar los dispositivos, se intenta igual con el guardado. Las
/// configuraciones viejas guardaban el nombre en vez del id.
fn mic_connected(id: &str) -> bool {
    let id = id.trim();
    id.is_empty()
        || atic_audio::list_input_devices()
            .map_or(true, |list| list.iter().any(|d| d.id == id || d.name == id))
}

fn begin(paths: Paths, allow_bluetooth: bool) -> Result<Active, StartError> {
    let config = atic_core::Config::load(&paths.config_path());
    let tracks = tracks(config.effective_record_tracks());
    let mut note = None;
    // Un micrófono elegido que ya no está (audífonos desconectados) no frena
    // la grabación: se usa el del sistema, sin tocar la configuración.
    let mut mic_device_id = config.mic_device_id.clone();
    if tracks.mic && !mic_connected(&mic_device_id) {
        mic_device_id.clear();
        note = Some(t("pill.meetings.recorder.micMissing").to_string());
    }
    if !allow_bluetooth {
        if let Ok(preflight) = atic_audio::audio_preflight(
            tracks.mic,
            tracks.system,
            &mic_device_id,
            &config.output_device_id,
            false,
        ) {
            if preflight.risk == "bluetooth_hands_free" {
                return Err(StartError::Bluetooth(preflight.message.unwrap_or_else(|| {
                    t("pill.meetings.recorder.btWarning").into()
                })));
            }
        }
    } else {
        note = Some(t("pill.meetings.recorder.btNote").to_string());
    }

    // La llave de Groq solo se lee si el motor es Groq: el llavero puede pedir
    // permiso, y quien subtitula en local no tiene por qué verlo.
    let local = live::LocalModel::current();
    let groq = config.live_transcription && live::uses_groq(&config.live_engine, local);
    let plan = live::plan(
        config.live_transcription,
        &config.live_engine,
        groq.then(live::groq_key).flatten(),
        &config.live_groq_model,
        local,
        &config.live_local_lines,
    );
    if matches!(plan, Plan::Run(live::Backend::Local(_))) {
        // Cargarlo toma unos segundos: mejor que corra mientras empieza la grabación.
        crate::local_stt::preload();
    }

    let mut recording = Recording::new(Utc::now());
    recording.title = local_title(recording.started_at.with_timezone(&Local));
    let dir = paths.recording_dir(&recording.id);
    std::fs::create_dir_all(&dir)
        .map_err(|e| StartError::Failed(tf("pill.meetings.import.mkdirFailed", &[("error", &e)])))?;

    // El tap no bloquea: si los subtítulos se atrasan, se pierden trozos
    // de la vista previa, nunca del WAV.
    let (tap, tap_rx) = match plan {
        Plan::Run(_) => {
            let (tx, rx) = mpsc::sync_channel(512);
            (Some(tx), Some(rx))
        }
        _ => (None, None),
    };
    let (events, events_rx) = mpsc::channel();
    let handle = CaptureSession::start(
        CaptureConfig {
            mic_wav: dir.join("mic.wav"),
            system_wav: dir.join("system.wav"),
            capture_mic: tracks.mic,
            capture_system: tracks.system,
            noise_suppression: config.noise_suppression.clone(),
            mic_device_id,
            output_device_id: config.output_device_id.clone(),
            stt_tap: tap,
            english: crate::i18n::english(),
            skip_wav: false,
        },
        events,
    )
    .map_err(|e| StartError::Failed(first_upper(e.to_ui(false))))?;

    // Los eventos de la captura, a atómicos que el render lee sin esperar.
    // El hilo termina solo cuando la captura suelta el canal.
    let levels = Arc::new(Levels::default());
    let levels_bg = levels.clone();
    std::thread::Builder::new()
        .name("meetings-levels".into())
        .spawn(move || {
            for event in events_rx {
                match event {
                    CaptureEvent::Levels { mic, system } => {
                        levels_bg.mic.store(mic.to_bits(), Ordering::Relaxed);
                        levels_bg.system.store(system.to_bits(), Ordering::Relaxed);
                    }
                    CaptureEvent::Error(message) => {
                        tracing::warn!(%message, "aviso de captura");
                        if let Ok(mut warning) = levels_bg.warning.lock() {
                            *warning = Some((first_upper(message), Instant::now()));
                        }
                    }
                }
            }
        })
        .ok();

    let live = match (plan, tap_rx) {
        (Plan::Run(backend), Some(rx)) => {
            match live::Worker::spawn(rx, config.whisper_language(), backend) {
                Ok(worker) => Some(worker),
                Err(error) => {
                    note = Some(tf("pill.meetings.recorder.noCaptions", &[("error", &error)]));
                    None
                }
            }
        }
        (Plan::Unavailable(why), _) => {
            note = Some(why.to_string());
            None
        }
        _ => None,
    };

    recording.mic_path = tracks.mic.then(|| "mic.wav".into());
    recording.system_path = tracks.system.then(|| "system.wav".into());
    let beep = config.beep_on_start.then(|| Beep {
        stop_voice: config.sound_recording_stop.clone(),
        output: config.output_device_id.clone(),
    });
    if config.beep_on_start {
        chime::play(
            chime::SoundAction::RecordingStart,
            &config.sound_recording_start,
            &config.output_device_id,
        );
    }
    Ok(Active {
        handle: Some(handle),
        recording,
        paths,
        started: Instant::now(),
        levels,
        tracks,
        live,
        note,
        beep,
    })
}

// --- La grabadora -----------------------------------------------------------------

impl Studio {
    fn new(cx: &mut Context<Self>) -> Self {
        let paths = Source::open().ok().and_then(|source| source.paths().cloned());
        if let Some(recordings) = paths.as_ref().map(Paths::recordings_dir) {
            cx.background_spawn(async move { repair_oversized(&recordings) }).detach();
        }
        // Si la app se cierra grabando, se guarda antes de salir.
        let quit = cx.on_app_quit(|studio: &mut Studio, _| {
            if let Phase::Recording(active) = &mut studio.phase {
                active.finish();
            }
            async {}
        });
        let mut studio = Self {
            call: detect::spawn(paths.clone()),
            paths,
            phase: Phase::Idle,
            notice: None,
            shown: (0.0, 0.0),
            ticking: false,
            jobs: HashMap::new(),
            recent: Vec::new(),
            _quit: Some(quit),
        };
        studio.refresh_recent();
        studio
    }

    // --- Lo que se lee para dibujar ---

    pub fn can_record(&self) -> bool {
        self.paths.is_some()
    }

    pub fn recording(&self) -> bool {
        matches!(self.phase, Phase::Recording(_))
    }

    pub fn stage(&self) -> Stage {
        match self.phase {
            Phase::Idle => Stage::Idle,
            Phase::Confirm(_) => Stage::Confirm,
            Phase::Starting => Stage::Starting,
            Phase::Recording(_) => Stage::Recording,
            Phase::Stopping(_) => Stage::Stopping,
        }
    }

    /// Lo grabado hasta ahora (quieto mientras se guarda).
    pub fn elapsed(&self) -> Option<Duration> {
        match &self.phase {
            Phase::Recording(active) => Some(active.started.elapsed()),
            Phase::Stopping(elapsed) => Some(*elapsed),
            _ => None,
        }
    }

    /// Los niveles a la vista (0..1) y qué pistas se graban.
    pub fn levels(&self) -> Option<((f32, f32), Tracks)> {
        match &self.phase {
            Phase::Recording(active) => Some((self.shown, active.tracks)),
            _ => None,
        }
    }

    /// El aviso de la grabación en curso: una pista que falla, subtítulos que
    /// no corren o el Bluetooth aceptado.
    pub fn live_note(&self) -> Option<String> {
        let Phase::Recording(active) = &self.phase else {
            return None;
        };
        let warning = active.levels.warning.lock().ok().and_then(|w| w.as_ref().map(|(text, _)| text.clone()));
        warning.or_else(|| active.note.clone())
    }

    /// Un problema reciente de la captura en curso (una pista que falla, un
    /// micrófono que se cortó). Pasado un rato deja ver los subtítulos y queda
    /// en `live_note`.
    pub fn live_warning(&self) -> Option<String> {
        let Phase::Recording(active) = &self.phase else {
            return None;
        };
        let warning = active.levels.warning.lock().ok()?;
        warning.as_ref().filter(|(_, at)| at.elapsed() < WARNING_OVER_CAPTIONS).map(|(text, _)| text.clone())
    }

    pub fn title(&self) -> Option<&str> {
        match &self.phase {
            Phase::Recording(active) => Some(&active.recording.title),
            _ => None,
        }
    }

    /// Las últimas `n` líneas de los subtítulos, la parcial y el error.
    pub fn captions(&self, n: usize) -> Option<(Vec<live::Line>, Option<live::Line>, Option<String>)> {
        let Phase::Recording(active) = &self.phase else {
            return None;
        };
        let worker = active.live.as_ref()?;
        let captions = worker.captions.lock().ok()?;
        let skip = captions.lines.len().saturating_sub(n);
        Some((
            captions.lines.iter().skip(skip).cloned().collect(),
            captions.partial.clone(),
            captions.error.clone(),
        ))
    }

    pub fn confirm_message(&self) -> Option<&str> {
        match &self.phase {
            Phase::Confirm(message) => Some(message),
            _ => None,
        }
    }

    /// El aviso de la última grabación y si es un error.
    pub fn notice(&self) -> Option<(&str, bool)> {
        self.notice.as_ref().map(|n| (n.text.as_str(), n.error))
    }

    /// El punto rojo late suave mientras se graba; si no, quieto y entero.
    pub fn pulse(&self) -> f32 {
        match &self.phase {
            Phase::Recording(active) => {
                let t = active.started.elapsed().as_secs_f32();
                0.55 + 0.45 * (0.5 + 0.5 * (t * std::f32::consts::TAU / 1.6).cos())
            }
            _ => 1.0,
        }
    }

    /// Un trabajo que lanzó la grabadora sobre esa reunión, con su avance.
    pub fn job(&self, id: &str) -> Option<(Job, f32)> {
        self.jobs.get(id).copied()
    }

    /// Si la grabadora está transcribiendo o resumiendo alguna reunión (la
    /// cara de la pill lo dice).
    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Las últimas reuniones y la primera línea de su resumen, para la pill.
    pub fn recent(&self) -> &[(Recording, Option<String>)] {
        &self.recent
    }

    /// La llamada que se ve en pantalla, si la detección está activada.
    pub fn call(&self) -> Option<Call> {
        self.call.lock().ok().and_then(|c| c.clone())
    }

    /// Relee las reuniones recientes: Atic puede haber grabado o resumido algo.
    pub fn refresh_recent(&mut self) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        let source = Source::Atic(paths);
        if let Ok(mut items) = source.list() {
            items.truncate(RECENT);
            self.recent = items
                .into_iter()
                .map(|rec| {
                    let line = source.summary(&rec.id).ok().flatten().and_then(|s| first_line(&s.body));
                    (rec, line)
                })
                .collect();
        }
    }

    // --- Grabar ---

    pub fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Idle | Phase::Confirm(_) => self.start_recording(false, cx),
            Phase::Recording(_) => self.stop_recording(cx),
            Phase::Starting | Phase::Stopping(_) => {}
        }
    }

    pub fn start_recording(&mut self, allow_bluetooth: bool, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Idle | Phase::Confirm(_)) {
            return;
        }
        let Some(paths) = self.paths.clone() else {
            return;
        };
        self.phase = Phase::Starting;
        self.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { begin(paths, allow_bluetooth) }).await;
            // Si la grabadora ya no está, `result` se suelta aquí y `Active`
            // detiene y guarda lo poco que alcanzó a grabar.
            let _ = this.update(cx, |studio, cx| studio.started(result, cx));
        })
        .detach();
    }

    /// «Cancelar» la pregunta del Bluetooth.
    pub fn cancel_confirm(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Confirm(_)) {
            self.phase = Phase::Idle;
            cx.notify();
        }
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }

    fn started(&mut self, result: Result<Active, StartError>, cx: &mut Context<Self>) {
        self.phase = match result {
            Ok(active) => Phase::Recording(Box::new(active)),
            Err(StartError::Bluetooth(message)) => Phase::Confirm(message),
            Err(StartError::Failed(text)) => {
                self.notice = Some(Notice { text, error: true });
                Phase::Idle
            }
        };
        if self.recording() && !self.ticking {
            self.ticking = true;
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(FRAME).await;
                let go = this
                    .update(cx, |studio, cx| {
                        let go = studio.tick();
                        studio.ticking = go;
                        cx.notify();
                        go
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Un cuadro mientras se graba: los niveles a la vista se acercan a los
    /// reales. Devuelve si hay que seguir.
    fn tick(&mut self) -> bool {
        let Phase::Recording(active) = &self.phase else {
            self.shown = (0.0, 0.0);
            return false;
        };
        let read = |a: &AtomicU32| meter(f32::from_bits(a.load(Ordering::Relaxed)));
        let (mic, system) = (read(&active.levels.mic), read(&active.levels.system));
        self.shown = (ease(self.shown.0, mic), ease(self.shown.1, system));
        true
    }

    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        let elapsed = match &self.phase {
            Phase::Recording(active) => active.started.elapsed(),
            _ => return,
        };
        let Phase::Recording(mut active) = std::mem::replace(&mut self.phase, Phase::Stopping(elapsed)) else {
            return;
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { active.finish().unwrap_or(Err(t("pill.meetings.recorder.alreadyStopped").into())) })
                .await;
            let _ = this.update(cx, |studio, cx| studio.saved(result, cx));
        })
        .detach();
    }

    fn saved(&mut self, result: Result<Saved, String>, cx: &mut Context<Self>) {
        self.phase = Phase::Idle;
        match result {
            Ok(saved) => {
                self.notice = saved.warning.map(|text| Notice { text: text.into(), error: false });
                self.refresh_recent();
                // Con la ventana abierta, ella elige la reunión y la
                // transcribe (con su avance a la vista). Si no, lo hace la
                // grabadora, como Atic al detener (`auto_transcribe_after_recording`).
                let window_open = cx.windows().iter().any(|w| w.downcast::<MeetingsView>().is_some());
                if !window_open && self.auto_transcribe() {
                    self.run(Job::Transcribe, saved.id.clone(), false, cx);
                }
                cx.emit(StudioEvent::Saved(saved.id));
            }
            Err(error) => {
                self.notice = Some(Notice {
                    text: tf("pill.meetings.recorder.saveListFailed", &[("error", &error)]),
                    error: true,
                });
            }
        }
        cx.notify();
    }

    fn auto_transcribe(&self) -> bool {
        self.paths
            .as_ref()
            .is_some_and(|p| atic_core::Config::load(&p.config_path()).auto_transcribe_after_recording)
    }

    // --- Después de grabar ---

    /// Transcribir una reunión desde la pill.
    pub fn transcribe(&mut self, id: String, cx: &mut Context<Self>) {
        self.run(Job::Transcribe, id, true, cx);
    }

    /// Lo importado con la ventana cerrada: la transcribe la grabadora, para que
    /// la pill muestre el avance.
    pub(super) fn transcribe_imported(&mut self, id: String, cx: &mut Context<Self>) {
        self.run(Job::Transcribe, id, false, cx);
    }

    /// Resumir una reunión desde la pill, con la plantilla por omisión.
    pub fn summarize(&mut self, id: String, cx: &mut Context<Self>) {
        self.run(Job::Summarize, id, true, cx);
    }

    /// `manual`: la pidió el usuario (en la cola de transcripción va primero).
    fn run(&mut self, job: Job, id: String, manual: bool, cx: &mut Context<Self>) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        if self.jobs.contains_key(&id) {
            if manual {
                pipeline::hurry(&id);
            }
            return;
        }
        let mut rx = match job {
            Job::Transcribe if manual => pipeline::transcribe(paths, id.clone()),
            Job::Transcribe => pipeline::transcribe_auto(paths, id.clone()),
            Job::Summarize => pipeline::summarize(paths, id.clone(), SummaryTemplate::SummaryKeyPoints),
        };
        self.jobs.insert(id.clone(), (job, 0.0));
        cx.notify();
        cx.spawn(async move |this, cx| {
            while let Some(update) = rx.next().await {
                let done = matches!(update, Update::Done(_) | Update::Dropped);
                let alive = this
                    .update(cx, |studio, cx| {
                        match &update {
                            Update::Progress(p) => {
                                if let Some(entry) = studio.jobs.get_mut(&id) {
                                    entry.1 = *p;
                                }
                            }
                            Update::Started => studio.refresh_recent(),
                            Update::Dropped => {
                                studio.jobs.remove(&id);
                                studio.refresh_recent();
                            }
                            Update::Done(result) => {
                                studio.jobs.remove(&id);
                                if let Err(failure) = result {
                                    studio.notice = Some(Notice { text: failure.text(), error: true });
                                }
                                studio.refresh_recent();
                            }
                            Update::Stage(_) | Update::Delta(_) => {}
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive || done {
                    break;
                }
            }
        })
        .detach();
    }
}

// --- En la ventana ----------------------------------------------------------------

impl MeetingsView {
    /// La ventana se engancha a la grabadora de la app: se redibuja con ella y,
    /// al guardarse una grabación, la elige (y la transcribe si corresponde).
    pub(super) fn install_recorder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let studio = self.studio.clone();
        // La grabadora avisa a ~20 fps mientras graba, por los medidores. Cada
        // aviso vuelve a armar la ventana entera: se redibuja solo si cambió lo
        // que se ve, a lo más a 10 fps (4 con la ventana atrás, lo normal en una
        // llamada). Ver `recorder_redraw`.
        let mut last: Option<(Stage, Instant, u64)> = None;
        cx.observe_in(&studio, window, move |view, studio, window, cx| {
            let studio = studio.read(cx);
            let stage = studio.stage();
            // Grabando, los micrófonos los usa la grabadora: la prueba se cierra.
            if view.mic_picker_open() && stage != Stage::Idle {
                view.mic_picker = None;
            }
            let key = if stage == Stage::Recording { card_key(studio) } else { 0 };
            let every = if window.is_window_active() { ACTIVE_TICK } else { BACKGROUND_TICK };
            let now = Instant::now();
            // Lo que le llega a cada subtítulo, para que entre con su fundido.
            if let Some((lines, partial, _)) = studio.captions(CAPTION_LINES).filter(|_| stage == Stage::Recording) {
                let texts: Vec<&str> = lines.iter().chain(partial.iter()).map(|line| line.text.as_str()).collect();
                view.caption_fades.observe(&texts, now);
            }
            let fading = view.caption_fades.fading(now);
            if recorder_redraw(last, stage, key, fading, every, now) {
                last = Some((stage, now, key));
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&studio, |view, _, event: &StudioEvent, cx| match event {
            StudioEvent::Saved(id) => {
                view.reload(cx);
                view.after_recording(id, cx);
            }
        })
        .detach();
        self.install_imports(cx);
        self.follow_transcriptions(cx);
    }

    fn can_record(&self, cx: &App) -> bool {
        self.studio.read(cx).can_record()
    }

    pub(super) fn recording(&self, cx: &App) -> bool {
        self.studio.read(cx).recording()
    }

    pub(super) fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        self.studio.update(cx, |studio, cx| studio.toggle_recording(cx));
    }

    /// Recién guardada una grabación: se elige y, si así está configurado
    /// (`auto_transcribe_after_recording`), se transcribe al tiro.
    pub(super) fn after_recording(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(ix) = self.items.iter().position(|r| r.id == id) {
            self.select(ix, cx);
        }
        let auto = self
            .source
            .as_ref()
            .and_then(|s| s.paths())
            .is_some_and(|p| atic_core::Config::load(&p.config_path()).auto_transcribe_after_recording);
        // Si la grabadora ya la está transcribiendo (se detuvo con la ventana
        // cerrada), no se lanza otra vez.
        let busy = self.studio.read(cx).job(id).is_some();
        if auto && !busy {
            self.start_transcribe_auto(id.to_string(), cx);
        }
    }

    // --- Dibujo -------------------------------------------------------------------

    /// Expressive: grabar es el botón flotante extendido de M3, en un pie fijo de
    /// la lista: no tapa filas. `None` sin poder grabar (no hay pie).
    pub(super) fn record_fab(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if crate::theme::expressive().is_none() || !self.can_record(cx) {
            return None;
        }
        let studio = self.studio.read(cx);
        let (icon, label, busy): (&'static str, SharedString, bool) = match studio.stage() {
            Stage::Idle | Stage::Confirm => ("icons/mic.svg", t("pill.meetings.pill.record").into(), false),
            Stage::Starting => ("icons/mic.svg", t("pill.meetings.recorder.preparing").into(), true),
            Stage::Recording => (
                "icons/square.svg",
                tf("pill.meetings.recorder.stopClock", &[("clock", &stopwatch(studio.elapsed().unwrap_or_default()))]).into(),
                false,
            ),
            Stage::Stopping => ("icons/square.svg", t("pill.meetings.pill.saving").into(), true),
        };
        // Grabando, el FAB va en el contenedor de error (como «Detener» arriba). Preparando o
        // guardando, `busy`: el ícono pasa a ser el indicador de M3 y no recibe clics. Son
        // etapas de un par de segundos, así que su animación continua no se queda corriendo.
        let live = matches!(studio.stage(), Stage::Recording | Stage::Stopping);
        let scheme = *gpui_m3::Theme::of(cx);
        let fab = gpui_m3::Fab::new("record-fab", icon).label(label).busy(busy);
        let fab = if live { fab.colors(scheme.error_container, scheme.on_error_container) } else { fab };
        let fab = if busy {
            fab
        } else {
            fab.on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_recording(cx)))
        };
        Some(
            div()
                .flex_none()
                .h(px(super::FOOT_H))
                .px(px(16.))
                .flex()
                .items_center()
                .justify_end()
                .child(fab)
                .into_any_element(),
        )
    }

    /// El botón de la barra de arriba: «Grabar» o «Detener · 03:12».
    pub(super) fn record_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // En Expressive se graba con el botón flotante; arriba solo con los
        // ajustes abiertos (tapan la lista).
        if !self.can_record(cx) || (crate::theme::expressive().is_some() && self.settings.is_none()) {
            return None;
        }
        let studio = self.studio.read(cx);
        let (label, live, busy) = match studio.stage() {
            Stage::Idle | Stage::Confirm => (t("pill.meetings.pill.record"), false, false),
            Stage::Starting => (t("pill.meetings.recorder.preparing"), false, true),
            Stage::Recording => (t("pill.meetings.pill.stop"), true, false),
            Stage::Stopping => (t("pill.meetings.pill.saving"), true, true),
        };
        let clock = (studio.stage() == Stage::Recording)
            .then(|| studio.elapsed().map(stopwatch))
            .flatten();
        // Con estilo, los contenedores de M3: el de error mientras graba, el
        // secundario para empezar; la píldora más alta, como sus botones.
        let styled = crate::theme::styled().map(|_| *gpui_m3::Theme::of(cx));
        let (rest, over, fg) = match (styled, live) {
            // El hover de M3: una capa del color del texto al 8 %.
            (Some(s), true) => (s.error_container, gpui_m3::theme::mix(s.on_error_container, s.error_container, 0.08), Some(s.on_error_container)),
            (Some(s), false) => (s.secondary_container, gpui_m3::theme::mix(s.on_secondary_container, s.secondary_container, 0.08), Some(s.on_secondary_container)),
            (None, true) => (hsla(RED).opacity(0.16), hsla(RED).opacity(0.24), None),
            (None, false) => (hsla(ITEM), hsla(SURFACE_ON), None),
        };
        // Con Liquid Glass por piezas, «Grabar» es un vidrio: el hover, una capa
        // del color del texto encima.
        let glass = !live && crate::glass_pieces::active_windows();
        let (rest, over) = match (glass, fg) {
            (true, Some(fg)) => (gpui::transparent_black(), fg.opacity(0.1)),
            _ => (rest, over),
        };
        Some(
            div()
                .id("record")
                .when_some(fg, |el, fg| el.text_color(fg).font_family(gpui_m3::theme::FONT_FAMILY))
                .h(px(if styled.is_some() { 36. } else { 30. }))
                .pl(px(if styled.is_some() { 16. } else { 12. }))
                .pr(px(if styled.is_some() { 18. } else { 14. }))
                .mr(px(8.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .rounded_full()
                .when(glass, |el| el.relative().child(crate::glass_pieces::slot(crate::glass_pieces::Piece::Glass { radius: 18. })))
                .map(|el| match styled {
                    // La etiqueta de los botones de M3.
                    Some(_) => el.type_style(type_scale::LABEL_LARGE),
                    None => el.text_size(px(12.)).font_weight(FontWeight::MEDIUM),
                })
                .when(!busy, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_recording(cx)))
                        .tooltip(hover::tip(if live { crate::keymap::hint(t("pill.meetings.recorder.stopHint")) } else { crate::keymap::hint(t("pill.meetings.recorder.recordHint")) }))
                })
                .when(busy, |el| el.text_color(hsla(MUTED)))
                                // Quieto, como el de la tarjeta (`recording_card`): la ventana se
                // redibuja solo cuando cambia lo que se ve.
                .child(div().size(px(8.)).flex_none().rounded_full().bg(hsla(RED)))
                .child(label)
                // Cifras de ancho fijo: el botón no tiembla cada segundo.
                .when_some(clock, |el, clock| {
                    el.child(div().text_color(hsla(MUTED)).child("·"))
                        .child(div().font_family(crate::fonts::MONO).child(clock))
                })
                // Con estilo, la capa de estado de M3 (8 % con el cursor, 10 % apretado) del
                // color de su contenido, en vez de sumar opacidad al fondo.
                .fx("record-fx", move |el, h| match fg {
                    Some(fg) => el.bg(hover::m3_layer(rest, fg, h)),
                    None => {
                        let mut pressed = over;
                        pressed.a = (over.a + 0.06).min(1.0);
                        el.bg(hover::mix(hover::mix(rest, over, h.t), pressed, h.press))
                    }
                })
                .into_any_element(),
        )
    }

    /// Lo de arriba de la lista: la grabación en curso, la pregunta del
    /// Bluetooth o el aviso de la última.
    pub(super) fn live_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let card = || {
            div()
                .flex_none()
                .m(px(CARD_INSET))
                .mb(px(0.))
                .p(px(16.))
                .rounded(px(inner_radius()))
                .bg(hsla(SURFACE_ON))
                .flex()
                .flex_col()
                .gap(px(12.))
        };
        let studio = self.studio.read(cx);
        match studio.stage() {
            Stage::Recording => Some(recording_card(card(), studio, &self.caption_fades).into_any_element()),
            Stage::Starting | Stage::Stopping => {
                let (title, clock) = match studio.stage() {
                    Stage::Stopping => (t("pill.meetings.pill.saving"), stopwatch(studio.elapsed().unwrap_or_default())),
                    _ => (t("pill.meetings.pill.openingAudio"), stopwatch(Duration::ZERO)),
                };
                Some(
                    card()
                        .child(div().text_size(px(12.)).text_color(hsla(MUTED)).child(title))
                        .child(big_clock(clock, hsla(MUTED)))
                        .into_any_element(),
                )
            }
            Stage::Confirm => {
                let message = studio.confirm_message().unwrap_or_default().to_string();
                let go = self.studio.clone();
                let cancel = self.studio.clone();
                Some(
                    card()
                        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(t("pill.meetings.recorder.btTitle")))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(hsla(MUTED))
                                .child(SharedString::from(message)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(small_button("bt-go", t("pill.meetings.pill.recordAnyway"), true, move |_, _, cx| {
                                    go.update(cx, |s, cx| s.start_recording(true, cx))
                                }))
                                .child(small_button("bt-cancel", t("pill.settings.cancel"), false, move |_, _, cx| {
                                    cancel.update(cx, |s, cx| s.cancel_confirm(cx))
                                })),
                        )
                        .into_any_element(),
                )
            }
            Stage::Idle => {
                let (text, error) = studio.notice()?;
                let text = text.to_string();
                let dismiss = self.studio.clone();
                Some(
                    card()
                        .py(px(12.))
                        .pr(px(10.))
                        .flex_row()
                        .items_start()
                        .gap(px(10.))
                        .child(
                            div()
                                .mt(px(6.))
                                .size(px(6.))
                                .flex_none()
                                .rounded_full()
                                .bg(hsla(if error { RED } else { super::AMBER })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(hsla(super::BODY))
                                .child(SharedString::from(text)),
                        )
                        .child(super::close_button("notice-close", "", move |_, _, cx| {
                            dismiss.update(cx, |s, cx| s.dismiss_notice(cx))
                        }))
                        .into_any_element(),
                )
            }
        }
    }

    /// Sin reuniones todavía: invita a grabar la primera.
    pub(super) fn invite(&self, cx: &mut Context<Self>) -> AnyElement {
        let can = self.can_record(cx);
        let recording = self.recording(cx);
        // Expressive: el estado vacío de M3; grabar ya está en el botón flotante.
        let expressive = crate::theme::expressive().is_some();
        let hint = match (can, recording) {
            (true, true) => t("pill.meetings.recorder.emptyRecording"),
            (true, false) => crate::keymap::hint(t("pill.meetings.recorder.emptyHint")),
            (false, _) => t("pill.meetings.recorder.emptyElsewhere"),
        };
        div()
            .flex_1()
            .py(px(24.))
            .px(px(8.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(super::empty_state("invite", "icons/mic.svg", t("pill.meetings.recorder.emptyTitle").into(), hint.into()))
            .when(can && !recording && !expressive, |el| {
                el.child(div().pt(px(10.)).child(small_button(
                    "invite-record",
                    t("pill.meetings.pill.record"),
                    true,
                    cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_recording(cx)),
                )))
            })
            // Con la invitación y no al pie: ahí flota el botón de grabar, que
            // con el reloj es más ancho y la tapaba.
            .children(self.import_link(cx))
            .into_any_element()
    }
}

fn recording_card(card: gpui::Div, studio: &Studio, fades: &super::fade::Lines) -> gpui::Div {
    let ((mic, system), tracks) = studio.levels().unwrap_or(((0.0, 0.0), Tracks { mic: false, system: false }));
    let mut card = card
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                // Quieto: latir pedía redibujar la ventana entera a 20 fps; el reloj ya
                // dice que graba.
                .child(div().size(px(8.)).flex_none().rounded_full().bg(hsla(RED)))
                .child(div().type_style(type_scale::LABEL_MEDIUM).child(t("pill.meetings.pill.recording")))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_style(type_scale::BODY_SMALL)
                        .text_color(hsla(MUTED))
                        .child(SharedString::from(studio.title().unwrap_or_default().to_string())),
                ),
        )
        .child(big_clock(stopwatch(studio.elapsed().unwrap_or_default()), hsla(TEXT)))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .child(meter_row(t("page.meetings.me"), mic, tracks.mic, BLUE))
                .child(meter_row(t("pill.meetings.pill.others"), system, tracks.system, LILAC)),
        );
    if let Some(note) = studio.live_note() {
        card = card.child(div().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(note));
    }
    if let Some(captions) = studio.captions(CAPTION_LINES) {
        card = card.child(captions_column(captions, fades));
    }
    card
}

fn big_clock(clock: String, color: gpui::Hsla) -> impl IntoElement {
    div()
        .font_family(crate::fonts::MONO)
        .text_size(px(30.))
        .line_height(px(34.))
        .text_color(color)
        .child(clock)
}

/// Cuántos segmentos del medidor se encienden; sin pista, ninguno.
fn lit(level: f32, on: bool) -> usize {
    if on { (level * SEGMENTS as f32).round() as usize } else { 0 }
}

/// Un medidor plano por segmentos; sin pista, la tira apagada.
fn meter_row(label: &'static str, level: f32, on: bool, color: u32) -> impl IntoElement {
    let lit = lit(level, on);
    let mut bar = div().flex_1().flex().items_center().gap(px(2.));
    for n in 0..SEGMENTS {
        bar = bar.child(
            div()
                .flex_1()
                .h(px(6.))
                .rounded(px(3.))
                .bg(if n < lit { hsla(color) } else { hsla(TEXT).opacity(0.07) }),
        );
    }
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .w(px(68.))
                .flex_none()
                .type_style(type_scale::BODY_SMALL)
                .text_color(hsla(MUTED))
                .child(label),
        )
        .child(if on {
            bar.into_any_element()
        } else {
            div().flex_1().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(t("pill.meetings.pill.notRecorded")).into_any_element()
        })
}

/// Las últimas líneas; la parcial, atenuada. Lo que acaba de llegar entra con su
/// fundido (`fades`, en el mismo orden: las firmes y después la parcial).
fn captions_column(
    (lines, partial, error): (Vec<live::Line>, Option<live::Line>, Option<String>),
    fades: &super::fade::Lines,
) -> impl IntoElement {
    let now = Instant::now();
    let mut column = div().flex().flex_col().gap(px(6.)).pt(px(2.));
    if lines.is_empty() && partial.is_none() {
        column = column.child(
            div()
                .type_style(type_scale::BODY_SMALL)
                .text_color(hsla(MUTED))
                .child(error.unwrap_or_else(|| t("pill.meetings.recorder.captionsSoon").into())),
        );
    }
    let row = |ix: usize, line: &live::Line, dim: bool| {
        div()
            .flex()
            .gap(px(8.))
            .text_size(px(13.))
            .line_height(px(19.))
            .child(
                div()
                    .w(px(40.))
                    .flex_none()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(hsla(if line.me { BLUE } else { LILAC }).opacity(if dim { 0.6 } else { 1.0 }))
                    .child(if line.me { t("page.meetings.me") } else { t("page.meetings.others") }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // La parcial, en `on_surface_variant`: atenuada, pero se lee.
                    .text_color(hsla(if dim { MUTED } else { super::BODY }))
                    .child(super::fade::faded_text(SharedString::from(line.text.clone()), &fades.ranges(ix, now))),
            )
    };
    for (ix, line) in lines.iter().enumerate() {
        column = column.child(row(ix, line, false));
    }
    if let Some(partial) = &partial {
        column = column.child(row(lines.len(), partial, true));
    }
    column
}

fn small_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut App) + 'static,
) -> AnyElement {
    if crate::theme::styled().is_some() {
        let button = gpui_m3::Button::new(id, label).size(gpui_m3::ButtonSize::Small).on_click(on_click);
        return if primary { button.filled() } else { button.tonal() }.into_any_element();
    }
    let (rest, over) = if primary {
        (hsla(RED).opacity(0.18), hsla(RED).opacity(0.28))
    } else {
        (hsla(ITEM), hsla(0x343431))
    };
    div()
        .id(id)
        .h(px(28.))
        .px(px(13.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .rounded(px(14.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .on_click(on_click)
        .when(primary, |el| el.child(div().size(px(7.)).rounded_full().bg(hsla(RED))))
        .child(label)
        .hover_bg(id, rest, over)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn grabando_solo_se_redibuja_si_cambia_lo_que_se_ve() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_millis(150);
        let last = Some((Stage::Recording, t0, 7));
        // Grabando: el mismo cuadro no se redibuja, aunque pase el tiempo.
        assert!(!recorder_redraw(last, Stage::Recording, 7, false, ACTIVE_TICK, later));
        // Cambió un segmento o el segundo: sí, pero no antes de `every`.
        assert!(recorder_redraw(last, Stage::Recording, 8, false, ACTIVE_TICK, later));
        assert!(!recorder_redraw(last, Stage::Recording, 8, false, ACTIVE_TICK, t0 + Duration::from_millis(40)));
        assert!(!recorder_redraw(last, Stage::Recording, 8, false, BACKGROUND_TICK, later));
        // Un cambio de etapa, o un aviso sin grabar, siempre.
        assert!(recorder_redraw(last, Stage::Stopping, 0, false, ACTIVE_TICK, t0));
        assert!(recorder_redraw(Some((Stage::Idle, t0, 0)), Stage::Idle, 0, false, BACKGROUND_TICK, t0));
        assert!(recorder_redraw(None, Stage::Recording, 7, false, ACTIVE_TICK, t0));
        // Un subtítulo que todavía entra: sigue redibujando al mismo ritmo, aunque nada más cambie.
        assert!(recorder_redraw(last, Stage::Recording, 7, true, ACTIVE_TICK, later));
        assert!(!recorder_redraw(last, Stage::Recording, 7, true, ACTIVE_TICK, t0 + Duration::from_millis(40)));
    }

    #[test]
    fn el_titulo_usa_la_hora_local() {
        let local = Local.with_ymd_and_hms(2026, 10, 4, 18, 42, 7).single().unwrap();
        assert_eq!(local_title(local), "Grabación 2026-10-04 18:42");
    }

    #[test]
    fn las_pistas_salen_de_la_config() {
        assert_eq!(tracks("both"), Tracks { mic: true, system: true });
        assert_eq!(tracks("mic"), Tracks { mic: true, system: false });
        assert_eq!(tracks("system"), Tracks { mic: false, system: true });
        // `effective_record_tracks` ya normaliza; con modo altavoces es «system».
        let mut config = atic_core::Config::default();
        config.record_tracks = "mic".into();
        assert_eq!(tracks(config.effective_record_tracks()), Tracks { mic: true, system: false });
    }

    #[test]
    fn avisa_de_las_pistas_mudas() {
        let mut summary = CaptureSummary {
            duration_secs: 5.0,
            mic_written: true,
            system_written: true,
            mic_peak_rms: 0.0004,
            system_peak_rms: 0.05,
        };
        assert!(silent_warning(&summary).unwrap().starts_with("El micrófono"));
        summary.system_peak_rms = 0.0;
        assert!(silent_warning(&summary).unwrap().starts_with("Las dos"));
        // Pista que no se grabó: no se juzga.
        summary.mic_written = false;
        assert!(silent_warning(&summary).unwrap().starts_with("La pista de los demás"));
        // Muy corta: tampoco.
        summary.duration_secs = 1.5;
        assert!(silent_warning(&summary).is_none());
        summary.duration_secs = 5.0;
        summary.system_peak_rms = 0.02;
        assert!(silent_warning(&summary).is_none());
    }

    /// Regresión: con el disco lleno se guardaba lo que duró la reunión,
    /// aunque las pistas se hubieran cortado antes.
    #[test]
    fn la_duracion_no_pasa_de_la_pista_mas_larga() {
        assert_eq!(kept_duration(600.0, [Some(600.0), Some(600.0)]), 600.0);
        assert_eq!(kept_duration(600.0, [Some(120.0), Some(90.0)]), 120.0);
        assert_eq!(kept_duration(600.0, [None, Some(600.02)]), 600.0);
        assert_eq!(kept_duration(600.0, [None, None]), 0.0);
    }

    #[test]
    fn un_problema_de_la_captura_gana_a_los_subtitulos() {
        let caption = || Some((true, "hola".to_string()));
        let note = || Some("Bluetooth".to_string());
        let problem = Some("disco lleno".to_string());
        assert_eq!(card_line(problem, caption(), note()), Some((None, "disco lleno".into())));
        assert_eq!(card_line(None, caption(), note()), Some((Some(true), "hola".into())));
        assert_eq!(card_line(None, None, note()), Some((None, "Bluetooth".into())));
        assert_eq!(card_line(None, None, None), None);
    }

    #[test]
    fn el_cronometro() {
        assert_eq!(stopwatch(Duration::from_millis(999)), "00:00");
        assert_eq!(stopwatch(Duration::from_secs(192)), "03:12");
        assert_eq!(stopwatch(Duration::from_secs(3600 + 4 * 60 + 12)), "1:04:12");
    }

    #[test]
    fn el_medidor_es_logaritmico_y_acotado() {
        assert_eq!(meter(0.0), 0.0);
        assert_eq!(meter(0.001), 0.0); // −60 dB
        assert!((meter(0.01) - 0.5).abs() < 1e-4); // −40 dB
        assert_eq!(meter(0.5), 1.0);
        // Sube rápido, baja despacio.
        assert!(ease(0.0, 1.0) > 1.0 - ease(1.0, 0.0));
    }
}
