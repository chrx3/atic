//! Importar audio de afuera como reunión nueva: soltando archivos en la
//! ventana o con «Importar audio…».
//!
//! Cada archivo se convierte a `mic.wav` mono 16 kHz en su carpeta y queda en
//! la base como `recorded`, igual que una grabación propia: de ahí en adelante
//! se transcribe y resume con el mismo flujo. Portado de `import.rs` de Atic;
//! la conversión (`atic_transcribe::import_audio_to_wav`) va en un hilo.
//!
//! El trabajo es de la app y no de la ventana (`ImportJobs`, un global como la
//! grabadora): de a un archivo, por tandas, y sigue aunque la ventana se
//! cierre. La ventana solo lo dibuja y elige la primera reunión que llega.
//!
//! El velo de «Suelta para importar» se funde al entrar y al salir con
//! animaciones de una vez: quieto no pide cuadros.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use atic_core::{Db, Recording, RecordingStatus};
use chrono::{DateTime, Utc};
use gpui::{
    canvas, div, prelude::*, px, svg, Animation, AnimationExt, AnyElement, App, ClickEvent,
    Context, DispatchPhase, ElementId, Entity, EventEmitter, ExternalPaths, FileDropEvent,
    FontWeight, Global, PathPromptOptions,
};

use super::data::Paths;
use super::{hsla, MeetingsView, MUTED, RED, R_ITEM, SURFACE_ON, TEXT};
use crate::hover::{self, HoverExt};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use crate::i18n::{t, tf};

/// Lo que se acepta. Lo que symphonia no abre (Opus de WhatsApp, AAC suelto,
/// AMR, WebM, video…) lo decodifica `ffmpeg` o, en macOS, `afconvert`. `qta`: las notas de
/// voz del iPhone (QuickTime Audio); `oga`, las de Telegram; `weba`, lo que graba un navegador;
/// `m4b`, podcasts y audiolibros; `mts`/`m2ts`, cámaras. `ts` no: chocaría con TypeScript.
pub(super) const EXTENSIONS: [&str; 33] = [
    "wav", "mp3", "m4a", "ogg", "oga", "opus", "flac", "aac", "webm", "weba", "amr", "aiff", "aif", "aifc", "wma", "caf",
    "3gp", "3g2", "qta", "m4b", "mka", "mp4", "mov", "m4v", "mkv", "avi", "wmv", "flv", "mpg", "mpeg", "mts", "m2ts",
    "mxf",
];
fn kinds() -> &'static str {
    t("pill.meetings.import.kinds")
}

pub(super) fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// El nombre del archivo sin extensión, si dice algo.
pub(super) fn title_for(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.trim();
    (!stem.is_empty()).then(|| stem.to_string())
}

/// Cuándo fue la reunión: la fecha del archivo (lo más cercano que hay) o,
/// si no se sabe, ahora.
pub(super) fn started_at(path: &Path) -> DateTime<Utc> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(|_| Utc::now())
}

fn file_name(path: &Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or(t("pill.meetings.import.theFile")).to_string()
}

/// Dónde puede estar `ffmpeg`: el `PATH` y los lugares típicos de macOS.
fn ffmpeg_candidates() -> Vec<PathBuf> {
    let mut list = vec![PathBuf::from(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" })];
    if cfg!(target_os = "macos") {
        list.push(PathBuf::from("/opt/homebrew/bin/ffmpeg"));
        list.push(PathBuf::from("/usr/local/bin/ffmpeg"));
    }
    list
}

/// Corre un convertidor hacia un WAV temporal. `Ok(true)` si dejó el WAV,
/// `Ok(false)` si el programa no existe, `Err` si existe pero falló.
fn run_converter(program: &Path, args: &[&std::ffi::OsStr]) -> Result<bool, String> {
    match std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Ok(true),
        Ok(_) => Err(format!("{} no pudo leer el archivo", program.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("no se pudo ejecutar {}: {e}", program.display())),
    }
}

/// Convierte `src` a un WAV intermedio con `ffmpeg` (o `afconvert` en macOS).
fn external_to_wav(src: &Path, tmp: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    let mut failure = None;
    let mut ffmpeg_found = false;
    for program in ffmpeg_candidates() {
        let full: [&OsStr; 13] = [
            "-y".as_ref(), "-v".as_ref(), "error".as_ref(), "-i".as_ref(), src.as_os_str(), "-vn".as_ref(),
            "-ac".as_ref(), "1".as_ref(), "-ar".as_ref(), "16000".as_ref(), "-f".as_ref(), "wav".as_ref(),
            tmp.as_os_str(),
        ];
        match run_converter(&program, &full) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => {
                ffmpeg_found = true;
                failure = Some(e);
            }
        }
    }
    if cfg!(target_os = "macos") {
        let args: [&OsStr; 8] = [
            "-f".as_ref(), "WAVE".as_ref(), "-d".as_ref(), "LEI16@16000".as_ref(), "-c".as_ref(), "1".as_ref(),
            src.as_os_str(), tmp.as_os_str(),
        ];
        match run_converter(Path::new("/usr/bin/afconvert"), &args) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => failure = failure.or(Some(e)),
        }
    }
    let _ = std::fs::remove_file(tmp);
    match failure {
        Some(e) if ffmpeg_found => Err(format!("el formato no se pudo decodificar ({e})")),
        Some(e) => Err(format!("el formato no se pudo decodificar ({e}); instala ffmpeg para más formatos")),
        None => Err(format!(
            "este formato necesita ffmpeg y no está instalado; instálalo (por ejemplo con «{}») e inténtalo de nuevo",
            if cfg!(windows) { "winget install ffmpeg" } else { "brew install ffmpeg" }
        )),
    }
}

