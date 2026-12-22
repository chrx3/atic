//! Importación de audio externo (WAV/MP3/M4A) a `mic.wav` mono 16 kHz.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::decode::{BlockResampler, WHISPER_RATE};
use crate::error::{Result, TranscribeError};

/// Tope de muestras de un WAV mono de 16 bits: los tamaños del encabezado son
/// de 32 bits (36 bytes más los datos). Son unas 37 horas.
const MAX_WAV_SAMPLES: u64 = (u32::MAX as u64 - 36) / 2;

/// Decodifica un archivo soportado y lo escribe como WAV mono 16 kHz de 16 bits
/// (el formato de las grabaciones propias), por bloques: un audio largo no pasa
/// entero por la memoria.
///
/// Se escribe aparte y toma el nombre de `dest_wav` solo si llega completo.
///
/// Devuelve la duración en segundos (redondeada) del audio normalizado.
pub fn import_audio_to_wav(src: &Path, dest_wav: &Path) -> Result<i64> {
    import_with_limit(src, dest_wav, MAX_WAV_SAMPLES)
}

fn import_with_limit(src: &Path, dest_wav: &Path, max_samples: u64) -> Result<i64> {
    let part = part_path(dest_wav);
    let result = write_wav_part(src, &part, max_samples).and_then(|samples| {
        std::fs::rename(&part, dest_wav)?;
        Ok((samples as f64 / f64::from(WHISPER_RATE)).round() as i64)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// `mic.wav` → `mic.wav.part`: con otra extensión, nadie lo toma por una grabación.
fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

/// El audio de `src` en el WAV `part`, ya cerrado. Devuelve cuántas muestras.
fn write_wav_part(src: &Path, part: &Path, max_samples: u64) -> Result<u64> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: WHISPER_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer: hound::WavWriter<BufWriter<File>> = hound::WavWriter::create(part, spec)?;
    let mut written = 0u64;
    decode_mono_16k(src, &mut |samples| {
        // Antes de escribir: pasado el tope, el encabezado daría la vuelta.
        if written + samples.len() as u64 > max_samples {
            return Err(TranscribeError::AudioTooLong);
        }
        for &sample in samples {
            writer.write_sample(to_pcm16(sample))?;
        }
        written += samples.len() as u64;
        Ok(())
    })?;
    if written == 0 {
        return Err(TranscribeError::AudioDecode(
            "el archivo no contiene audio decodificable".into(),
        ));
    }
    writer.finalize()?;
    Ok(written)
}

/// Con la misma escala con que se lee (`/ 32768`): una fuente de 16 bits pasa
/// intacta.
fn to_pcm16(sample: f32) -> i16 {
    (sample * 32_768.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Decodifica WAV/MP3/M4A (u otros formatos habilitados) a mono f32 @ 16 kHz y
/// lo entrega a `sink` de a un paquete.
fn decode_mono_16k(path: &Path, sink: &mut dyn FnMut(&[f32]) -> Result<()>) -> Result<()> {
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| TranscribeError::AudioDecode(e.to_string()))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| TranscribeError::AudioDecode("no se encontró pista de audio".into()))?
        .clone();

    let audio_params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| TranscribeError::AudioDecode("parámetros de audio no disponibles".into()))?
        .clone();

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .map_err(|e| TranscribeError::AudioDecode(e.to_string()))?;

    let track_id = track.id;
    let mut frame: Vec<f32> = Vec::new();
    let mut mono = Vec::new();
    // El remuestreo en curso, con la frecuencia de entrada con que se armó.
    let mut current: Option<(u32, BlockResampler)> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(TranscribeError::AudioDecode(err.to_string())),
        };

        if packet.track_id != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = decoded.spec();
                let rate = spec.rate();
                let channels = spec.channels().count();
                if rate == 0 || channels == 0 {
                    return Err(TranscribeError::AudioDecode(
                        "no se pudo determinar sample rate o canales del audio".into(),
                    ));
                }
                frame.clear();
                decoded.copy_to_vec_interleaved(&mut frame);
                let block: &[f32] = if channels == 1 {
                    &frame
                } else {
                    mono.clear();
                    mono.extend(
                        frame
                            .chunks(channels)
                            .map(|f| f.iter().sum::<f32>() / f.len() as f32),
                    );
                    &mono
                };
                // Si la frecuencia cambia a mitad del archivo, se cierra lo
                // anterior y se sigue con la nueva.
                if let Some((_, done)) = current.take_if(|(r, _)| *r != rate) {
                    sink(&done.finish())?;
                }
                let (_, resampler) = current
                    .get_or_insert_with(|| (rate, BlockResampler::new(rate, WHISPER_RATE, 0)));
                resampler.push(block);
                resampler.drain_ready(&mut *sink)?;
            }
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::IoError(_)) => continue,
            Err(err) => return Err(TranscribeError::AudioDecode(err.to_string())),
        }
    }

    if let Some((_, done)) = current {
        sink(&done.finish())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::pcm_to_mono_16k;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-stream-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Un WAV con una señal que no se repite; devuelve sus muestras como f32.
    fn source(path: &Path, frames: usize, channels: u16, rate: u32, float: bool) -> Vec<f32> {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: if float { 32 } else { 16 },
            sample_format: if float { hound::SampleFormat::Float } else { hound::SampleFormat::Int },
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        let mut samples = Vec::new();
        for i in 0..frames * channels as usize {
            let value = (i as f32 * 0.37).sin() * 0.8 + (i as f32 * 0.0013).sin() * 0.19;
            if float {
                writer.write_sample(value).unwrap();
                samples.push(value);
            } else {
                let int = (value * 32_767.0) as i16;
                writer.write_sample(int).unwrap();
                samples.push(f32::from(int) / 32_768.0);
            }
        }
        writer.finalize().unwrap();
        samples
    }

    fn read_pcm16(path: &Path) -> Vec<i16> {
        let mut reader = hound::WavReader::open(path).unwrap();
        let spec = reader.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.bits_per_sample, spec.sample_format),
            (1, WHISPER_RATE, 16, hound::SampleFormat::Int)
        );
        reader.samples::<i16>().map(|s| s.unwrap()).collect()
    }

    /// Lo mismo que decodificar el archivo entero, mezclar y remuestrear de una.
    #[test]
    fn por_bloques_equivale_a_decodificar_entero() {
        let dir = scratch("igual");
        let (src, dest) = (dir.join("src.wav"), dir.join("mic.wav"));
        for float in [true, false] {
            for channels in [1u16, 2] {
                for rate in [8_000u32, 16_000, 44_100, 48_000, 96_000] {
                    // Varios paquetes de symphonia, sin calzar justo.
                    for frames in [1_003usize, 20_002] {
                        let interleaved = source(&src, frames, channels, rate, float);
                        let whole: Vec<i16> = pcm_to_mono_16k(&interleaved, channels, rate)
                            .into_iter()
                            .map(to_pcm16)
                            .collect();
                        let secs = import_audio_to_wav(&src, &dest).unwrap();
                        let case = format!("float={float} canales={channels} rate={rate} frames={frames}");
                        assert_eq!(read_pcm16(&dest), whole, "{case}");
                        assert_eq!(secs, (whole.len() as f64 / 16_000.0).round() as i64, "{case}");
                        assert!(!part_path(&dest).exists(), "{case}");
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn una_fuente_de_16_bits_pasa_intacta() {
        for value in [i16::MIN, -32_767, -1, 0, 1, 12_345, i16::MAX] {
            assert_eq!(to_pcm16(f32::from(value) / 32_768.0), value);
        }
        assert_eq!(to_pcm16(1.5), i16::MAX);
        assert_eq!(to_pcm16(-1.5), i16::MIN);
    }

    #[test]
    fn pasado_el_tope_falla_sin_dejar_archivo() {
        let dir = scratch("tope");
        let (src, dest) = (dir.join("src.wav"), dir.join("mic.wav"));
        source(&src, 20_000, 1, 16_000, false);

        // Se alcanza a escribir una parte antes de pasarse.
        let result = import_with_limit(&src, &dest, 10_000);
        assert!(matches!(result, Err(TranscribeError::AudioTooLong)), "{result:?}");
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());

        // Justo en el tope entra, y un fallo posterior no toca lo que ya había.
        assert_eq!(import_with_limit(&src, &dest, 20_000).unwrap(), 1);
        assert!(import_with_limit(&src, &dest, 10_000).is_err());
        assert_eq!(read_pcm16(&dest).len(), 20_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn un_wav_sin_audio_no_deja_archivo() {
        let dir = scratch("vacio");
        let (src, dest) = (dir.join("src.wav"), dir.join("mic.wav"));
        source(&src, 0, 1, 16_000, false);
        assert!(import_audio_to_wav(&src, &dest).is_err());
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn el_tope_cabe_en_el_encabezado() {
        assert!(36 + MAX_WAV_SAMPLES * 2 <= u64::from(u32::MAX));
    }
}
