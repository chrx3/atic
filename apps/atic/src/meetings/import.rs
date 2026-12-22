//! Importar audio de afuera como reunión nueva: soltando archivos en la
//! ventana o con «Importar audio…».
//!
//! Cada archivo se convierte a `mic.wav` mono 16 kHz en su carpeta y queda en
//! la base como `recorded`, igual que una grabación propia: de ahí en adelante
//! se transcribe y resume con el mismo flujo. Portado de `import.rs` de Atic;
//! la conversión (`atic_transcribe::import_audio_to_wav`) va en un hilo.
//!
//! El velo de «Suelta para importar» se funde al entrar y al salir con
//! animaciones de una vez: quieto no pide cuadros.

use std::path::{Path, PathBuf};

use atic_core::{Db, Recording, RecordingStatus};
use chrono::{DateTime, Utc};
use gpui::{
    canvas, div, prelude::*, px, svg, Animation, AnimationExt, AnyElement, ClickEvent, Context,
    DispatchPhase, ElementId, ExternalPaths, FileDropEvent, FontWeight, PathPromptOptions,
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
pub(super) fn import_into(src: &Path, recordings_dir: &Path, db: &Db) -> Result<Recording, String> {
    import_as(src, recordings_dir, db, title_for(src), started_at(src))
}

/// Lo mismo, con el título y la hora que se sepan por otro lado (una reunión
/// del celular trae los suyos).
pub(super) fn import_as(src: &Path, recordings_dir: &Path, db: &Db, title: Option<String>, started: DateTime<Utc>) -> Result<Recording, String> {
    let name = file_name(src);
    if !src.is_file() {
        return Err(tf("pill.meetings.import.notFound", &[("name", &name)]));
    }
    let mut rec = Recording::new(started);
    rec.added_at = Some(Utc::now());
    if let Some(title) = title {
        rec.title = title;
    }
    let dir = recordings_dir.join(&rec.id);
    std::fs::create_dir_all(&dir).map_err(|e| tf("pill.meetings.import.mkdirFailed", &[("error", &e)]))?;
    let undo = |error: String| {
        let _ = std::fs::remove_dir_all(&dir);
        error
    };
    let secs = convert_to_wav(src, &dir.join("mic.wav"))
        .map_err(|e| undo(tf("pill.meetings.import.importFailed", &[("name", &name), ("error", &e)])))?;
    rec.duration_secs = secs.max(0);
    rec.mic_path = Some("mic.wav".into());
    rec.system_path = None;
    rec.status = RecordingStatus::Recorded;
    db.insert_recording(&rec)
        .map_err(|e| undo(tf("pill.meetings.import.saveFailed", &[("name", &name), ("error", &e)])))?;
    Ok(rec)
}

fn import(paths: &Paths, src: &Path) -> Result<Recording, String> {
    let db = paths.db().map_err(|e| tf("pill.meetings.import.dbFailed", &[("error", &e)]))?;
    import_into(src, &paths.recordings_dir(), &db)
}

// --- Estado ------------------------------------------------------------------------

/// Un archivo que se está convirtiendo.
struct Pending {
    key: u64,
    title: String,
}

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
    pending: Vec<Pending>,
    error: Option<String>,
    next: u64,
    veil: Veil,
    /// Sube con cada entrada y salida: las animaciones y el temporizador de
    /// salida son de una pasada en particular.
    pass: u64,
}

impl Imports {
    pub(super) fn busy(&self) -> bool {
        !self.pending.is_empty()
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

    /// Importa los archivos de a uno, en orden, fuera del hilo de UI.
    pub(super) fn import_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(paths) = self.import_paths() else {
            return;
        };
        let (audio, other): (Vec<_>, Vec<_>) = files.into_iter().partition(|p| is_audio(p));
        self.imports.error = other
            .first()
            .map(|p| tf("pill.meetings.import.notAudio", &[("name", &file_name(p)), ("kinds", &kinds())]));
        if audio.is_empty() {
            cx.notify();
            return;
        }
        // Lo importado tiene que verse: una búsqueda a medias lo escondería.
        self.clear_search_text(cx);
        let mut jobs = Vec::with_capacity(audio.len());
        for file in audio {
            let key = self.imports.next;
            self.imports.next += 1;
            self.imports.pending.push(Pending {
                key,
                title: title_for(&file).unwrap_or_else(|| file_name(&file)),
            });
            jobs.push((key, file));
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            for (key, file) in jobs {
                let paths = paths.clone();
                let result = cx.background_spawn(async move { import(&paths, &file) }).await;
                if this.update(cx, |v, cx| v.import_done(key, result, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn import_done(&mut self, key: u64, result: Result<Recording, String>, cx: &mut Context<Self>) {
        self.imports.pending.retain(|p| p.key != key);
        match result {
            Ok(rec) => {
                self.reload(cx);
                // Se elige y, si así está configurado, se transcribe al tiro:
                // lo mismo que al terminar de grabar.
                self.after_recording(&rec.id, cx);
                if let Some(ix) = self.items.iter().position(|r| r.id == rec.id) {
                    self.reveal_row(ix, true);
                }
            }
            Err(error) => self.imports.error = Some(error),
        }
        cx.notify();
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

    /// Lo que se está importando y el último error, arriba de la lista.
    pub(super) fn import_rows(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.imports.pending.is_empty() && self.imports.error.is_none() {
            return None;
        }
        let mut column = div().flex_none().px(px(8.)).pt(px(8.)).flex().flex_col().gap(px(2.));
        for pending in &self.imports.pending {
            column = column.child(
                div()
                    .px(px(12.))
                    .py(px(11.))
                    // Expressive: como una fila de la lista (radio M), en el escalón de
                    // superficie de arriba en vez de una opacidad suelta.
                    .map(|el| match crate::theme::expressive() {
                        Some(t) => el.rounded(gpui_m3::theme::corner::M).bg(t.control),
                        None => el.rounded(px(R_ITEM)).bg(hsla(SURFACE_ON).opacity(0.5)),
                    })
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .truncate()
                            .type_style(type_scale::TITLE_SMALL)
                            .child(pending.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(hsla(MUTED))
                            .child(t("pill.meetings.import.importing"))
                            .child(div().flex_1())
                            .child(super::actions::pulse_dot(super::AMBER)),
                    ),
            );
        }
        if let Some(error) = &self.imports.error {
            column = column.child(
                div()
                    .pl(px(12.))
                    .pr(px(4.))
                    .py(px(4.))
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pt(px(5.))
                            .type_style(type_scale::BODY_SMALL)
                            .text_color(hsla(RED))
                            .child(error.clone()),
                    )
                    .child(super::close_button(
                        "import-error-close",
                        t("page.common.close"),
                        cx.listener(|v, _: &ClickEvent, _, cx| {
                            v.imports.error = None;
                            cx.notify();
                        }),
                    )),
            );
        }
        Some(column.into_any_element())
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