/// Decodifica con symphonia y, si no puede, con un convertidor externo.
/// Deja `mic.wav` mono 16 kHz y devuelve los segundos.
fn convert_to_wav(src: &Path, dest_wav: &Path) -> Result<i64, String> {
    let native = match atic_transcribe::import_audio_to_wav(src, dest_wav) {
        Ok(secs) => return Ok(secs),
        // Con otro lector saldría igual de largo: no se convierte aparte.
        Err(atic_transcribe::TranscribeError::AudioTooLong) => {
            return Err(t("pill.meetings.import.tooLong").into())
        }
        Err(e) => e.to_string(),
    };
    let tmp = dest_wav.with_extension("convert.wav");
    let result = external_to_wav(src, &tmp)
        .and_then(|()| atic_transcribe::import_audio_to_wav(&tmp, dest_wav).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&tmp);
    result.map_err(|external| {
        let _ = std::fs::remove_file(dest_wav);
        format!("{external} (lector nativo: {native})")
    })
}

/// Convierte `src` en una grabación nueva dentro de `recordings_dir` y la
/// guarda en `db`. Si algo falla no queda ni la carpeta ni la fila.
#[cfg(test)]
pub(super) fn import_into(src: &Path, recordings_dir: &Path, db: &Db) -> Result<Recording, String> {
    import_as(src, recordings_dir, db, title_for(src), started_at(src))
}

/// Lo mismo, con el título y la hora que se sepan por otro lado (una reunión
/// del celular trae los suyos).
pub(super) fn import_as(src: &Path, recordings_dir: &Path, db: &Db, title: Option<String>, started: DateTime<Utc>) -> Result<Recording, String> {
    import_checked(src, recordings_dir, db, title, started).map_err(|failed| failed.message)
}

/// [`import_as`] con el motivo aparte, para la lista de errores de una tanda.
fn import_checked(src: &Path, recordings_dir: &Path, db: &Db, title: Option<String>, started: DateTime<Utc>) -> Result<Recording, Failed> {
    let name = file_name(src);
    let failed = |reason: String, message: String| Failed { name: name.clone(), reason, message };
    if !src.is_file() {
        return Err(failed(
            t("pill.meetings.import.reasonNotFound").into(),
            tf("pill.meetings.import.notFound", &[("name", &name)]),
        ));
    }
    let mut rec = Recording::new(started);
    rec.added_at = Some(Utc::now());
    if let Some(title) = title {
        rec.title = title;
    }
    let dir = recordings_dir.join(&rec.id);
    std::fs::create_dir_all(&dir).map_err(|e| {
        let message = tf("pill.meetings.import.mkdirFailed", &[("error", &e)]);
        failed(message.clone(), message)
    })?;
    let undo = |reason: String, message: String| {
        let _ = std::fs::remove_dir_all(&dir);
        failed(reason, message)
    };
    let secs = convert_to_wav(src, &dir.join("mic.wav")).map_err(|e| {
        let message = tf("pill.meetings.import.importFailed", &[("name", &name), ("error", &e)]);
        undo(e, message)
    })?;
    rec.duration_secs = secs.max(0);
    rec.mic_path = Some("mic.wav".into());
    rec.system_path = None;
    rec.status = RecordingStatus::Recorded;
    db.insert_recording(&rec).map_err(|e| {
        let message = tf("pill.meetings.import.saveFailed", &[("name", &name), ("error", &e)]);
        undo(e.to_string(), message)
    })?;
    Ok(rec)
}

