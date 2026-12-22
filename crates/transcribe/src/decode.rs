//! Decodificación de una pista (WAV o FLAC) al formato que espera Whisper: mono,
//! f32, 16 kHz.

use std::borrow::Cow;
use std::path::Path;

use crate::error::Result;
use crate::track::{is_flac, TrackReader};

/// Frecuencia de muestreo requerida por Whisper.
pub const WHISPER_RATE: u32 = 16_000;

/// Ventana corta para detectar actividad en dictados (20 ms a 16 kHz).
const DICTATION_FRAME_SAMPLES: usize = (WHISPER_RATE as usize) / 50;
/// Contexto acústico que se conserva al inicio/fin de la voz para no cortar
/// consonantes. La transcripción de reuniones no aplica este recorte.
const DICTATION_PADDING_SAMPLES: usize = (WHISPER_RATE as usize * 400) / 1_000;

/// Cuadros que se mezclan y remuestrean de una vez (~0,3 s a 48 kHz).
const BLOCK_FRAMES: usize = 16_384;

/// Carga un WAV (cualquier formato/canales/rate) o el FLAC de una pista como
/// mono f32 a 16 kHz. Los dos entregan las mismas muestras.
///
/// Mezcla y remuestrea por bloques mientras lee: tener la pista entera
/// entrelazada, en mono y remuestreada a la vez pedía unos 2 GB por hora.
pub fn load_wav_mono_16k(path: &Path) -> Result<Vec<f32>> {
    if is_flac(path) {
        return load_flac_in_blocks(path, BLOCK_FRAMES);
    }
    load_wav_in_blocks(path, BLOCK_FRAMES)
}

fn load_flac_in_blocks(path: &Path, block_frames: usize) -> Result<Vec<f32>> {
    let mut reader = TrackReader::open(path)?;
    let channels = usize::from(reader.channels());
    let out = BlockResampler::new(reader.sample_rate().max(1), WHISPER_RATE, reader.frames() as usize);
    let (mut chunk, mut at, mut failed) = (Vec::new(), 0, None);
    let samples = std::iter::from_fn(|| {
        if at == chunk.len() {
            at = 0;
            match reader.read(&mut chunk) {
                Ok(true) => {}
                Ok(false) => return None,
                Err(error) => {
                    failed = Some(error);
                    return None;
                }
            }
        }
        at += 1;
        Some(chunk[at - 1])
    });
    let out = downmix_in_blocks(samples, channels, block_frames, out);
    // Un FLAC dañado no se transcribe a medias como si estuviera entero.
    match failed {
        Some(error) => Err(error),
        None => Ok(out),
    }
}

fn load_wav_in_blocks(path: &Path, block_frames: usize) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let out = BlockResampler::new(spec.sample_rate.max(1), WHISPER_RATE, reader.duration() as usize);

    // Muestras interleaved como f32 en [-1, 1], sea cual sea el formato origen.
    Ok(match spec.sample_format {
        hound::SampleFormat::Float => {
            let samples = reader.samples::<f32>().map(|s| s.unwrap_or(0.0));
            downmix_in_blocks(samples, channels, block_frames, out)
        }
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            let samples = reader.samples::<i32>().map(|s| s.unwrap_or(0) as f32 / scale);
            downmix_in_blocks(samples, channels, block_frames, out)
        }
    })
}

/// Cuántas muestras entrega [`load_wav_mono_16k`], leyendo solo el encabezado:
/// para medir el avance de varias pistas sin tenerlas cargadas.
pub fn wav_len_16k(path: &Path) -> Result<usize> {
    let reader = TrackReader::open(path)?;
    let ratio = WHISPER_RATE as f64 / reader.sample_rate().max(1) as f64;
    Ok((reader.frames() as f64 * ratio).round() as usize)
}

/// Downmix a mono promediando los canales de cada frame, entregando de a
/// `block_frames` al remuestreo.
fn downmix_in_blocks(
    samples: impl Iterator<Item = f32>,
    channels: usize,
    block_frames: usize,
    mut out: BlockResampler,
) -> Vec<f32> {
    let mut block = Vec::with_capacity(block_frames);
    let (mut sum, mut filled) = (0.0f32, 0usize);
    for sample in samples {
        sum += sample;
        filled += 1;
        if filled == channels {
            block.push(sum / filled as f32);
            (sum, filled) = (0.0, 0);
            if block.len() >= block_frames {
                out.push(&block);
                block.clear();
            }
        }
    }
    // Un último frame incompleto se promedia con lo que alcanzó a traer.
    if filled > 0 {
        block.push(sum / filled as f32);
    }
    out.push(&block);
    out.finish()
}

