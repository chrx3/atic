//! Lo que Atic hace al arrancar y, con `native_pill`, le toca a la pill:
//! reparar grabaciones que quedaron a medio transcribir o resumir, borrar las
//! grabaciones y capturas viejas según Ajustes, y comprimir a FLAC el audio de
//! las reuniones. En un hilo aparte: toca el disco y la base.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use atic_core::{housekeeping, AppDirs, Config, Db, MutexExt, Recording, RecordingStatus};
use atic_transcribe::track::{compress, track_path, TrackReader};
use chrono::{DateTime, Local, Utc};

use crate::i18n::{t, tf};

pub fn spawn() {
    let started = std::thread::Builder::new()
        .name("orden-al-arrancar".into())
        .spawn(run);
    if let Err(error) = started {
        tracing::warn!(%error, "no arrancó el orden al iniciar");
    }
}

fn run() {
    let Ok(dirs) = AppDirs::new() else {
        return;
    };
    let config = Config::load(&dirs.config_path());
    // Sin la pill nativa, el dueño de las grabaciones es la app de Tauri.
    if !config.native_pill {
        return;
    }
    // Las carpetas que se saltaron por recién escritas: se miran de nuevo al final.
    let mut skipped = Vec::new();
    match Db::open(&dirs.db_path()) {
        Ok(db) => {
            skipped = recover_cut_recordings(&db, &dirs.recordings_dir(), SystemTime::now());
            housekeeping::recover_orphaned_statuses(&db, &dirs);
            housekeeping::run_auto_cleanup(&db, &dirs, &config);
        }
        Err(error) => tracing::warn!(%error, "no se abrió la base para el orden al iniciar"),
    }
    let result = atic_capture::retention::cleanup_captures(
        &dirs.captures_dir(),
        config.capture_retention_hours,
        std::time::SystemTime::now(),
    );
    if result.deleted > 0 || !result.errors.is_empty() {
        tracing::info!(
            deleted = result.deleted,
            errors = result.errors.len(),
            "limpieza automática de capturas"
        );
    }
    // Al reabrir Atic justo después de una caída, el audio todavía es "reciente".
    if !skipped.is_empty() {
        std::thread::sleep(SETTLED + Duration::from_secs(5));
        match Db::open(&dirs.db_path()) {
            Ok(db) => recover_skipped(&db, &dirs.recordings_dir(), &skipped, SystemTime::now()),
            Err(error) => tracing::warn!(%error, "no se abrió la base para recuperar grabaciones"),
        }
    }
    compress_recordings(&dirs);
}

/// Desde cuándo se comprime el audio de una reunión sin transcribir.
const UNTRANSCRIBED_DAYS: i64 = 1;

/// Comprime lo que quedó pendiente de las reuniones que ya no se están
/// trabajando. Las transcritas, al tiro; el resto, al día de grabadas.
fn compress_recordings(dirs: &AppDirs) {
    let config = dirs.config_path();
    if !Config::load(&config).compress_storage {
        return;
    }
    let recordings = match Db::open(&dirs.db_path()).and_then(|db| db.list_recordings()) {
        Ok(recordings) => recordings,
        Err(error) => {
            tracing::warn!(%error, "no se pudo revisar qué audio comprimir");
            return;
        }
    };
    let now = Utc::now();
    for rec in recordings {
        if ready_to_compress(&rec, now) {
            compress_tracks(&dirs.recording_dir(&rec.id), &config);
        }
    }
}

fn ready_to_compress(rec: &Recording, now: DateTime<Utc>) -> bool {
    match rec.status {
        RecordingStatus::Transcribed | RecordingStatus::Summarized => true,
        RecordingStatus::Recorded | RecordingStatus::Error => {
            now - rec.started_at > chrono::Duration::days(UNTRANSCRIBED_DAYS)
        }
        RecordingStatus::Transcribing | RecordingStatus::Summarizing => false,
    }
}