/// Un archivo de la tanda. Un pánico al decodificar cuenta como su error: no
/// deja la tanda pegada.
fn import(paths: &Paths, src: &Path) -> Result<Recording, Failed> {
    let run = || {
        let db = paths.db().map_err(|e| {
            let message = tf("pill.meetings.import.dbFailed", &[("error", &e)]);
            Failed { name: file_name(src), reason: message.clone(), message }
        })?;
        import_checked(src, &paths.recordings_dir(), &db, title_for(src), started_at(src))
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| {
        let name = file_name(src);
        let reason = t("pill.meetings.pipeline.crashed").to_string();
        let message = tf("pill.meetings.import.importFailed", &[("name", &name), ("error", &reason)]);
        Err(Failed { name, reason, message })
    })
}

// --- La tanda ----------------------------------------------------------------------

/// Un archivo que no entró.
#[derive(Clone)]
struct Failed {
    name: String,
    /// Sin el nombre, para la lista de errores.
    reason: String,
    /// La frase completa, para cuando es el único archivo.
    message: String,
}

/// Lo que se soltó de una vez (más lo que se suma mientras se importa). Pura.
#[derive(Default)]
struct Batch {
    /// Audios por importar, hechos incluidos.
    audio: usize,
    /// Audios ya intentados.
    done: usize,
    /// Los que ni se intentan porque no son audio.
    rejected: usize,
    imported: usize,
    failures: Vec<Failed>,
    cancelled: bool,
}

/// Lo que dice la tarjeta.
#[derive(Debug, PartialEq, Eq)]
enum Card {
    Hidden,
    /// `at`: el número del archivo en curso.
    Importing { at: usize, of: usize, cancelling: bool },
    Done(usize),
    /// El único archivo de la tanda no entró.
    Error(String),
    Errors { failed: usize, of: usize },
}

impl Batch {
    fn running(&self) -> bool {
        self.done < self.audio
    }

    /// Suma archivos: a la tanda en curso o, si ya terminó, a una nueva.
    fn add(&mut self, audio: usize, rejected: Vec<Failed>) {
        if !self.running() {
            *self = Self::default();
        }
        self.audio += audio;
        self.rejected += rejected.len();
        self.failures.extend(rejected);
        self.cancelled &= audio == 0;
    }

    /// `true` si es la primera de la tanda que llega.
    fn succeed(&mut self) -> bool {
        self.done += 1;
        self.imported += 1;
        self.imported == 1
    }

    fn fail(&mut self, failed: Failed) {
        self.done += 1;
        self.failures.push(failed);
    }

    /// Se descartan `dropped` que no habían partido; el de ahora termina.
    fn cancel(&mut self, dropped: usize) {
        self.audio = self.audio.saturating_sub(dropped);
        self.cancelled = true;
    }

    fn card(&self) -> Card {
        if self.running() {
            return Card::Importing { at: self.done + 1, of: self.audio, cancelling: self.cancelled };
        }
        let of = self.audio + self.rejected;
        match self.failures.first() {
            Some(only) if of == 1 => Card::Error(only.message.clone()),
            Some(_) => Card::Errors { failed: self.failures.len(), of },
            None if of > 1 && self.imported > 0 => Card::Done(self.imported),
            None => Card::Hidden,
        }
    }
}

/// Lo que llega se elige solo si es la primera de la tanda y no se está
/// escuchando nada ni escribiendo un nombre.
fn should_select(first: bool, playing: bool, editing_title: bool) -> bool {
    first && !playing && !editing_title
}

// --- El trabajo, de la app ---------------------------------------------------------

/// La cola de archivos por importar.
pub(super) struct ImportJobs {
    queue: VecDeque<(Paths, PathBuf)>,
    batch: Batch,
    /// El archivo que se está convirtiendo.
    current: String,
    working: bool,
}

/// Entró una reunión. `first`: la primera de su tanda.
pub(super) struct Imported {
    id: String,
    first: bool,
}

impl EventEmitter<Imported> for ImportJobs {}

struct GlobalImports(Entity<ImportJobs>);

impl Global for GlobalImports {}

/// Las importaciones de la app; se crean la primera vez que alguien las pide.
pub(super) fn jobs(cx: &mut App) -> Entity<ImportJobs> {
    if let Some(global) = cx.try_global::<GlobalImports>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| ImportJobs { queue: VecDeque::new(), batch: Batch::default(), current: String::new(), working: false });
    cx.set_global(GlobalImports(entity.clone()));
    entity
}

impl ImportJobs {
    pub(super) fn busy(&self) -> bool {
        self.batch.running()
    }