/// [`resample_linear`] por partes: entrega lo mismo que sobre la señal entera,
/// guardando solo la última muestra de un bloque para el siguiente.
pub(crate) struct BlockResampler {
    ratio: f64,
    /// Misma frecuencia de entrada y salida: se copia tal cual.
    copy: bool,
    /// Muestras de entrada recibidas.
    seen: usize,
    last: f32,
    out: Vec<f32>,
    /// Muestras de salida ya entregadas con [`BlockResampler::drain_ready`].
    drained: usize,
}

impl BlockResampler {
    pub(crate) fn new(in_rate: u32, out_rate: u32, expected_input: usize) -> Self {
        let ratio = out_rate as f64 / in_rate as f64;
        Self {
            ratio,
            copy: in_rate == out_rate,
            seen: 0,
            last: 0.0,
            out: Vec::with_capacity((expected_input as f64 * ratio).round() as usize + 1),
            drained: 0,
        }
    }

    pub(crate) fn push(&mut self, block: &[f32]) {
        let Some(&last) = block.last() else {
            return;
        };
        let start = self.seen;
        self.seen += block.len();
        if self.copy {
            self.out.extend_from_slice(block);
            return;
        }
        loop {
            let src = (self.drained + self.out.len()) as f64 / self.ratio;
            let idx = src.floor() as usize;
            // La vecina derecha todavía no llega: sigue con el próximo bloque.
            if idx + 1 >= self.seen {
                break;
            }
            let frac = (src - idx as f64) as f32;
            // Antes de este bloque solo puede caer la última del anterior.
            let a = if idx < start { self.last } else { block[idx - start] };
            let b = block[idx + 1 - start];
            self.out.push(a + (b - a) * frac);
        }
        self.last = last;
    }

    /// Entrega lo ya calculado y lo suelta, para no juntar la pista entera.
    /// Se queda con la última muestra: al terminar puede sobrar.
    pub(crate) fn drain_ready(&mut self, sink: impl FnOnce(&[f32]) -> Result<()>) -> Result<()> {
        let ready = self.out.len().saturating_sub(1);
        sink(&self.out[..ready])?;
        self.out.drain(..ready);
        self.drained += ready;
        Ok(())
    }

    /// Lo que falta por entregar (todo, si no se usó `drain_ready`).
    pub(crate) fn finish(mut self) -> Vec<f32> {
        if !self.copy {
            // Lo que falta cae sobre la última muestra; al bajar mucho la
            // frecuencia también puede sobrar una.
            let len = (self.seen as f64 * self.ratio).round() as usize;
            self.out.resize(len.saturating_sub(self.drained), self.last);
        }
        self.out
    }
}

/// Downmix interleaved → mono y resample a 16 kHz (formato Whisper).
pub fn pcm_to_mono_16k(interleaved: &[f32], channels: u16, sample_rate: u32) -> Vec<f32> {
    let ch = channels.max(1) as usize;
    // Mono no se duplica antes de remuestrear (el live pasa por aquí a cada rato).
    let mono: Cow<'_, [f32]> = if ch <= 1 {
        Cow::Borrowed(interleaved)
    } else {
        Cow::Owned(
            interleaved
                .chunks(ch)
                .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
                .collect(),
        )
    };
    if sample_rate.max(1) == WHISPER_RATE {
        return mono.into_owned();
    }
    resample_linear(&mono, sample_rate.max(1), WHISPER_RATE)
}

