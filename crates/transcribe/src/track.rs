//! Las pistas de una reunión (`mic`, `system`): se graban en WAV y, ya
//! transcritas, quedan en FLAC, que ocupa ~10 veces menos sin perder calidad.
//!
//! La fila de la reunión sigue diciendo `mic.wav`: eso significa «hay pista de
//! micrófono», y el archivo se busca con [`track_path`] (o [`current_path`]).
//! Todo lo que lee una pista lo hace con [`TrackReader`], que abre las dos formas.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use crate::error::{Result, TranscribeError};
use crate::{checkpoint, flac};

/// Lo que se ahorró con una pista.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compressed {
    pub path: PathBuf,
    pub before: u64,
    pub after: u64,
}

/// La pista `stem` (`"mic"` o `"system"`) de la carpeta de una reunión, esté en
/// el formato que esté. Mientras exista el WAV manda él: el FLAC puede estar a medias.
pub fn track_path(dir: &Path, stem: &str) -> Option<PathBuf> {
    ["wav", "flac"].iter().map(|ext| dir.join(format!("{stem}.{ext}"))).find(|path| path.is_file())
}

/// Dónde está ahora la pista que se llamaba `path`: ahí mismo, o comprimida al
/// lado desde que se anotó la ruta.
pub fn current_path(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    track_path(path.parent()?, path.file_stem()?.to_str()?)
}

/// Si el archivo es un FLAC, mirando cómo empieza.
pub(crate) fn is_flac(path: &Path) -> bool {
    let mut marker = [0u8; 4];
    File::open(path).and_then(|mut file| file.read_exact(&mut marker)).is_ok() && &marker == b"fLaC"
}

// --- Leer ----------------------------------------------------------------------------

/// Cuántos cuadros entrega cada lectura de un WAV.
const WAV_FRAMES: usize = 4096;

/// Una pista abierta, WAV o FLAC: entrega trozos de muestras `f32` entrelazadas
/// y salta a cualquier cuadro sin cargarla entera.
pub struct TrackReader {
    rate: u32,
    channels: u16,
    frames: u64,
    source: Source,
}

enum Source {
    Wav { reader: hound::WavReader<BufReader<File>>, float: bool, scale: f32 },
    Flac(Box<Flac>),
}

struct Flac {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    /// Cuadros que sobran al comienzo del bloque al que se saltó.
    skip: u64,
    ended: bool,
}

fn decode_error(error: impl std::fmt::Display) -> TranscribeError {
    TranscribeError::AudioDecode(error.to_string())
}