    fn add(&mut self, paths: &Paths, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let (audio, other): (Vec<_>, Vec<_>) = files.into_iter().partition(|p| is_audio(p));
        if audio.is_empty() && other.is_empty() {
            return;
        }
        let rejected = other
            .iter()
            .map(|p| {
                let name = file_name(p);
                let message = tf("pill.meetings.import.notAudio", &[("name", &name), ("kinds", &kinds())]);
                Failed { name, reason: t("pill.meetings.import.reasonNotAudio").into(), message }
            })
            .collect();
        self.batch.add(audio.len(), rejected);
        self.queue.extend(audio.into_iter().map(|file| (paths.clone(), file)));
        if !self.working && !self.queue.is_empty() {
            self.run(cx);
        }
        cx.notify();
    }

    /// De a uno, en orden, fuera del hilo de UI.
    fn run(&mut self, cx: &mut Context<Self>) {
        self.working = true;
        cx.spawn(async move |this, cx| loop {
            let next = this.update(cx, |jobs, cx| {
                let next = jobs.queue.pop_front();
                match &next {
                    Some((_, file)) => jobs.current = file_name(file),
                    None => jobs.working = false,
                }
                cx.notify();
                next
            });
            let Ok(Some((paths, file))) = next else {
                return;
            };
            let config = paths.config_path();
            let result = cx.background_spawn(async move { import(&paths, &file) }).await;
            if this.update(cx, |jobs, cx| jobs.finished(result, &config, cx)).is_err() {
                return;
            }
        })
        .detach();
    }

    fn finished(&mut self, result: Result<Recording, Failed>, config: &Path, cx: &mut Context<Self>) {
        match result {
            Ok(rec) => {
                let first = self.batch.succeed();
                // Con la ventana abierta, ella la transcribe (con su avance a la
                // vista); si no, la grabadora, como al detener una grabación.
                let window_open = cx.windows().iter().any(|w| w.downcast::<MeetingsView>().is_some());
                if !window_open && atic_core::Config::load(config).auto_transcribe_after_recording {
                    let studio = super::recorder::studio(cx);
                    studio.update(cx, |studio, cx| studio.transcribe_imported(rec.id.clone(), cx));
                }
                cx.emit(Imported { id: rec.id, first });
            }
            Err(failed) => self.batch.fail(failed),
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.batch.cancel(self.queue.len());
        self.queue.clear();
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.batch = Batch::default();
        cx.notify();
    }
}

// --- En la ventana -----------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Veil {
    #[default]
    Hidden,
    /// Hay archivos encima; `audio`: alguno se puede importar.
    Over { audio: bool },
    /// Se soltaron o se fueron: se está desvaneciendo.
    Leaving { audio: bool },
}

#[derive(Default)]
pub(super) struct Imports {
    jobs: Option<Entity<ImportJobs>>,
    /// Copia de `ImportJobs::busy`, para preguntarlo sin `cx`.
    busy: bool,
    /// «Ver detalle» de los errores está desplegado.
    detail: bool,
    veil: Veil,
    /// Sube con cada entrada y salida: las animaciones y el temporizador de
    /// salida son de una pasada en particular.
    pass: u64,
}

impl Imports {
    pub(super) fn busy(&self) -> bool {
        self.busy
    }
}

impl MeetingsView {
    fn import_paths(&self) -> Option<Paths> {
        self.source.as_ref().and_then(|s| s.paths()).cloned()
    }

    /// Los datos de prueba no se escriben: ahí no se importa.
    pub(super) fn can_import(&self) -> bool {
        self.import_paths().is_some()
    }

    /// La ventana se engancha a las importaciones de la app: las dibuja y, al
    /// llegar una reunión, relee la lista.
    pub(super) fn install_imports(&mut self, cx: &mut Context<Self>) {
        let jobs = jobs(cx);
        self.imports.busy = jobs.read(cx).busy();
        cx.observe(&jobs, |view, jobs, cx| {
            view.imports.busy = jobs.read(cx).busy();
            cx.notify();
        })
        .detach();
        cx.subscribe(&jobs, |view, _, event: &Imported, cx| view.imported(&event.id, event.first, cx)).detach();
        self.imports.jobs = Some(jobs);
    }