/// Recién transcrita una reunión: comprime su audio en otro hilo.
pub(crate) fn compress_soon(dir: PathBuf, config: PathBuf) {
    let started = std::thread::Builder::new()
        .name("comprimir-audio".into())
        .spawn(move || compress_tracks(&dir, &config));
    if let Err(error) = started {
        tracing::warn!(%error, "no arrancó la compresión del audio");
    }
}

/// Una pista a la vez en este proceso: cada una ocupa un núcleo y el disco.
static COMPRESSING: Mutex<()> = Mutex::new(());

/// Alguien está usando las pistas (transcripción, copia o traspaso): se corta y
/// se vuelve a intentar después.
fn tracks_in_use() -> bool {
    housekeeping::tracks_held() || crate::migrate::busy() || crate::backup::working()
}

fn compress_tracks(dir: &Path, config: &Path) {
    for stem in ["mic", "system"] {
        loop {
            while tracks_in_use() {
                std::thread::sleep(Duration::from_secs(30));
            }
            let _one = COMPRESSING.lock_or_recover();
            // Se pudo apagar mientras se esperaba.
            if !Config::load(config).compress_storage {
                return;
            }
            let Some(wav) = track_path(dir, stem).filter(|path| path.extension().is_some_and(|ext| ext == "wav"))
            else {
                break;
            };
            let Some(_turn) = housekeeping::compress_turn() else {
                continue;
            };
            match compress(&wav, &|| !tracks_in_use()) {
                Ok(Some(done)) => {
                    tracing::info!(path = %done.path.display(), before = done.before, after = done.after, "audio comprimido");
                }
                // Cortada porque la pidieron: después.
                Ok(None) if tracks_in_use() => continue,
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, path = %wav.display(), "no se pudo comprimir el audio"),
            }
            break;
        }
    }
}

/// Lo que se escribió hace menos que esto puede ser de un trabajo en curso
/// (una reunión del celular que se importa al arrancar), no de una caída.
const SETTLED: Duration = Duration::from_secs(120);

/// Largo y fecha de cada pista, en cualquiera de sus formatos, si existe.
type TrackStamps = [Option<(u64, Option<SystemTime>)>; 4];

fn track_stamps(dir: &Path) -> TrackStamps {
    ["mic.wav", "system.wav", "mic.flac", "system.flac"]
        .map(|name| std::fs::metadata(dir.join(name)).ok().map(|meta| (meta.len(), meta.modified().ok())))
}

/// ¿Alguna pista se escribió hace poco? Basta una: en Windows la del sistema no
/// crece en silencio, y recuperar solo esa dejaría fuera la del micrófono.
fn recently_written(stamps: &TrackStamps, now: SystemTime) -> bool {
    stamps.iter().flatten().any(|(_, modified)| {
        modified
            .and_then(|at| now.duration_since(at).ok())
            .is_none_or(|age| age < SETTLED)
    })
}

/// Las grabaciones que ya tienen fila.
fn known_recordings(db: &Db) -> Option<HashSet<String>> {
    match db.list_recordings() {
        Ok(recs) => Some(recs.into_iter().map(|r| r.id).collect()),
        Err(error) => {
            tracing::warn!(%error, "no se pudieron revisar las grabaciones cortadas");
            None
        }
    }
}

/// Las grabaciones que la app no alcanzó a cerrar: la fila en la base se
/// escribe al detener, así que si la pill se cae grabando queda la carpeta con
/// el audio y nada en Reuniones. Se les corrige el encabezado del WAV y entran
/// a la lista, para transcribirlas como cualquier otra.
///
/// Devuelve las que no se tocaron por recién escritas, con cómo estaban.
fn recover_cut_recordings(db: &Db, recordings: &Path, now: SystemTime) -> Vec<(String, TrackStamps)> {
    let mut skipped = Vec::new();
    let Some(known) = known_recordings(db) else {
        return skipped;
    };
    let Ok(entries) = std::fs::read_dir(recordings) else {
        return skipped;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some(id) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if known.contains(&id) || !dir.is_dir() {
            continue;
        }
        let stamps = track_stamps(&dir);
        if recently_written(&stamps, now) {
            skipped.push((id, stamps));
            continue;
        }
        recover(db, &dir, id, now);
    }
    skipped
}

