use std::io::Cursor;
use std::process::Command;
use std::time::{Duration, SystemTime};

use super::*;
use crate::decode::{load_wav_mono_16k, wav_len_16k};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("atic-track-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Ruido repetible (xorshift).
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> i16 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as i16
    }
}

/// Las formas que puede tener el audio, entrelazadas.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Silence,
    /// Tonos con un poco de ruido, como una voz; los dos canales parecidos.
    Voice,
    /// Lo que no se puede comprimir.
    Noise,
    /// Saltos de un extremo al otro, y los canales opuestos: el peor residuo y
    /// la mayor diferencia.
    Extremes,
    /// Tramos de cada cosa, para que cambie de bloque en bloque.
    Mixed,
}

fn signal(shape: Shape, frames: usize, channels: usize) -> Vec<i16> {
    let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        for c in 0..channels {
            let t = i as f64;
            let voice = ((t * 0.031).sin() * 9_000.0 + (t * 0.0071 + c as f64 * 0.1).sin() * 4_000.0) as i16;
            out.push(match shape {
                Shape::Silence => 0,
                Shape::Voice => voice.saturating_add(noise.next() % 40),
                Shape::Noise => noise.next(),
                Shape::Extremes => {
                    if (i + c) % 2 == 0 {
                        i16::MAX
                    } else {
                        i16::MIN
                    }
                }
                Shape::Mixed => match (i / 3_000) % 5 {
                    0 => 0,
                    1 => noise.next(),
                    2 => -12_345,
                    3 => voice.saturating_mul(if c == 0 { 1 } else { -2 }),
                    _ => voice,
                },
            });
        }
    }
    out
}