    pub(super) fn import_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let (Some(paths), Some(jobs)) = (self.import_paths(), self.imports.jobs.clone()) else {
            return;
        };
        // Lo importado tiene que verse: una búsqueda a medias lo escondería.
        if files.iter().any(|p| is_audio(p)) {
            self.clear_search_text(cx);
        }
        self.imports.detail = false;
        jobs.update(cx, |jobs, cx| jobs.add(&paths, files, cx));
        self.imports.busy = jobs.read(cx).busy();
        cx.notify();
    }

    fn imported(&mut self, id: &str, first: bool, cx: &mut Context<Self>) {
        let select = should_select(first, self.audio_playing(), self.ops.editing_title());
        self.reload_in_place(cx);
        if select {
            if let Some(ix) = self.index_of(id) {
                self.select(ix, cx);
                self.reveal_row(ix, true);
            }
        }
        // Lo mismo que al terminar de grabar, pero esperando su turno.
        let auto = self.import_paths().is_some_and(|p| atic_core::Config::load(&p.config_path()).auto_transcribe_after_recording);
        if auto && self.studio.read(cx).job(id).is_none() {
            self.start_transcribe_auto(id.to_string(), cx);
        }
    }

    /// Relee la lista sin mover la pestaña ni el scroll de lo que se está
    /// viendo, aunque haya cambiado de lugar.
    pub(super) fn reload_in_place(&mut self, cx: &mut Context<Self>) {
        let before = self.detail.as_ref().map(|d| (d.id.clone(), self.tab, self.detail_scroll.offset()));
        self.reload(cx);
        if let Some((id, tab, offset)) = before {
            if self.detail.as_ref().is_some_and(|d| d.id == id) {
                self.tab = tab;
                self.detail_scroll.set_offset(offset);
            }
        }
    }

    /// «Importar audio…»: el selector de archivos del sistema.
    pub(super) fn pick_audio(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("pill.meetings.import.prompt").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(files))) = picked.await else {
                return;
            };
            let _ = this.update(cx, |v, cx| v.import_files(files, cx));
        })
        .detach();
    }

    // --- Soltar archivos -----------------------------------------------------------

    /// Escucha archivos arrastrados sobre el cuerpo de la ventana.
    pub(super) fn drop_target(el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        el.on_drag_move::<ExternalPaths>(cx.listener(|v, event: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
            if !v.can_import() || v.settings.is_some() {
                return;
            }
            let audio = event.drag(cx).paths().iter().any(|p| is_audio(p));
            v.veil_to(Veil::Over { audio }, cx);
        }))
        .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
            if !v.can_import() || v.settings.is_some() {
                return;
            }
            v.veil_leave(cx);
            v.import_files(paths.paths().to_vec(), cx);
        }))
    }

    fn veil_to(&mut self, veil: Veil, cx: &mut Context<Self>) {
        if self.imports.veil != veil {
            self.imports.veil = veil;
            self.imports.pass += 1;
            cx.notify();
        }
    }

    fn veil_leave(&mut self, cx: &mut Context<Self>) {
        let Veil::Over { audio } = self.imports.veil else {
            return;
        };
        self.veil_to(Veil::Leaving { audio }, cx);
        let pass = self.imports.pass;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(hover::LEAVE).await;
            let _ = this.update(cx, |v, cx| {
                if v.imports.pass == pass {
                    v.imports.veil = Veil::Hidden;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// El velo sobre la lista mientras hay archivos encima. Lleva también el
    /// oído para cuando se van sin soltar (GPUI solo avisa con un
    /// `FileDropEvent::Exited` a nivel de ventana).
    pub(super) fn drop_veil(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.can_import() {
            return None;
        }
        let view = cx.entity().downgrade();
        let ear = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &FileDropEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && matches!(event, FileDropEvent::Exited) {
                        let _ = view.update(cx, |v, cx| v.veil_leave(cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();
        let (audio, entering) = match self.imports.veil {
            Veil::Hidden => return Some(ear.into_any_element()),
            Veil::Over { audio } => (audio, true),
            Veil::Leaving { audio } => (audio, false),
        };
        let (title, hint) = if audio {
            (t("pill.meetings.import.drop"), t("pill.meetings.import.dropHint"))
        } else {
            (t("pill.meetings.import.notAudioTitle"), t("pill.meetings.import.onlyThese"))
        };
        let duration = if entering { hover::ENTER } else { hover::LEAVE };
        let veil = div()
            .absolute()
            .inset_0()
            .rounded(px(super::panel_radius()))
            // En el vidrio, casi opaco: si no, la lista se lee a través del aviso.
            .bg(crate::theme::cover_bg(hsla(SURFACE_ON).opacity(0.96)))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                svg()
                    .path("icons/import.svg")
                    .size(px(22.))
                    .mb(px(4.))
                    .text_color(hsla(if audio { TEXT } else { MUTED })),
            )
            .child(div().type_style(type_scale::TITLE_SMALL).child(title))
            .child(div().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(hint))
            .child(div().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(kinds()))
            .child(ear)
            .with_animation(
                ElementId::NamedInteger("import-veil".into(), self.imports.pass),
                Animation::new(duration).with_easing(gpui::ease_out_quint()),
                move |el, t| el.opacity(if entering { t } else { 1.0 - t }),
            );
        Some(veil.into_any_element())
    }

    // --- Filas -------------------------------------------------------------------

    /// La tanda de importación, en una sola tarjeta arriba de la lista.
    pub(super) fn import_rows(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let jobs = self.imports.jobs.as_ref()?.read(cx);
        let card = jobs.batch.card();
        if card == Card::Hidden {
            return None;
        }
        let current = jobs.current.clone();
        let waiting = !jobs.queue.is_empty();
        let failures = match card {
            Card::Errors { .. } if self.imports.detail => jobs.batch.failures.clone(),
            _ => Vec::new(),
        };

        // Expressive: como una fila de la lista (radio M), en el escalón de
        // superficie de arriba en vez de una opacidad suelta.
        let surface = div().flex().flex_col().gap(px(6.)).pl(px(12.)).pr(px(8.)).py(px(8.)).map(|el| {
            match crate::theme::expressive() {
                Some(t) => el.rounded(gpui_m3::theme::corner::M).bg(t.control),
                None => el.rounded(px(R_ITEM)).bg(hsla(SURFACE_ON).opacity(0.5)),
            }
        });
        let title = |text: String| div().flex_1().min_w_0().type_style(type_scale::TITLE_SMALL).child(text);
        let row = || div().flex().items_center().gap(px(8.));
        let close = |cx: &mut Context<Self>| {
            super::close_button(
                "import-close",
                t("page.common.close"),
                cx.listener(|v, _: &ClickEvent, _, cx| {
                    if let Some(jobs) = v.imports.jobs.clone() {
                        jobs.update(cx, |jobs, cx| jobs.dismiss(cx));
                    }
                }),
            )
        };

        let content = match card {
            Card::Hidden => return None,
            Card::Importing { at, of, cancelling } => {
                let label = if cancelling {
                    t("pill.meetings.import.cancelling").to_string()
                } else if of > 1 {
                    tf("pill.meetings.import.importingOf", &[("at", &at), ("of", &of)])
                } else {
                    t("pill.meetings.import.importing").to_string()
                };
                let mut head = row().min_h(px(32.)).child(title(label));
                if waiting {
                    head = head.child(
                        gpui_m3::Button::new("import-cancel", t("pill.meetings.import.cancel"))
                            .text()
                            .size(gpui_m3::ButtonSize::Small)
                            .on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                                if let Some(jobs) = v.imports.jobs.clone() {
                                    jobs.update(cx, |jobs, cx| jobs.cancel(cx));
                                }
                            })),
                    );
                } else if of == 1 {
                    head = head.child(super::actions::pulse_dot(super::AMBER));
                }
                let mut content = surface.child(head).child(
                    div().truncate().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(current),
                );
                if of > 1 {
                    let fraction = (at - 1) as f32 / of as f32;
                    content = content.child(gpui_m3::LinearProgress::new("import-progress", fraction).height(px(4.)));
                }
                content
            }
            Card::Done(count) => {
                let label = if count == 1 {
                    t("pill.meetings.import.doneOne").to_string()
                } else {
                    tf("pill.meetings.import.done", &[("n", &count)])
                };
                surface.child(row().child(title(label)).child(close(cx)))
            }
            Card::Error(message) => surface.child(
                row()
                    .items_start()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pt(px(5.))
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(hsla(RED))
                            .child(message),
                    )
                    .child(close(cx)),
            ),
            Card::Errors { failed, of } => {
                let key = if failed == 1 { "pill.meetings.import.failedOne" } else { "pill.meetings.import.failed" };
                let toggle = if self.imports.detail { "pill.meetings.import.hideDetail" } else { "pill.meetings.import.showDetail" };
                let mut content = surface
                    .child(row().child(title(tf(key, &[("n", &failed), ("of", &of)])).text_color(hsla(RED))).child(close(cx)))
                    .child(
                        div().flex().child(
                            gpui_m3::Button::new("import-detail", t(toggle))
                                .text()
                                .size(gpui_m3::ButtonSize::Small)
                                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                                    v.imports.detail = !v.imports.detail;
                                    cx.notify();
                                })),
                        ),
                    );
                if self.imports.detail {
                    let list = div()
                        .id("import-errors")
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .children(failures.into_iter().map(|failed| {
                            div()
                                .flex_none()
                                .flex()
                                .flex_col()
                                .child(div().truncate().type_style(type_scale::LABEL_MEDIUM).child(failed.name))
                                .child(div().type_style(type_scale::BODY_SMALL).text_color(hsla(MUTED)).child(failed.reason))
                        }));
                    content = content.child(list);
                }
                content
            }
        };
        Some(div().flex_none().px(px(8.)).pt(px(8.)).child(content).into_any_element())
    }

    /// «Importar audio…» bajo la invitación de la lista vacía.
    pub(super) fn import_link(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.can_import() {
            return None;
        }
        // Con estilo, un botón de texto de M3 (su capa de estado y su foco).
        if crate::theme::styled().is_some() {
            return Some(
                div()
                    .flex_none()
                    .pt(px(10.))
                    .flex()
                    .justify_center()
                    .child(
                        gpui_m3::Button::new("import-link", t("pill.meetings.import.importAudio"))
                            .text()
                            .icon("icons/import.svg")
                            .size(gpui_m3::ButtonSize::Small)
                            .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.pick_audio(cx))),
                    )
                    .into_any_element(),
            );
        }
        Some(
            div()
                .flex_none()
                .pt(px(10.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("import-link")
                        .h(px(28.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .rounded(px(14.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.pick_audio(cx)))
                        .child(svg().path("icons/import.svg").size(px(13.)).text_color(hsla(MUTED)))
                        .child(t("pill.meetings.import.importAudio"))
                        .fx("import-link", |el, h| {
                            el.bg(h.mix(hsla(TEXT).opacity(0.0), hsla(TEXT).opacity(0.08)))
                                .text_color(h.mix(hsla(MUTED), hsla(TEXT)))
                        }),
                )
                .into_any_element(),
        )
    }

    /// El botón redondo junto al buscador.
    pub(super) fn import_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.can_import().then(|| {
            super::icon_button(
                "meetings-import",
                "icons/import.svg",
                t("pill.meetings.import.importAudio"),
                false,
                cx.listener(|v, _: &ClickEvent, _, cx| v.pick_audio(cx)),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-import-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_tone(path: &Path, secs: u32) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for n in 0..16_000 * secs {
            let s = (n as f32 * 440.0 * std::f32::consts::TAU / 16_000.0).sin();
            writer.write_sample((s * 8_000.0) as i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn reconoce_audio_por_extension() {
        assert!(is_audio(Path::new("a/Reunión.MP3")));
        assert!(is_audio(Path::new("x.flac")));
        assert!(is_audio(Path::new("x.m4a")));
        for ext in [
            "opus", "OGG", "oga", "aac", "webm", "weba", "amr", "aiff", "aif", "aifc", "wma", "caf", "3gp", "3g2", "qta", "QTA", "m4b", "mka",
            "mp4", "MOV", "m4v", "mkv", "avi", "wmv", "flv", "mpg", "mpeg", "MTS", "m2ts", "mxf",
        ] {
            assert!(is_audio(Path::new(&format!("nota.{ext}"))), "{ext}");
        }
        assert!(!is_audio(Path::new("x.png")));
        assert!(!is_audio(Path::new("notas.txt")));
        // `.ts` es TypeScript casi siempre, no video de una cámara.
        assert!(!is_audio(Path::new("main.ts")));
        assert!(!is_audio(Path::new("sin_extension")));
    }

    fn failed(name: &str) -> Failed {
        Failed { name: name.into(), reason: "motivo".into(), message: format!("No se pudo importar «{name}»") }
    }

    #[test]
    fn la_tanda_cuenta_avance_y_suma_lo_que_llega_despues() {
        let mut batch = Batch::default();
        batch.add(3, Vec::new());
        assert_eq!(batch.card(), Card::Importing { at: 1, of: 3, cancelling: false });
        assert!(batch.succeed());
        batch.add(2, Vec::new());
        assert_eq!(batch.card(), Card::Importing { at: 2, of: 5, cancelling: false });
        for _ in 0..4 {
            assert!(!batch.succeed());
        }
        assert_eq!(batch.card(), Card::Done(5));
        // Terminada, lo siguiente es otra tanda (y vuelve a haber «primera»).
        batch.add(1, Vec::new());
        assert_eq!(batch.card(), Card::Importing { at: 1, of: 1, cancelling: false });
        assert!(batch.succeed());
        // Con un solo archivo no hay resumen.
        assert_eq!(batch.card(), Card::Hidden);
    }

    #[test]
    fn la_tanda_resume_sus_errores() {
        let mut batch = Batch::default();
        batch.add(0, vec![failed("notas.txt")]);
        assert_eq!(batch.card(), Card::Error("No se pudo importar «notas.txt»".into()));
        assert!(!batch.running());

        batch.add(4, vec![failed("foto.png")]);
        assert_eq!(batch.card(), Card::Importing { at: 1, of: 4, cancelling: false });
        batch.fail(failed("roto.mp3"));
        batch.succeed();
        batch.succeed();
        batch.succeed();
        assert_eq!(batch.card(), Card::Errors { failed: 2, of: 5 });
        assert_eq!(batch.failures.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["foto.png", "roto.mp3"]);
    }

    #[test]
    fn cancelar_termina_el_actual_y_descarta_el_resto() {
        let mut batch = Batch::default();
        batch.add(12, Vec::new());
        batch.succeed();
        batch.succeed();
        batch.cancel(9);
        assert_eq!(batch.card(), Card::Importing { at: 3, of: 3, cancelling: true });
        batch.succeed();
        assert_eq!(batch.card(), Card::Done(3));
    }

    #[test]
    fn elige_solo_la_primera_y_sin_interrumpir() {
        assert!(should_select(true, false, false));
        assert!(!should_select(false, false, false));
        assert!(!should_select(true, true, false));
        assert!(!should_select(true, false, true));
    }

    #[test]
    fn el_titulo_es_el_nombre_sin_extension() {
        assert_eq!(title_for(Path::new("C:/x/Llamada con Ana.m4a")).as_deref(), Some("Llamada con Ana"));
        assert_eq!(title_for(Path::new("x/   .mp3")), None);
    }

    #[test]
    fn importa_un_wav_como_reunion_nueva() {
        let dir = scratch("ok");
        let src = dir.join("Llamada de prueba.wav");
        write_tone(&src, 2);
        let recordings = dir.join("recordings");
        let db = Db::open(&dir.join("atic.db3")).unwrap();

        let rec = import_into(&src, &recordings, &db).unwrap();
        assert_eq!(rec.title, "Llamada de prueba");
        assert_eq!(rec.duration_secs, 2);
        assert_eq!(rec.status, RecordingStatus::Recorded);
        assert_eq!(rec.mic_path.as_deref(), Some("mic.wav"));
        assert!(recordings.join(&rec.id).join("mic.wav").is_file());
        // La fecha es la del archivo, no la de hoy a la fuerza.
        assert_eq!(rec.started_at, started_at(&src));

        let listed = db.list_recordings().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, rec.id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn un_archivo_roto_no_deja_rastro() {
        let dir = scratch("roto");
        let src = dir.join("roto.mp3");
        std::fs::write(&src, b"esto no es un mp3").unwrap();
        let recordings = dir.join("recordings");
        let db = Db::open(&dir.join("atic.db3")).unwrap();

        let error = import_into(&src, &recordings, &db).unwrap_err();
        assert!(error.contains("roto.mp3"), "{error}");
        assert!(db.list_recordings().unwrap().is_empty());
        let left = std::fs::read_dir(&recordings).map(|d| d.count()).unwrap_or(0);
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn have_ffmpeg() -> bool {
        ffmpeg_candidates().iter().any(|p| {
            std::process::Command::new(p)
                .arg("-version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    /// Una nota de voz del iPhone (`.qta`, QuickTime con AAC): la abre `ffmpeg` o `afconvert`.
    #[test]
    fn importa_una_nota_de_voz_qta() {
        if !have_ffmpeg() {
            eprintln!("sin ffmpeg: se omite");
            return;
        }
        let dir = scratch("qta");
        let wav = dir.join("tono.wav");
        write_tone(&wav, 2);
        let src = dir.join("Nota de voz.qta");
        let made = ffmpeg_candidates().iter().any(|p| {
            std::process::Command::new(p)
                .args(["-y", "-v", "error", "-i"])
                .arg(&wav)
                .args(["-c:a", "aac", "-f", "mov"])
                .arg(&src)
                .status()
                .is_ok_and(|s| s.success())
        });
        assert!(made, "ffmpeg no armó el .qta");
        let recordings = dir.join("recordings");
        let db = Db::open(&dir.join("atic.db3")).unwrap();
        let rec = import_into(&src, &recordings, &db).unwrap();
        assert_eq!(rec.duration_secs, 2);
        assert!(recordings.join(&rec.id).join("mic.wav").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn importa_un_ogg_opus_como_el_de_whatsapp() {
        if !have_ffmpeg() {
            eprintln!("sin ffmpeg: se omite");
            return;
        }
        let dir = scratch("opus");
        let wav = dir.join("tono.wav");
        write_tone(&wav, 2);
        let src = dir.join("PTT-voz.opus");
        let made = ffmpeg_candidates().iter().any(|p| {
            std::process::Command::new(p)
                .args(["-y", "-v", "error", "-i"])
                .arg(&wav)
                .args(["-c:a", "libopus", "-f", "ogg"])
                .arg(&src)
                .status()
                .is_ok_and(|s| s.success())
        });
        if !made {
            eprintln!("ffmpeg sin libopus: se omite");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let recordings = dir.join("recordings");
        let db = Db::open(&dir.join("atic.db3")).unwrap();
        let rec = import_into(&src, &recordings, &db).unwrap();
        assert_eq!(rec.duration_secs, 2);
        let folder = recordings.join(&rec.id);
        assert!(folder.join("mic.wav").is_file());
        assert!(!folder.join("mic.convert.wav").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
