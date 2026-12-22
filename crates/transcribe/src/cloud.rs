//! Transcripción en la nube (BYOK). Hoy: Groq Whisper.

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use atic_core::{Segment, Speaker, Transcript};
use serde::Deserialize;

use crate::checkpoint::{self, Checkpoint};
use crate::decode::{self, WHISPER_RATE};
use crate::error::{Result, TranscribeError};
use crate::TrackInput;

const GROQ_TRANSCRIPTIONS_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";

/// Default: mejor latencia/precio para dictado y live.
pub const GROQ_DICTATION_MODEL: &str = "whisper-large-v3-turbo";

/// Modelos STT oficiales de Groq (id, etiqueta UI).
pub const GROQ_WHISPER_MODELS: &[(&str, &str)] = &[
    ("whisper-large-v3-turbo", "Whisper Large v3 Turbo (rápido)"),
    ("whisper-large-v3", "Whisper Large v3 (más preciso)"),
];

/// Trozo enviado a Groq: 10 min @ 16 kHz. 16-bit mono ≈ 19 MB (límite free: 25 MB).
const GROQ_CHUNK_SAMPLES: usize = 10 * 60 * WHISPER_RATE as usize;
/// Receta oficial de Groq: ~10 s de solape para no cortar palabras.
const GROQ_OVERLAP_SAMPLES: usize = 10 * WHISPER_RATE as usize;

/// Timeout por request y cuánto esperar ante un 429 antes de rendirse.
#[derive(Clone, Copy)]
struct CallPolicy {
    timeout: Duration,
    max_wait: Duration,
    max_retries: u32,
    /// Reintentos ante un corte de red (o un timeout) antes de responder.
    network_retries: u32,
}

/// Dictado y live: el usuario espera en vivo; mejor fallar pronto.
const DICTATION_CALL: CallPolicy = CallPolicy {
    timeout: Duration::from_secs(60),
    max_wait: Duration::from_secs(5),
    max_retries: 2,
    network_retries: 1,
};

/// Reuniones largas: el cupo de audio por hora (ASPH) del plan free se agota
/// a mitad de la grabación; esperar a que se libere vale más que fallar.
/// Un `retry-after` mayor (cupo diario) no se espera.
const MEETING_CALL: CallPolicy = CallPolicy {
    timeout: Duration::from_secs(180),
    max_wait: Duration::from_secs(15 * 60),
    max_retries: 6,
    // Un wifi que se corta a mitad de una reunión larga no debería botar
    // todos los trozos ya subidos.
    network_retries: 4,
};

/// Devuelve un id válido del catálogo; desconocidos → turbo.
pub fn normalize_groq_whisper_model(model: &str) -> &'static str {
    let trimmed = model.trim();
    for (id, _) in GROQ_WHISPER_MODELS {
        if trimmed.eq_ignore_ascii_case(id) {
            return id;
        }
    }
    GROQ_DICTATION_MODEL
}

#[derive(Debug, Deserialize)]
struct GroqTranscriptResponse {
    text: String,
}

#[derive(Debug, Deserialize)]
struct GroqVerboseResponse {
    text: Option<String>,
    language: Option<String>,
    #[serde(default)]
    segments: Vec<GroqVerboseSegment>,
}

#[derive(Debug, Deserialize)]
struct GroqVerboseSegment {
    start: f64,
    end: f64,
    text: String,
    #[serde(default)]
    no_speech_prob: Option<f64>,
}

/// Transcribe un WAV con Groq Whisper (multipart, OpenAI-compatible).
pub fn transcribe_groq(
    api_key: &str,
    wav_path: &Path,
    language: Option<&str>,
    model: &str,
) -> Result<String> {
    let key = require_key(api_key)?;
    if !wav_path.exists() {
        return Err(TranscribeError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "archivo de audio no encontrado",
        )));
    }

    let bytes = std::fs::read(wav_path)?;
    let file_name = wav_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mic.wav")
        .to_string();

    transcribe_groq_wav_bytes(key, bytes, &file_name, language, model)
}