/// Resampleo por interpolación lineal. Suficiente para voz + Whisper; se puede
/// sustituir por un resampler de mayor calidad más adelante.
pub fn resample_linear(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    if input.is_empty() || in_rate == out_rate {
        return input.to_vec();
    }
    let ratio = out_rate as f64 / in_rate as f64;
    let out_len = ((input.len() as f64) * ratio).round() as usize;
    let last = input.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 / ratio;
        let idx = src.floor() as usize;
        let frac = (src - idx as f64) as f32;
        let a = input[idx.min(last)];
        let b = input[(idx + 1).min(last)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Quita el silencio / ruido estacionario largo antes y después de un dictado.
///
/// Pensado para notebooks: ventiladores y zumbido elevan el piso de ruido.
/// Tras RNNoise, el umbral relativo + piso absoluto evita mandar a Whisper
/// segundos de soplido. Las reuniones no usan este recorte.
pub(crate) fn trim_dictation_silence(samples: &[f32]) -> Vec<f32> {
    if samples.len() <= DICTATION_FRAME_SAMPLES {
        return samples.to_vec();
    }

    let levels: Vec<f32> = samples
        .chunks(DICTATION_FRAME_SAMPLES)
        .map(|frame| {
            let energy = frame.iter().map(|sample| sample * sample).sum::<f32>();
            (energy / frame.len() as f32).sqrt()
        })
        .collect();
    if levels.is_empty() {
        return Vec::new();
    }

    // Percentil 25 ≈ ruido de fondo (ventilador). Multiplicador alto: la voz
    // debe destacar; si no, mejor no inventar texto sobre soplido.
    let mut sorted = levels.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let noise_floor = sorted[sorted.len() / 4];
    let threshold = (noise_floor * 3.0).max(0.004);

    let Some(first_active) = levels.iter().position(|level| *level >= threshold) else {
        return Vec::new();
    };
    let last_active = levels
        .iter()
        .rposition(|level| *level >= threshold)
        .unwrap_or(first_active);

    // Exige un tramo mínimo de voz (~120 ms) para no disparar por un click.
    let active_frames = last_active.saturating_sub(first_active) + 1;
    if active_frames < 6 {
        return Vec::new();
    }

    let start = first_active
        .saturating_mul(DICTATION_FRAME_SAMPLES)
        .saturating_sub(DICTATION_PADDING_SAMPLES);
    let end = ((last_active + 1) * DICTATION_FRAME_SAMPLES + DICTATION_PADDING_SAMPLES)
        .min(samples.len());
    samples[start..end].to_vec()
}

/// ¿Hay picos de voz, o el audio es silencio / estática plana?
///
/// Whisper inventa frases en bucle sobre ruido estacionario. Si todos los
/// frames de 20 ms tienen casi el mismo nivel, no vale la pena transcribir.
pub(crate) fn has_speech_activity(samples: &[f32]) -> bool {
    const FRAME: usize = (WHISPER_RATE as usize) / 50;
    if samples.len() < FRAME * 10 {
        return samples.iter().any(|sample| sample.abs() >= 0.008);
    }

    let mut levels: Vec<f32> = samples
        .chunks(FRAME)
        .map(|frame| {
            let energy = frame.iter().map(|sample| sample * sample).sum::<f32>();
            (energy / frame.len() as f32).sqrt()
        })
        .collect();
    if levels.is_empty() {
        return false;
    }
    levels.sort_by(|a, b| a.total_cmp(b));
    let p10 = levels[levels.len() / 10];
    let p50 = levels[levels.len() / 2];
    let peak = levels[levels.len() - 1];
    let dynamic = peak / (p50 + 1e-6);
    let spread = p50 / (p10 + 1e-6);
    dynamic >= 2.4 || spread >= 3.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escribe un WAV con una señal conocida y devuelve sus muestras como f32,
    /// para compararlo con el camino que procesa la señal entera.
    fn signal_wav(path: &Path, frames: usize, channels: u16, rate: u32, float: bool) -> Vec<f32> {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: if float { 32 } else { 16 },
            sample_format: if float { hound::SampleFormat::Float } else { hound::SampleFormat::Int },
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        let mut samples = Vec::new();
        for i in 0..frames * channels as usize {
            let value = (i as f32 * 0.37).sin() * 0.8;
            if float {
                writer.write_sample(value).unwrap();
                samples.push(value);
            } else {
                let int = (value * i16::MAX as f32) as i16;
                writer.write_sample(int).unwrap();
                samples.push(int as f32 / 32_768.0);
            }
        }
        writer.finalize().unwrap();
        samples
    }

    fn temp_wav(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("atic-decode-{name}-{}.wav", std::process::id()))
    }

    #[test]
    fn por_bloques_sale_igual_que_entero() {
        let path = temp_wav("bloques");
        for float in [true, false] {
            for channels in [1u16, 2] {
                for rate in [8_000u32, 16_000, 44_100, 48_000, 96_000] {
                    // Vacío, menos de un bloque, justo, y sin calzar.
                    for frames in [0usize, 1, 2, 6, 7, 8, 14, 26, 1_003] {
                        let interleaved = signal_wav(&path, frames, channels, rate, float);
                        let whole = pcm_to_mono_16k(&interleaved, channels, rate);
                        for block in [1usize, 7, 64] {
                            assert_eq!(
                                load_wav_in_blocks(&path, block).unwrap(),
                                whole,
                                "float={float} canales={channels} rate={rate} frames={frames} bloque={block}"
                            );
                        }
                        assert_eq!(wav_len_16k(&path).unwrap(), whole.len(), "rate={rate} frames={frames}");
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn entregar_de_a_poco_sale_igual_que_entero() {
        // A 96 y 192 kHz sobra a veces una muestra al final: no puede haberse entregado ya.
        for rate in [8_000u32, 16_000, 44_100, 48_000, 96_000, 192_000] {
            for frames in [0usize, 1, 2, 7, 8, 14, 26, 50, 1_003] {
                let input: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.37).sin()).collect();
                let whole = resample_linear(&input, rate, WHISPER_RATE);
                for block in [1usize, 2, 7, 64] {
                    let mut resampler = BlockResampler::new(rate, WHISPER_RATE, 0);
                    let mut out = Vec::new();
                    for part in input.chunks(block) {
                        resampler.push(part);
                        resampler
                            .drain_ready(|ready| {
                                out.extend_from_slice(ready);
                                Ok(())
                            })
                            .unwrap();
                    }
                    out.extend(resampler.finish());
                    assert_eq!(out, whole, "rate={rate} frames={frames} bloque={block}");
                }
            }
        }
    }

    #[test]
    fn carga_mas_de_un_bloque_completo() {
        let path = temp_wav("largo");
        let interleaved = signal_wav(&path, BLOCK_FRAMES * 2 + 123, 2, 48_000, false);
        assert_eq!(load_wav_mono_16k(&path).unwrap(), pcm_to_mono_16k(&interleaved, 2, 48_000));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn resample_identity() {
        let x = vec![0.1, 0.2, 0.3];
        assert_eq!(resample_linear(&x, 16_000, 16_000), x);
    }

    #[test]
    fn resample_downsamples_length() {
        let x = vec![0.0f32; 48_000];
        let y = resample_linear(&x, 48_000, 16_000);
        assert!((y.len() as i64 - 16_000).abs() <= 1);
    }

    #[test]
    fn dictation_trim_keeps_voice_and_context() {
        let silence = vec![0.0; WHISPER_RATE as usize];
        let voice = vec![0.05; WHISPER_RATE as usize];
        let mut samples = silence.clone();
        samples.extend_from_slice(&voice);
        samples.extend_from_slice(&silence);

        let trimmed = trim_dictation_silence(&samples);
        // 1 s de voz + hasta 400 ms de contexto por lado, no los 3 s enteros.
        assert!(trimmed.len() >= WHISPER_RATE as usize);
        assert!(trimmed.len() <= (WHISPER_RATE as usize * 2));
        assert!(trimmed.contains(&0.05));
    }

    #[test]
    fn dictation_trim_discards_silence_only() {
        let samples = vec![0.0; WHISPER_RATE as usize * 3];
        assert!(trim_dictation_silence(&samples).is_empty());
    }

    #[test]
    fn dictation_trim_discards_steady_fan_noise() {
        // Soplido constante (ventilador) sin picos de voz.
        let samples = vec![0.003; WHISPER_RATE as usize * 2];
        assert!(trim_dictation_silence(&samples).is_empty());
    }

    #[test]
    fn speech_activity_rejects_silence_and_static() {
        let silence = vec![0.0; WHISPER_RATE as usize];
        assert!(!has_speech_activity(&silence));
        let stationary = vec![0.04; WHISPER_RATE as usize];
        assert!(!has_speech_activity(&stationary));
    }

    #[test]
    fn speech_activity_keeps_a_voice_burst() {
        let mut samples = vec![0.0; WHISPER_RATE as usize];
        samples.extend(vec![0.08; WHISPER_RATE as usize / 2]);
        samples.extend(vec![0.0; WHISPER_RATE as usize / 2]);
        assert!(has_speech_activity(&samples));
    }
}