impl TrackReader {
    pub fn open(path: &Path) -> Result<Self> {
        if is_flac(path) {
            return Self::open_flac(path);
        }
        let reader = hound::WavReader::open(path)?;
        let spec = reader.spec();
        Ok(Self {
            rate: spec.sample_rate,
            channels: spec.channels.max(1),
            frames: u64::from(reader.duration()),
            source: Source::Wav {
                float: spec.sample_format == hound::SampleFormat::Float,
                scale: 1.0 / (1u64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32,
                reader,
            },
        })
    }

    fn open_flac(path: &Path) -> Result<Self> {
        let stream = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("flac");
        let format = symphonia::default::get_probe()
            .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
            .map_err(decode_error)?;
        let track = format.default_track(TrackType::Audio).ok_or_else(|| decode_error("FLAC sin audio"))?;
        let (track_id, frames) = (track.id, track.num_frames);
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or_else(|| decode_error("FLAC sin parámetros"))?;
        let rate = params.sample_rate.ok_or_else(|| decode_error("FLAC sin frecuencia"))?;
        let channels = params.channels.as_ref().map_or(0, |c| c.count()) as u16;
        let frames = frames.ok_or_else(|| decode_error("FLAC sin largo"))?;
        if channels == 0 {
            return Err(decode_error("FLAC sin canales"));
        }
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(decode_error)?;
        Ok(Self {
            rate,
            channels,
            frames,
            source: Source::Flac(Box::new(Flac { format, decoder, track_id, skip: 0, ended: false })),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Cuadros que dice tener (una muestra por canal cada uno).
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// La próxima lectura parte en el cuadro `frame`.
    pub fn seek(&mut self, frame: u64) -> Result<()> {
        let frame = frame.min(self.frames);
        match &mut self.source {
            Source::Wav { reader, .. } => reader.seek(frame as u32)?,
            Source::Flac(flac) => {
                flac.ended = frame >= self.frames;
                if flac.ended {
                    return Ok(());
                }
                let to = SeekTo::Timestamp { ts: Timestamp::new(frame as i64), track_id: flac.track_id };
                let seeked = flac.format.seek(SeekMode::Accurate, to).map_err(decode_error)?;
                flac.decoder.reset();
                flac.skip = frame.saturating_sub(seeked.actual_ts.get().max(0) as u64);
            }
        }
        Ok(())
    }

    /// Reemplaza `out` con el próximo trozo (cuadros enteros); `false` si ya no queda.
    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        out.clear();
        let channels = usize::from(self.channels);
        match &mut self.source {
            Source::Wav { reader, float, scale } => {
                // Un WAV cortado termina donde se puede leer.
                let want = WAV_FRAMES * channels;
                if *float {
                    out.extend(reader.samples::<f32>().take(want).map_while(std::result::Result::ok));
                } else {
                    let scale = *scale;
                    out.extend(reader.samples::<i32>().take(want).map_while(std::result::Result::ok).map(|s| s as f32 * scale));
                }
                out.truncate(out.len() - out.len() % channels);
            }
            Source::Flac(flac) => {
                while out.is_empty() && !flac.ended {
                    let Some(packet) = flac.format.next_packet().map_err(decode_error)? else {
                        flac.ended = true;
                        break;
                    };
                    if packet.track_id != flac.track_id {
                        continue;
                    }
                    let decoded = flac.decoder.decode(&packet).map_err(decode_error)?;
                    decoded.copy_to_vec_interleaved(out);
                    let skip = flac.skip.min((out.len() / channels) as u64);
                    out.drain(..skip as usize * channels);
                    flac.skip -= skip;
                }
            }
        }
        Ok(!out.is_empty())
    }
}

// --- Comprimir -------------------------------------------------------------------------

/// Pasa `wav` a FLAC al lado, comprueba decodificándolo que tiene las mismas
/// muestras y recién ahí borra el WAV. `None` si no convenía o si `keep_going`
/// dijo que no: entonces el WAV queda intacto.
///
/// Un WAV de 16 bits queda exacto; uno antiguo en `f32` se pasa a 16 bits como
/// graba Atic hoy. No se toca un WAV cuyo encabezado no calza con el archivo
/// (una grabación cortada sin reparar, o de más de 4 GiB). No lo llames dos veces
/// a la vez sobre la misma pista.
pub fn compress(wav: &Path, keep_going: &dyn Fn() -> bool) -> Result<Option<Compressed>> {
    let before = std::fs::metadata(wav)?;
    let Some(header) = WavHeader::read(wav, before.len())? else {
        return Ok(None);
    };
    // Al convertir de `f32` cambian un poco las muestras: lo que Groq ya
    // transcribió de la pista dejaría de calzar y se subiría de nuevo.
    if header.data_len == 0 || (header.float && checkpoint::partial_path(wav).exists()) {
        return Ok(None);
    }
    let dest = wav.with_extension("flac");
    let part = wav.with_extension("flac.part");
    let made = write_verified(wav, &header, &part, &before, keep_going).and_then(|after| {
        let Some(after) = after else {
            return Ok(None);
        };
        std::fs::rename(&part, &dest)?;
        Ok(Some(after))
    });
    let after = match made {
        Ok(Some(after)) => after,
        other => {
            let _ = std::fs::remove_file(&part);
            return other.map(|_| None);
        }
    };
    // El nombre nuevo tiene que estar en disco antes de soltar el viejo.
    sync_dir(wav)?;
    // Si no se puede borrar quedan los dos: manda el WAV y se rehace después.
    std::fs::remove_file(wav)?;
    Ok(Some(Compressed { path: dest, before: before.len(), after }))
}

#[cfg(unix)]
fn sync_dir(file: &Path) -> std::io::Result<()> {
    match file.parent() {
        Some(dir) => File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

/// Windows no deja abrir una carpeta para sincronizarla.
#[cfg(not(unix))]
fn sync_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// El FLAC completo y comprobado en `part`; devuelve cuánto pesa, o `None` si
/// no convenía o se canceló.
fn write_verified(
    wav: &Path,
    header: &WavHeader,
    part: &Path,
    before: &std::fs::Metadata,
    keep_going: &dyn Fn() -> bool,
) -> Result<Option<u64>> {
    // Un enlace con ese nombre escribiría en otra parte: se quita, no se sigue.
    match std::fs::remove_file(part) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let file = File::options().write(true).create_new(true).open(part)?;
    let frames = header.data_len / header.block_align();
    let mut encoder = flac::Encoder::new(BufWriter::new(file), header.rate, header.channels, frames)?;
    let mut pcm = header.pcm(wav)?;
    let mut block = Vec::new();
    while pcm.read(&mut block, flac::BLOCK * usize::from(header.channels))? {
        if !keep_going() {
            return Ok(None);
        }
        encoder.push(&block)?;
    }
    let file = encoder.finish()?.into_inner().map_err(|e| e.into_error())?;
    // La fecha dice cuándo se grabó: la recuperación al arrancar la usa.
    file.set_modified(before.modified()?)?;
    file.sync_all()?;
    let after = file.metadata()?.len();
    drop(file);
    if after >= before.len() || !verify(wav, header, part, keep_going)? {
        return Ok(None);
    }
    // Si alguien escribió el WAV mientras tanto, lo comprimido ya no es él.
    let now = std::fs::metadata(wav)?;
    let same = now.len() == before.len() && now.modified()? == before.modified()?;
    Ok((same && keep_going()).then_some(after))
}

/// Decodifica `part` entero y lo compara muestra por muestra con el WAV
/// convertido. `false` si se canceló; error si algo no calza.
fn verify(wav: &Path, header: &WavHeader, part: &Path, keep_going: &dyn Fn() -> bool) -> Result<bool> {
    let differs = || decode_error("el FLAC no quedó igual al WAV");
    let mut flac = TrackReader::open(part)?;
    let frames = header.data_len / header.block_align();
    if flac.sample_rate() != header.rate || flac.channels() != header.channels || flac.frames() != frames {
        return Err(differs());
    }
    let mut pcm = header.pcm(wav)?;
    let (mut got, mut want) = (Vec::new(), Vec::new());
    while flac.read(&mut got)? {
        if !keep_going() {
            return Ok(false);
        }
        pcm.read(&mut want, got.len())?;
        if want.len() != got.len() || got.iter().zip(&want).any(|(&g, &w)| g != f32::from(w) / 32_768.0) {
            return Err(differs());
        }
    }
    if pcm.remaining != 0 {
        return Err(differs());
    }
    Ok(true)
}

/// Lo que se necesita de un WAV para comprimirlo.
struct WavHeader {
    float: bool,
    channels: u16,
    rate: u32,
    data_start: u64,
    data_len: u64,
}

impl WavHeader {
    /// `None` si no es un WAV de 16 bits o `f32`, mono o estéreo, o si sus
    /// largos no calzan con los `len` bytes del archivo.
    fn read(path: &Path, len: u64) -> std::io::Result<Option<Self>> {
        let mut file = File::open(path)?;
        let mut head = [0u8; 12];
        if len < 12 {
            return Ok(None);
        }
        file.read_exact(&mut head)?;
        let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" || size + 8 != len {
            return Ok(None);
        }
        let (mut format, mut data) = (None, None);
        let mut offset = 12u64;
        while offset + 8 <= len {
            file.seek(SeekFrom::Start(offset))?;
            let mut chunk = [0u8; 8];
            file.read_exact(&mut chunk)?;
            let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
            if offset + 8 + size > len {
                return Ok(None);
            }
            match &chunk[0..4] {
                b"fmt " if size >= 16 => {
                    let mut fmt = [0u8; 40];
                    let take = size.min(40) as usize;
                    file.read_exact(&mut fmt[..take])?;
                    let word = |at: usize| u16::from_le_bytes([fmt[at], fmt[at + 1]]);
                    let (mut tag, channels, bits) = (word(0), word(2), word(14));
                    // Extensible: el formato de verdad va más adentro.
                    if tag == 0xFFFE && take == 40 && word(18) == bits {
                        tag = word(24);
                    }
                    let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
                    let float = match (tag, bits) {
                        (1, 16) => false,
                        (3, 32) => true,
                        _ => return Ok(None),
                    };
                    if !(1..=2).contains(&channels) || word(12) != channels * (bits / 8) || rate == 0 || rate > flac::MAX_RATE {
                        return Ok(None);
                    }
                    format = Some((float, channels, rate));
                }
                b"data" if data.is_none() => data = Some((offset + 8, size)),
                _ => {}
            }
            offset += 8 + size + (size & 1);
        }
        // Lo que sobra (o falta, fuera del byte de relleno) es audio que el
        // encabezado no cuenta.
        if offset != len && offset != len + 1 {
            return Ok(None);
        }
        let (Some((float, channels, rate)), Some((data_start, data_len))) = (format, data) else {
            return Ok(None);
        };
        let header = Self { float, channels, rate, data_start, data_len };
        Ok((data_len % header.block_align() == 0).then_some(header))
    }

    fn block_align(&self) -> u64 {
        u64::from(self.channels) * if self.float { 4 } else { 2 }
    }

    fn pcm(&self, path: &Path) -> std::io::Result<Pcm> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(self.data_start))?;
        let width = if self.float { 4 } else { 2 };
        Ok(Pcm { file, remaining: self.data_len / width, float: self.float, bytes: Vec::new() })
    }
}

/// Las muestras de un WAV ya en 16 bits, por trozos.
struct Pcm {
    file: File,
    /// Muestras que faltan.
    remaining: u64,
    float: bool,
    bytes: Vec<u8>,
}

impl Pcm {
    /// Reemplaza `out` con hasta `max` muestras; `false` si ya no queda.
    fn read(&mut self, out: &mut Vec<i16>, max: usize) -> std::io::Result<bool> {
        out.clear();
        let count = self.remaining.min(max as u64) as usize;
        self.bytes.resize(count * if self.float { 4 } else { 2 }, 0);
        self.file.read_exact(&mut self.bytes)?;
        self.remaining -= count as u64;
        if self.float {
            // Igual que `atic-audio` al grabar.
            out.extend(self.bytes.chunks_exact(4).map(|b| {
                let sample = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
            }));
        } else {
            out.extend(self.bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        }
        Ok(count > 0)
    }
}

#[cfg(test)]
#[path = "track_tests.rs"]
mod tests;