/// Transcribe PCM mono `f32` (p. ej. 16 kHz) enviando un WAV en memoria a Groq.
///
/// Pensado para ventanas cortas del live: no escribe archivos temporales.
pub fn transcribe_groq_pcm(
    api_key: &str,
    samples: &[f32],
    sample_rate: u32,
    language: Option<&str>,
    model: &str,
) -> Result<String> {
    let key = require_key(api_key)?;
    if samples.is_empty() {
        return Ok(String::new());
    }
    if sample_rate == 0 {
        return Err(TranscribeError::BadResponse(
            "sample_rate inválido para Groq PCM".into(),
        ));
    }

    let bytes = pcm_f32_mono_to_wav_bytes(samples, sample_rate)?;
    transcribe_groq_wav_bytes(key, bytes, "live.wav", language, model)
}

/// Transcribe una grabación completa por Groq: cada pista a 16 kHz, troceada,
/// con `verbose_json` para conservar marcas de tiempo (Yo / Otros).
///
/// Cada trozo terminado queda guardado al lado del WAV y un reintento retoma
/// desde ahí. Cuando ya guardaste la transcripción, llama a
/// [`discard_groq_partials`].
pub fn transcribe_groq_recording(
    api_key: &str,
    tracks: &[TrackInput<'_>],
    language: Option<&str>,
    model: &str,
    progress: impl Fn(f32) + Send + Sync + 'static,
) -> Result<Transcript> {
    let key = require_key(api_key)?;
    let progress = Arc::new(progress);
    let model = normalize_groq_whisper_model(model);

    let mut transcript = Transcript {
        language: language.map(|s| s.to_string()),
        segments: Vec::new(),
    };

    let track_count = tracks.len().max(1) as f32;
    for (idx, track) in tracks.iter().enumerate() {
        let samples = decode::load_wav_mono_16k(track.wav)?;
        if samples.is_empty() {
            continue;
        }
        let base = idx as f32 / track_count;
        let prog = progress.clone();
        let mut done = Checkpoint::open(track.wav, model, language, GROQ_CHUNK_SAMPLES, GROQ_OVERLAP_SAMPLES);
        let (segs, detected) = transcribe_groq_samples(
            &samples,
            track.speaker,
            (GROQ_CHUNK_SAMPLES, GROQ_OVERLAP_SAMPLES),
            &mut done,
            &mut |bytes| {
                post_groq_transcription(
                    key,
                    bytes,
                    "chunk.wav",
                    language,
                    model,
                    GroqFormat::VerboseJson,
                    MEETING_CALL,
                )
            },
            move |p| prog(base + p / track_count),
        )?;
        if transcript.language.is_none() {
            transcript.language = detected;
        }
        transcript.segments.extend(segs);
    }

    transcript.sort();
    progress(1.0);
    Ok(transcript)
}

/// Borra los trozos guardados de estas pistas: la transcripción completa ya
/// está en disco.
pub fn discard_groq_partials(tracks: &[TrackInput<'_>]) {
    for track in tracks {
        checkpoint::discard(track.wav);
    }
}

/// Una pista, trozo por trozo: los que ya están en `done` no se suben de nuevo.
/// `send` sube el WAV de un trozo y devuelve la respuesta.
fn transcribe_groq_samples(
    samples: &[f32],
    speaker: Speaker,
    (chunk_len, overlap): (usize, usize),
    done: &mut Checkpoint,
    send: &mut dyn FnMut(Vec<u8>) -> Result<String>,
    on_progress: impl Fn(f32),
) -> Result<(Vec<Segment>, Option<String>)> {
    if samples.is_empty() {
        return Ok((Vec::new(), None));
    }

    let overlap_ms = samples_to_ms(overlap);
    let starts = chunk_starts(samples.len(), chunk_len, overlap);
    let chunk_count = starts.len().max(1) as f32;
    let mut all = Vec::new();
    let mut detected_lang = None;

    for (idx, &chunk_start) in starts.iter().enumerate() {
        let chunk_end = (chunk_start + chunk_len).min(samples.len());
        let chunk = &samples[chunk_start..chunk_end];
        let offset_ms = samples_to_ms(chunk_start);
        let duration_ms = samples_to_ms(chunk.len()).max(1);
        on_progress(idx as f32 / chunk_count);

        if !decode::has_speech_activity(chunk) {
            tracing::debug!(
                samples = chunk.len(),
                offset_ms,
                "trozo Groq sin actividad de voz, se omite"
            );
            continue;
        }

        let bytes = pcm_f32_mono_to_wav_bytes(chunk, WHISPER_RATE)?;
        let audio = checkpoint::audio_hash(&bytes);
        let (body, fresh) = match done.get(chunk_start, audio) {
            Some(body) => (body.to_string(), false),
            None => (send(bytes)?, true),
        };
        let (segs, lang) = segments_from_verbose_json(&body, speaker, offset_ms, duration_ms)?;
        // Solo se guarda lo que se entendió.
        if fresh {
            done.put(chunk_start, audio, body);
        }
        if detected_lang.is_none() {
            detected_lang = lang;
        }
        append_chunk_segments(&mut all, segs, idx, offset_ms, overlap_ms);
    }

    on_progress(1.0);
    Ok((all, detected_lang))
}

fn transcribe_groq_wav_bytes(
    api_key: &str,
    wav_bytes: Vec<u8>,
    file_name: &str,
    language: Option<&str>,
    model: &str,
) -> Result<String> {
    let body = post_groq_transcription(
        api_key,
        wav_bytes,
        file_name,
        language,
        model,
        GroqFormat::Json,
        DICTATION_CALL,
    )?;
    let parsed: GroqTranscriptResponse = serde_json::from_str(&body)
        .map_err(|e| TranscribeError::BadResponse(format!("JSON Groq inválido: {e}")))?;
    Ok(parsed.text.trim().to_string())
}

#[derive(Clone, Copy)]
enum GroqFormat {
    Json,
    VerboseJson,
}

fn post_groq_transcription(
    api_key: &str,
    wav_bytes: Vec<u8>,
    file_name: &str,
    language: Option<&str>,
    model: &str,
    format: GroqFormat,
    policy: CallPolicy,
) -> Result<String> {
    let model = normalize_groq_whisper_model(model).to_string();
    let file_name = file_name.to_string();
    let language = language
        .map(str::trim)
        .filter(|lang| !lang.is_empty() && *lang != "auto")
        .map(str::to_string);

    let client = reqwest::blocking::Client::builder()
        .timeout(policy.timeout)
        .build()?;
    let wav = WavUpload(Arc::new(wav_bytes));

    let mut rate_retries = 0u32;
    let mut server_retries = 0u32;
    let mut network_retries = 0u32;
    loop {
        let form = groq_form(
            wav.clone(),
            &file_name,
            &model,
            format,
            language.as_deref(),
        )?;
        let sent = client
            .post(GROQ_TRANSCRIPTIONS_URL)
            .bearer_auth(api_key)
            .multipart(form)
            .send()
            .and_then(|resp| {
                let status = resp.status();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                resp.text().map(|body| (status, retry_after, body))
            });
        let (status, retry_after, body) = match sent {
            Ok(done) => done,
            Err(error) if network_retries < policy.network_retries && !error.is_builder() => {
                network_retries += 1;
                let wait = network_wait(network_retries);
                tracing::warn!(attempt = network_retries, wait_secs = wait.as_secs(), %error, "Groq STT sin respuesta, reintenta");
                std::thread::sleep(wait);
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if status.is_success() {
            return Ok(body);
        }

        let snippet: String = body.chars().take(280).collect();
        if status.as_u16() == 429 {
            let wait = groq_retry_wait(retry_after.as_deref(), &body)
                .unwrap_or_else(|| Duration::from_secs(2 * (rate_retries as u64 + 1)));
            if rate_retries < policy.max_retries && wait <= policy.max_wait {
                rate_retries += 1;
                tracing::warn!(
                    attempt = rate_retries,
                    wait_secs = wait.as_secs(),
                    "Groq STT 429, espera el cupo y reintenta"
                );
                // Margen para no llegar justo antes de que se libere el cupo.
                std::thread::sleep(wait + Duration::from_secs(1));
                continue;
            }
            return Err(TranscribeError::BadResponse(format!(
                "Groq STT {status}: {snippet}"
            )));
        }
        if status.is_server_error() && server_retries < 2 {
            server_retries += 1;
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        return Err(TranscribeError::BadResponse(format!(
            "Groq STT {status}: {snippet}"
        )));
    }
}

/// La espera antes del reintento `n` (desde 1) tras un corte de red: 2, 6,
/// 18 s… con tope de un minuto, para que el wifi alcance a volver.
fn network_wait(n: u32) -> Duration {
    Duration::from_secs((2 * 3u64.pow(n.saturating_sub(1))).min(60))
}

/// Espera pedida por Groq: header `retry-after` (segundos) o el texto
/// `Please try again in 1m54.5s` del cuerpo.
fn groq_retry_wait(retry_after: Option<&str>, body: &str) -> Option<Duration> {
    if let Some(secs) = retry_after
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
    {
        return Some(Duration::from_secs_f64(secs));
    }
    let marker = "try again in ";
    let idx = body.to_ascii_lowercase().find(marker)?;
    let token = body[idx + marker.len()..]
        .split(|c: char| c.is_whitespace() || c == '"' || c == ',')
        .next()?
        .trim_end_matches('.');
    parse_go_duration(token)
}

/// `1h2m3.5s`, `54.2s`, `750ms`.
fn parse_go_duration(text: &str) -> Option<Duration> {
    let mut total = 0.0f64;
    let mut rest = text;
    while !rest.is_empty() {
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let value: f64 = rest[..num_len].parse().ok()?;
        rest = &rest[num_len..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let factor = match &rest[..unit_len] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            _ => return None,
        };
        total += value * factor;
        rest = &rest[unit_len..];
    }
    (total > 0.0).then(|| Duration::from_secs_f64(total))
}

/// El WAV que se sube, compartido entre reintentos: cada intento lo lee sin
/// duplicar sus ~19 MB.
#[derive(Clone)]
struct WavUpload(Arc<Vec<u8>>);

impl AsRef<[u8]> for WavUpload {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn groq_form(
    wav: WavUpload,
    file_name: &str,
    model: &str,
    format: GroqFormat,
    language: Option<&str>,
) -> Result<reqwest::blocking::multipart::Form> {
    let length = wav.as_ref().len() as u64;
    let part = reqwest::blocking::multipart::Part::reader_with_length(Cursor::new(wav), length)
        .file_name(file_name.to_string())
        .mime_str("audio/wav")
        .map_err(|e| TranscribeError::BadResponse(e.to_string()))?;

    let response_format = match format {
        GroqFormat::Json => "json",
        GroqFormat::VerboseJson => "verbose_json",
    };

    let mut form = reqwest::blocking::multipart::Form::new()
        .text("model", model.to_string())
        .text("response_format", response_format)
        .text("temperature", "0")
        .part("file", part);

    if matches!(format, GroqFormat::VerboseJson) {
        form = form.text("timestamp_granularities[]", "segment");
    }
    if let Some(lang) = language {
        form = form.text("language", lang.to_string());
    }

    Ok(form)
}

fn pcm_f32_mono_to_wav_bytes(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::with_capacity(44 + samples.len() * 2));
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec)?;
        for &s in samples {
            let clipped = s.clamp(-1.0, 1.0);
            let i = (clipped * i16::MAX as f32) as i16;
            writer.write_sample(i)?;
        }
        writer.finalize()?;
    }
    Ok(cursor.into_inner())
}

fn require_key(api_key: &str) -> Result<&str> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(TranscribeError::MissingApiKey("groq".into()));
    }
    Ok(key)
}

fn samples_to_ms(samples: usize) -> i64 {
    (samples as i64 * 1000) / WHISPER_RATE as i64
}

fn chunk_starts(len: usize, chunk: usize, overlap: usize) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    if len <= chunk {
        return vec![0];
    }
    let step = chunk.saturating_sub(overlap).max(1);
    let mut starts = Vec::new();
    let mut start = 0usize;
    while start < len {
        starts.push(start);
        if start + chunk >= len {
            break;
        }
        start += step;
    }
    starts
}