fn write_wav(path: &Path, samples: &[i16], channels: u16, rate: u32) {
    let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for &s in samples {
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();
}

fn write_float_wav(path: &Path, samples: &[f32], channels: u16, rate: u32) {
    let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for &s in samples {
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();
}

/// Todas las muestras de una pista, de vuelta a 16 bits.
fn read_all(path: &Path) -> Vec<i16> {
    let mut reader = TrackReader::open(path).unwrap();
    rest(&mut reader)
}

fn rest(reader: &mut TrackReader) -> Vec<i16> {
    let (mut chunk, mut out) = (Vec::new(), Vec::new());
    while reader.read(&mut chunk).unwrap() {
        out.extend(chunk.iter().map(|&s| (s * 32_768.0) as i16));
    }
    out
}

/// El FLAC de `samples` sin las condiciones de `compress` (el ruido no achica).
fn encode(samples: &[i16], channels: u16, rate: u32) -> Vec<u8> {
    let channels_usize = usize::from(channels);
    let frames = (samples.len() / channels_usize) as u64;
    let mut encoder = flac::Encoder::new(Cursor::new(Vec::new()), rate, channels, frames).unwrap();
    for block in samples.chunks(flac::BLOCK * channels_usize) {
        encoder.push(block).unwrap();
    }
    encoder.finish().unwrap().into_inner()
}

fn old() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn always() -> bool {
    true
}

#[test]
fn lo_codificado_vuelve_igual() {
    let dir = scratch("igual");
    let path = dir.join("mic.flac");
    for shape in [Shape::Silence, Shape::Voice, Shape::Noise, Shape::Extremes, Shape::Mixed] {
        for channels in [1u16, 2] {
            for frames in [1usize, 2, 5, 15, 4_095, 4_096, 4_097, 20_000] {
                let samples = signal(shape, frames, usize::from(channels));
                let bytes = encode(&samples, channels, 48_000);
                std::fs::write(&path, &bytes).unwrap();
                let what = format!("{shape:?} canales={channels} cuadros={frames}");
                let reader = TrackReader::open(&path).unwrap();
                assert_eq!((reader.frames(), reader.channels(), reader.sample_rate()), (frames as u64, channels, 48_000), "{what}");
                assert_eq!(read_all(&path), samples, "{what}");
                // Nunca pesa más que el audio en crudo, salvo los encabezados.
                assert!(bytes.len() <= samples.len() * 2 + 100 + 40 * (frames / flac::BLOCK + 1), "{what}: {}", bytes.len());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cualquier_frecuencia() {
    let dir = scratch("frecuencias");
    let path = dir.join("mic.flac");
    for rate in [8_000u32, 11_025, 12_345, 16_000, 44_100, 48_000, 96_000, 192_000, 384_000, 655_350] {
        let samples = signal(Shape::Voice, 9_000, 1);
        std::fs::write(&path, encode(&samples, 1, rate)).unwrap();
        assert_eq!(TrackReader::open(&path).unwrap().sample_rate(), rate);
        assert_eq!(read_all(&path), samples, "rate={rate}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn comprimir_deja_solo_el_flac_con_la_misma_fecha() {
    let dir = scratch("comprimir");
    let wav = dir.join("mic.wav");
    let samples = signal(Shape::Voice, 100_000, 2);
    write_wav(&wav, &samples, 2, 48_000);
    File::options().write(true).open(&wav).unwrap().set_modified(old()).unwrap();
    let before = std::fs::metadata(&wav).unwrap().len();

    let done = compress(&wav, &always).unwrap().expect("convenía");
    assert_eq!(done.path, dir.join("mic.flac"));
    assert_eq!(done.before, before);
    assert_eq!(done.after, std::fs::metadata(&done.path).unwrap().len());
    assert!(done.after < before);
    assert!(!wav.exists() && !dir.join("mic.flac.part").exists());
    assert_eq!(std::fs::metadata(&done.path).unwrap().modified().unwrap(), old());
    assert_eq!(read_all(&done.path), samples);
    assert_eq!(track_path(&dir, "mic"), Some(done.path.clone()));
    assert_eq!(current_path(&wav), Some(done.path));
    assert_eq!(current_path(&dir.join("system.wav")), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mientras_haya_wav_manda_el() {
    let dir = scratch("manda");
    let wav = dir.join("mic.wav");
    let samples = signal(Shape::Voice, 9_000, 1);
    write_wav(&wav, &samples, 1, 16_000);
    // Una caída entre ponerle nombre al FLAC y borrar el WAV.
    std::fs::write(dir.join("mic.flac"), "a medias").unwrap();
    assert_eq!(track_path(&dir, "mic"), Some(wav.clone()));
    let done = compress(&wav, &always).unwrap().expect("se rehace");
    assert_eq!(read_all(&done.path), samples);
    assert!(!wav.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn el_float_antiguo_se_redondea_como_al_grabar() {
    let dir = scratch("float");
    let wav = dir.join("system.wav");
    let samples: Vec<f32> = (0..50_000)
        .map(|i| match i {
            0 => 1.7,
            1 => -3.0,
            2 => 1.0,
            3 => -1.0,
            _ => (i as f32 * 0.013).sin() * 0.6,
        })
        .collect();
    write_float_wav(&wav, &samples, 2, 48_000);
    let done = compress(&wav, &always).unwrap().expect("convenía");
    let want: Vec<i16> = samples.iter().map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16).collect();
    assert_eq!(&want[..4], &[32_767, -32_767, 32_767, -32_767]);
    assert_eq!(read_all(&done.path), want);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn un_float_con_avance_de_groq_espera() {
    let dir = scratch("avance");
    let wav = dir.join("mic.wav");
    write_float_wav(&wav, &vec![0.25; 20_000], 1, 16_000);
    std::fs::write(dir.join("mic.groq-partial.json"), "{}").unwrap();
    assert_eq!(compress(&wav, &always).unwrap(), None);
    assert!(wav.exists() && !dir.join("mic.flac").exists());

    // En 16 bits las muestras no cambian: el avance sigue sirviendo.
    write_wav(&wav, &signal(Shape::Voice, 20_000, 1), 1, 16_000);
    assert!(compress(&wav, &always).unwrap().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelar_deja_el_wav_como_estaba() {
    let dir = scratch("cancelar");
    let wav = dir.join("mic.wav");
    write_wav(&wav, &signal(Shape::Voice, 100_000, 1), 1, 16_000);
    let original = std::fs::read(&wav).unwrap();
    // En cada punto donde pregunta: al codificar, al comprobar y al final.
    let mut calls = 0;
    for stop_at in 0.. {
        let asked = std::cell::Cell::new(0);
        let done = compress(&wav, &|| {
            asked.set(asked.get() + 1);
            asked.get() <= stop_at
        })
        .unwrap();
        if done.is_some() {
            calls = stop_at;
            break;
        }
        assert_eq!(std::fs::read(&wav).unwrap(), original, "cortado en {stop_at}");
        assert!(!dir.join("mic.flac").exists() && !dir.join("mic.flac.part").exists());
    }
    assert!(calls > 25, "pregunta por cada bloque: {calls}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_toca_un_wav_que_no_calza_con_su_encabezado() {
    let dir = scratch("cortado");
    let wav = dir.join("mic.wav");
    write_wav(&wav, &signal(Shape::Voice, 30_000, 1), 1, 16_000);
    let good = std::fs::read(&wav).unwrap();
    let data = good.windows(4).position(|w| w == b"data").unwrap();

    // El encabezado atrasado de una grabación cortada: hay audio que no cuenta.
    let mut stale = good.clone();
    stale[4..8].copy_from_slice(&((data + 8 - 8 + 1_000) as u32).to_le_bytes());
    stale[data + 4..data + 8].copy_from_slice(&1_000u32.to_le_bytes());
    // Solo el largo de los datos, con el de RIFF al día.
    let mut short = good.clone();
    short[data + 4..data + 8].copy_from_slice(&1_000u32.to_le_bytes());
    // Cortado el archivo.
    let cut = good[..good.len() - 100].to_vec();
    // Y algo que no es un WAV.
    let other = vec![7u8; 4_000];
    for (name, bytes) in [("atrasado", stale), ("corto", short), ("cortado", cut), ("otro", other)] {
        std::fs::write(&wav, &bytes).unwrap();
        assert_eq!(compress(&wav, &always).unwrap(), None, "{name}");
        assert_eq!(std::fs::read(&wav).unwrap(), bytes, "{name}");
        assert!(!dir.join("mic.flac").exists(), "{name}");
    }
    // Reparado, sí.
    std::fs::write(&wav, &good).unwrap();
    assert!(compress(&wav, &always).unwrap().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lo_que_no_achica_se_queda_en_wav() {
    let dir = scratch("ruido");
    let wav = dir.join("mic.wav");
    write_wav(&wav, &signal(Shape::Noise, 20_000, 1), 1, 16_000);
    assert_eq!(compress(&wav, &always).unwrap(), None);
    // Ni una vacía.
    write_wav(&wav, &[], 1, 16_000);
    assert_eq!(compress(&wav, &always).unwrap(), None);
    assert!(wav.exists() && !dir.join("mic.flac").exists() && !dir.join("mic.flac.part").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn salta_a_cualquier_cuadro() {
    let dir = scratch("saltos");
    let path = dir.join("mic.flac");
    for (channels, rate) in [(1u16, 16_000u32), (2, 48_000)] {
        // Un minuto: varios puntos en la tabla.
        let frames = rate as usize * 60 + 777;
        let samples = signal(Shape::Mixed, frames, usize::from(channels));
        std::fs::write(&path, encode(&samples, channels, rate)).unwrap();
        let mut reader = TrackReader::open(&path).unwrap();
        let mut chunk = Vec::new();
        let ch = usize::from(channels);
        let mut noise = Noise(42);
        let mut targets = vec![0, 1, 4_095, 4_096, rate as usize * 10, rate as usize * 10 - 1, frames - 1, frames / 2, 5];
        targets.extend((0..40).map(|_| (noise.next() as u16 as usize * 131) % frames));
        for target in targets {
            reader.seek(target as u64).unwrap();
            assert!(reader.read(&mut chunk).unwrap(), "cuadro {target}");
            let got: Vec<i16> = chunk.iter().map(|&s| (s * 32_768.0) as i16).collect();
            assert_eq!(got, samples[target * ch..target * ch + got.len()], "cuadro {target}");
        }
        // Desde un salto hasta el final, y al final mismo no queda nada.
        reader.seek((frames - 10_000) as u64).unwrap();
        assert_eq!(rest(&mut reader), samples[(frames - 10_000) * ch..]);
        for end in [frames as u64, u64::MAX] {
            reader.seek(end).unwrap();
            assert!(!reader.read(&mut chunk).unwrap());
        }
        // Y se puede volver.
        reader.seek(0).unwrap();
        assert_eq!(rest(&mut reader), samples);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn para_transcribir_entrega_lo_mismo_que_el_wav() {
    let dir = scratch("whisper");
    let wav = dir.join("mic.wav");
    for (channels, rate) in [(1u16, 16_000u32), (2, 48_000), (1, 96_000)] {
        write_wav(&wav, &signal(Shape::Voice, rate as usize * 2 + 33, usize::from(channels)), channels, rate);
        let (pcm, len) = (load_wav_mono_16k(&wav).unwrap(), wav_len_16k(&wav).unwrap());
        let flac = compress(&wav, &always).unwrap().expect("convenía").path;
        assert_eq!(load_wav_mono_16k(&flac).unwrap(), pcm, "rate={rate}");
        assert_eq!(wav_len_16k(&flac).unwrap(), len);
        std::fs::remove_file(&flac).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Las muestras según otra herramienta; `None` si no está instalada.
fn decoded_by(tool: &str, flac: &Path, out: &Path) -> Option<Vec<i16>> {
    let _ = std::fs::remove_file(out);
    let mut command = Command::new(tool);
    match tool {
        "ffmpeg" => {
            command.args(["-v", "error", "-xerror", "-i"]).arg(flac).args(["-c:a", "pcm_s16le"]).arg(out);
        }
        _ => {
            command.args(["-f", "WAVE", "-d", "LEI16"]).arg(flac).arg(out);
        }
    }
    let output = command.output().ok()?;
    assert!(output.status.success(), "{tool}: {}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stderr.is_empty() || tool != "ffmpeg", "{tool}: {}", String::from_utf8_lossy(&output.stderr));
    Some(hound::WavReader::open(out).unwrap().samples::<i16>().map(|s| s.unwrap()).collect())
}

#[test]
fn otras_herramientas_lo_decodifican_igual() {
    let dir = scratch("herramientas");
    let (path, out) = (dir.join("mic.flac"), dir.join("vuelta.wav"));
    for (shape, channels, rate) in [(Shape::Mixed, 2u16, 48_000u32), (Shape::Voice, 1, 16_000), (Shape::Extremes, 2, 96_000)] {
        let samples = signal(shape, 70_001, usize::from(channels));
        std::fs::write(&path, encode(&samples, channels, rate)).unwrap();
        for tool in ["ffmpeg", "afconvert"] {
            if let Some(got) = decoded_by(tool, &path, &out) {
                assert_eq!(got, samples, "{tool} {shape:?}");
            }
        }
        // El MD5 del encabezado es el del audio.
        let header = std::fs::read(&path).unwrap();
        let md5: String = header[26..42].iter().map(|b| format!("{b:02x}")).collect();
        let theirs = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&path).args(["-c:a", "pcm_s16le", "-f", "md5", "-"]).output();
        if let Ok(output) = theirs {
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), format!("MD5={md5}"), "{shape:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