/// La segunda pasada, solo sobre lo que la primera dejó por reciente: nunca una
/// grabación que empezó después, ni una cuyas pistas cambiaron desde entonces
/// (alguien la está escribiendo).
fn recover_skipped(db: &Db, recordings: &Path, skipped: &[(String, TrackStamps)], now: SystemTime) {
    let Some(known) = known_recordings(db) else {
        return;
    };
    for (id, before) in skipped {
        let dir = recordings.join(id);
        if known.contains(id) || track_stamps(&dir) != *before {
            continue;
        }
        recover(db, &dir, id.clone(), now);
    }
}

// La lista de Reuniones se relee al abrir o activar su ventana: desde este hilo
// no hay cómo avisarle.
fn recover(db: &Db, dir: &Path, id: String, now: SystemTime) {
    let Some(rec) = cut_recording(dir, id, now) else {
        return;
    };
    match db.insert_recording(&rec) {
        Ok(()) => tracing::info!(id = %rec.id, secs = rec.duration_secs, "grabación cortada recuperada"),
        Err(error) => tracing::warn!(%error, id = %rec.id, "no se pudo recuperar la grabación cortada"),
    }
}

/// La fila de una carpeta sin fila, si tiene alguna pista con audio y ninguna
/// se está escribiendo.
fn cut_recording(dir: &Path, id: String, now: SystemTime) -> Option<Recording> {
    if recently_written(&track_stamps(dir), now) {
        return None;
    }
    let mut secs = 0.0f64;
    let mut created: Option<SystemTime> = None;
    let mut track = |stem: &str| -> bool {
        let Some(path) = track_path(dir, stem) else {
            return false;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        let wav = path.extension().is_some_and(|ext| ext == "wav");
        if wav {
            if let Err(error) = atic_audio::repair_wav_header(&path) {
                tracing::warn!(%error, path = %path.display(), "no se pudo reparar el WAV cortado");
                return false;
            }
        }
        let Ok(reader) = TrackReader::open(&path) else {
            return false;
        };
        let (frames, rate) = (reader.frames(), reader.sample_rate());
        if frames == 0 || rate == 0 {
            return false;
        }
        let length = frames as f64 / f64::from(rate);
        secs = secs.max(length);
        // El WAV se crea al empezar a grabar: es la hora de inicio. Al comprimirlo
        // se conserva la fecha de modificación, no la de creación.
        let from_end = || meta.modified().ok().map(|m| m - Duration::from_secs_f64(length));
        let born = if wav { meta.created().ok().or_else(from_end) } else { from_end() };
        created = match (created, born) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        true
    };
    let mic = track("mic");
    let system = track("system");
    if !mic && !system {
        return None;
    }
    let started_at: DateTime<Utc> = created.map(DateTime::from).unwrap_or_else(Utc::now);
    let when = started_at.with_timezone(&Local).format("%Y-%m-%d %H:%M");
    Some(Recording {
        id,
        title: format!("{} {}", tf("pill.meetings.recorder.defaultTitle", &[("when", &when)]), t("pill.meetings.recoveredTag")),
        started_at,
        duration_secs: secs.round() as i64,
        mic_path: mic.then(|| "mic.wav".into()),
        system_path: system.then(|| "system.wav".into()),
        status: RecordingStatus::Recorded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(path: &Path, frames: usize) {
        let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for _ in 0..frames {
            writer.write_sample(0.1f32).unwrap();
        }
        writer.finalize().unwrap();
        // Como si la app se hubiera caído: el encabezado dice largo 0.
        let mut bytes = std::fs::read(path).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap();
        bytes[data + 4..data + 8].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(path, &bytes).unwrap();
    }

    #[test]
    fn recupera_la_grabacion_que_no_se_cerro() {
        let dir = std::env::temp_dir().join(format!("atic-cortada-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mic = dir.join("mic.wav");
        wav(&mic, 32_000);
        // Recién escrita puede ser un trabajo en curso: no se toca.
        assert!(cut_recording(&dir, "r1".into(), SystemTime::now()).is_none());
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options().write(true).open(&mic).unwrap().set_modified(old).unwrap();
        let rec = cut_recording(&dir, "r1".into(), SystemTime::now()).expect("la recupera");
        assert_eq!(rec.duration_secs, 2);
        assert_eq!(rec.mic_path.as_deref(), Some("mic.wav"));
        assert_eq!(rec.system_path, None);
        assert_eq!(rec.status, RecordingStatus::Recorded);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recupera_una_que_quedo_comprimida_y_sin_fila() {
        let dir = std::env::temp_dir().join(format!("atic-comprimida-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mic = dir.join("mic.wav");
        let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&mic, spec).unwrap();
        for _ in 0..48_000 {
            writer.write_sample(100i16).unwrap();
        }
        writer.finalize().unwrap();
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options().write(true).open(&mic).unwrap().set_modified(old).unwrap();
        assert!(compress(&mic, &|| true).unwrap().is_some());

        let rec = cut_recording(&dir, "r2".into(), SystemTime::now()).expect("la recupera");
        assert_eq!(rec.duration_secs, 3);
        assert_eq!(rec.mic_path.as_deref(), Some("mic.wav"));
        let started = DateTime::<Utc>::from(old - Duration::from_secs(3));
        assert!((rec.started_at - started).num_seconds() == 0, "{} != {started}", rec.started_at);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn se_comprime_lo_transcrito_y_lo_que_ya_tiene_un_dia() {
        let now = Utc::now();
        let mut rec = Recording::new(now);
        for (status, today, later) in [
            (RecordingStatus::Summarized, true, true),
            (RecordingStatus::Transcribed, true, true),
            (RecordingStatus::Recorded, false, true),
            (RecordingStatus::Error, false, true),
            (RecordingStatus::Transcribing, false, false),
        ] {
            rec.status = status;
            assert_eq!(ready_to_compress(&rec, now), today, "{status:?}");
            assert_eq!(ready_to_compress(&rec, now + chrono::Duration::days(2)), later, "{status:?}");
        }
    }

    #[test]
    fn la_segunda_pasada_recupera_solo_lo_que_quedo_quieto() {
        let root = std::env::temp_dir().join(format!("atic-segunda-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let recordings = root.join("recordings");
        for id in ["caida", "en-curso"] {
            std::fs::create_dir_all(recordings.join(id)).unwrap();
            wav(&recordings.join(id).join("mic.wav"), 16_000);
        }
        // Una pista vieja no basta si la otra se acaba de escribir.
        let system = recordings.join("caida").join("system.wav");
        wav(&system, 16_000);
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options().write(true).open(&system).unwrap().set_modified(old).unwrap();

        let db = Db::open(&root.join("atic.db3")).unwrap();
        let skipped = recover_cut_recordings(&db, &recordings, SystemTime::now());
        assert_eq!(skipped.len(), 2);
        assert!(db.list_recordings().unwrap().is_empty());

        // Una siguió creciendo, y entre medio empezó otra grabación.
        wav(&recordings.join("en-curso").join("mic.wav"), 32_000);
        std::fs::create_dir_all(recordings.join("nueva")).unwrap();
        wav(&recordings.join("nueva").join("mic.wav"), 16_000);

        let later = SystemTime::now() + SETTLED + Duration::from_secs(5);
        recover_skipped(&db, &recordings, &skipped, later);
        let found = db.list_recordings().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "caida");
        assert_eq!(found[0].mic_path.as_deref(), Some("mic.wav"));
        assert_eq!(found[0].system_path.as_deref(), Some("system.wav"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