fn append_chunk_segments(
    out: &mut Vec<Segment>,
    segs: Vec<Segment>,
    chunk_index: usize,
    offset_ms: i64,
    overlap_ms: i64,
) {
    if chunk_index == 0 {
        out.extend(segs);
        return;
    }
    for seg in segs {
        if seg.start_ms - offset_ms < overlap_ms {
            continue;
        }
        out.push(seg);
    }
}

fn segments_from_verbose_json(
    body: &str,
    speaker: Speaker,
    offset_ms: i64,
    duration_ms: i64,
) -> Result<(Vec<Segment>, Option<String>)> {
    let parsed: GroqVerboseResponse = serde_json::from_str(body)
        .map_err(|e| TranscribeError::BadResponse(format!("JSON Groq inválido: {e}")))?;
    let language = parsed
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut segments = Vec::new();
    for raw in parsed.segments {
        if raw.no_speech_prob.unwrap_or(0.0) > 0.6 {
            continue;
        }
        let text = raw.text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let mut start_ms = (raw.start * 1000.0).round() as i64 + offset_ms;
        let mut end_ms = (raw.end * 1000.0).round() as i64 + offset_ms;
        if end_ms <= start_ms {
            end_ms = start_ms + 1;
        }
        if start_ms < 0 {
            start_ms = 0;
        }
        segments.push(Segment {
            start_ms,
            end_ms,
            speaker,
            speaker_name: None,
            text,
        });
    }

    if segments.is_empty() {
        if let Some(text) = parsed
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            segments.push(Segment {
                start_ms: offset_ms,
                end_ms: offset_ms + duration_ms.max(1),
                speaker,
                speaker_name: None,
                text: text.to_string(),
            });
        }
    }

    Ok((segments, language))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trozos chicos (1.000 muestras, 100 de solape) sobre tres trozos de audio.
    const PLAN: (usize, usize) = (1_000, 100);

    /// Un intento de transcribir: devuelve los textos y cuántos trozos subió.
    /// Desde la subida `fail_at` (contando desde 1), Groq falla.
    fn attempt(wav: &Path, samples: &[f32], model: &str, language: Option<&str>, fail_at: usize) -> (Result<Vec<String>>, usize) {
        let mut done = Checkpoint::open(wav, model, language, PLAN.0, PLAN.1);
        let mut sent = 0;
        let result = transcribe_groq_samples(
            samples,
            Speaker::Me,
            PLAN,
            &mut done,
            &mut |_| {
                sent += 1;
                if sent >= fail_at {
                    return Err(TranscribeError::BadResponse("429".into()));
                }
                Ok(format!(r#"{{"segments":[{{"start":1.0,"end":2.0,"text":"subida {sent}"}}]}}"#))
            },
            |_| {},
        );
        (result.map(|(segments, _)| segments.into_iter().map(|s| s.text).collect()), sent)
    }

    #[test]
    fn retoma_desde_el_ultimo_trozo_guardado() {
        let dir = std::env::temp_dir().join(format!("atic-groq-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("mic.wav");
        let mut samples: Vec<f32> = (0..2_500).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();

        // El cupo se acaba en el tercer trozo: los dos primeros quedan.
        let (result, sent) = attempt(&wav, &samples, "turbo", None, 3);
        assert!(result.is_err());
        assert_eq!(sent, 3);
        assert!(dir.join("mic.groq-partial.json").exists());

        let (result, sent) = attempt(&wav, &samples, "turbo", None, 99);
        assert_eq!(sent, 1, "solo sube el que faltaba");
        assert_eq!(result.unwrap(), ["subida 1", "subida 2", "subida 1"]);

        // Otro audio en un trozo: ese se sube de nuevo.
        samples[2_400] += 0.25;
        assert_eq!(attempt(&wav, &samples, "turbo", None, 99).1, 1);
        // Otro modelo u otro idioma: todo de nuevo.
        assert_eq!(attempt(&wav, &samples, "large", None, 99).1, 3);
        assert_eq!(attempt(&wav, &samples, "large", Some("es"), 99).1, 3);
        // Otro corte en trozos tampoco sirve.
        let other = Checkpoint::open(&wav, "large", Some("es"), PLAN.0, PLAN.1 + 1);
        assert!(other.get(0, checkpoint::audio_hash(&pcm_f32_mono_to_wav_bytes(&samples[..1_000], WHISPER_RATE).unwrap())).is_none());

        discard_groq_partials(&[TrackInput { wav: &wav, speaker: Speaker::Me }]);
        assert!(!dir.join("mic.groq-partial.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn comprimir_la_pista_no_pierde_el_avance() {
        let dir = std::env::temp_dir().join(format!("atic-groq-flac-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("mic.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..7_500 * 2 {
            writer.write_sample(((i as f32 * 0.01).sin() * 9_000.0) as i16).unwrap();
        }
        writer.finalize().unwrap();

        // Con el WAV el cupo se acaba en el tercer trozo.
        let (result, _) = attempt(&wav, &decode::load_wav_mono_16k(&wav).unwrap(), "turbo", None, 3);
        assert!(result.is_err());
        let flac = crate::track::compress(&wav, &|| true).unwrap().expect("convenía").path;
        // Desde el FLAC los trozos son los mismos: sube solo el que faltaba.
        let (result, sent) = attempt(&flac, &decode::load_wav_mono_16k(&flac).unwrap(), "turbo", None, 99);
        assert_eq!((result.is_ok(), sent), (true, 1));
        discard_groq_partials(&[TrackInput { wav: &flac, speaker: Speaker::Me }]);
        assert!(!dir.join("mic.groq-partial.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn espera_mas_en_cada_corte_de_red() {
        let secs: Vec<u64> = (1..=5).map(|n| network_wait(n).as_secs()).collect();
        assert_eq!(secs, vec![2, 6, 18, 54, 60]);
    }

    #[test]
    fn parses_verbose_json_segments_with_offset() {
        let body = r#"{
            "language": "es",
            "text": "Hola mundo",
            "segments": [
                {"start": 0.0, "end": 1.5, "text": " Hola", "no_speech_prob": 0.1},
                {"start": 1.5, "end": 2.4, "text": " mundo", "no_speech_prob": 0.05}
            ]
        }"#;
        let (segs, lang) = segments_from_verbose_json(body, Speaker::Me, 60_000, 2_400).unwrap();
        assert_eq!(lang.as_deref(), Some("es"));
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].start_ms, 60_000);
        assert_eq!(segs[0].end_ms, 61_500);
        assert_eq!(segs[0].text, "Hola");
        assert_eq!(segs[1].start_ms, 61_500);
        assert_eq!(segs[1].speaker, Speaker::Me);
    }

    #[test]
    fn skips_no_speech_and_falls_back_to_full_text() {
        let body = r#"{
            "text": "Hola",
            "segments": [
                {"start": 0.0, "end": 1.0, "text": " ", "no_speech_prob": 0.9}
            ]
        }"#;
        let (segs, _) = segments_from_verbose_json(body, Speaker::Others, 0, 1000).unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "Hola");
        assert_eq!(segs[0].speaker, Speaker::Others);
        assert_eq!(segs[0].end_ms, 1000);
    }

    #[test]
    fn drops_overlap_from_later_chunks() {
        let mut out = vec![Segment {
            start_ms: 0,
            end_ms: 9_500,
            speaker: Speaker::Me,
            speaker_name: None,
            text: "antes".into(),
        }];
        let next = vec![
            Segment {
                start_ms: 600_000,
                end_ms: 605_000,
                speaker: Speaker::Me,
                speaker_name: None,
                text: "solape".into(),
            },
            Segment {
                start_ms: 612_000,
                end_ms: 614_000,
                speaker: Speaker::Me,
                speaker_name: None,
                text: "después".into(),
            },
        ];
        append_chunk_segments(&mut out, next, 1, 600_000, samples_to_ms(GROQ_OVERLAP_SAMPLES));
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].text, "después");
    }

    #[test]
    fn chunks_long_audio_with_overlap() {
        let starts = chunk_starts(
            GROQ_CHUNK_SAMPLES * 2,
            GROQ_CHUNK_SAMPLES,
            GROQ_OVERLAP_SAMPLES,
        );
        assert_eq!(starts.len(), 3);
        assert_eq!(starts[0], 0);
        assert_eq!(starts[1], GROQ_CHUNK_SAMPLES - GROQ_OVERLAP_SAMPLES);
    }

    #[test]
    fn retry_wait_prefers_header() {
        let wait = groq_retry_wait(Some("12"), "please try again in 5m").unwrap();
        assert_eq!(wait, Duration::from_secs(12));
    }

    #[test]
    fn retry_wait_reads_audio_quota_copy() {
        let body = r#"{"error":{"message":"Rate limit reached for model `whisper-large-v3-turbo` on seconds of audio per hour (ASPH): Limit 7200, Used 7023, Requested 600. Please try again in 4m54.5s.","type":"seconds"}}"#;
        let wait = groq_retry_wait(None, body).unwrap();
        assert_eq!(wait, Duration::from_millis(294_500));
        assert!(wait <= MEETING_CALL.max_wait);
        assert!(wait > DICTATION_CALL.max_wait);
    }

    #[test]
    fn retry_wait_parses_go_durations() {
        assert_eq!(parse_go_duration("750ms"), Some(Duration::from_millis(750)));
        assert_eq!(parse_go_duration("1h2m3s"), Some(Duration::from_secs(3723)));
        assert_eq!(parse_go_duration("abc"), None);
        assert_eq!(groq_retry_wait(None, "sin pista"), None);
    }

    #[test]
    fn cada_reintento_sube_el_wav_entero() {
        let bytes: Vec<u8> = (0..=255).cycle().take(40_000).collect();
        let wav = WavUpload(Arc::new(bytes.clone()));
        for _ in 0..2 {
            let form = groq_form(wav.clone(), "chunk.wav", "turbo", GroqFormat::Json, None).unwrap();
            let mut body = Vec::new();
            std::io::Read::read_to_end(&mut form.into_reader(), &mut body).unwrap();
            assert!(body.windows(bytes.len()).any(|window| window == bytes));
        }
    }

    #[test]
    fn wav_bytes_stay_under_the_free_upload_cap() {
        // 10 min 16 kHz 16-bit mono + header ≪ 25 MB.
        let samples = vec![0.0f32; GROQ_CHUNK_SAMPLES];
        let bytes = pcm_f32_mono_to_wav_bytes(&samples, WHISPER_RATE).unwrap();
        assert!(bytes.len() < 25 * 1024 * 1024);
        assert!(bytes.len() > 44);
    }
}
