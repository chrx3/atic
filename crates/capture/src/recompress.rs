//! Achicar un PNG sin tocar sus píxeles, para que capturas y portapapeles
//! ocupen menos: mejor compresión, filtro adaptativo y sin canal alfa si todo
//! es opaco. Lo que describe la imagen (densidad, perfil de color, gamma, EXIF)
//! se conserva tal cual, trozo por trozo.

use std::io::Write as _;
use std::path::Path;
use std::time::SystemTime;

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Lo mínimo que tiene que bajar para que valga reescribir el archivo, en %.
const MIN_GAIN_PERCENT: u64 = 5;
/// Más grande que esto no se abre: decodificarlo pide demasiada memoria.
const MAX_PIXELS: u64 = 80_000_000;
/// Cómo terminan los temporales de [`replace_unchanged`].
pub const TEMP_SUFFIX: &str = ".recompress.tmp";

/// El mismo PNG en menos bytes. `None` si no es un PNG que se sepa rehacer sin
/// perder nada (RGB o RGBA de 8 bits, sin animación) o si no baja al menos un
/// 5 %. Lo que devuelve ya se decodificó y tiene los mismos píxeles RGBA.
pub fn recompress_png(original: &[u8]) -> Option<Vec<u8>> {
    let chunks = chunks(original)?;
    let header = chunks.first().filter(|chunk| &chunk.kind == b"IHDR" && chunk.data.len() == 13)?;
    let width = u32::from_be_bytes(header.data[0..4].try_into().ok()?);
    let height = u32::from_be_bytes(header.data[4..8].try_into().ok()?);
    let (depth, color) = (header.data[8], header.data[9]);
    // 2 es RGB y 6 es RGBA. El resto (paleta, grises, 16 bits) no sale de Atic.
    if depth != 8 || !matches!(color, 2 | 6) || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    // Un PNG animado perdería sus cuadros; en RGB, `tRNS` es transparencia.
    if chunks.iter().any(|chunk| &chunk.kind == b"acTL" || &chunk.kind == b"tRNS") {
        return None;
    }
    let pixels = decode_rgba(original)?;
    if pixels.0 != width || pixels.1 != height {
        return None;
    }
    let rgba = &pixels.2;

    // Opaca, va en RGB: el canal alfa solo ocupa.
    let (encoded, new_color) = if rgba.chunks_exact(4).all(|pixel| pixel[3] == 255) {
        let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|pixel| [pixel[0], pixel[1], pixel[2]]).collect();
        (encode(width, height, png::ColorType::Rgb, &rgb)?, 2)
    } else {
        (encode(width, height, png::ColorType::Rgba, rgba)?, 6)
    };
    let result = splice(&chunks, &encoded, color != new_color)?;
    if result.len() as u64 * 100 > original.len() as u64 * (100 - MIN_GAIN_PERCENT) {
        return None;
    }
    // La red de seguridad: si no salen los mismos píxeles, no se toca.
    (decode_rgba(&result)? == pixels).then_some(result)
}

/// Deja `data` en `path` solo si sigue siendo el archivo que se leyó (mismo
/// largo y misma fecha) y conservando esa fecha, que mira la limpieza por
/// antigüedad. Escribe al lado y renombra. `false`: se borró o cambió entre
/// medio, y no se toca.
pub fn replace_unchanged(path: &Path, data: &[u8], len: u64, modified: SystemTime) -> std::io::Result<bool> {
    let unchanged = || {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.len() == len && meta.modified().is_ok_and(|at| at == modified))
    };
    let Some(name) = path.file_name() else {
        return Ok(false);
    };
    let tmp = path.with_file_name(format!(".{}{TEMP_SUFFIX}", name.to_string_lossy()));
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(data)?;
        file.set_modified(modified)?;
        file.sync_all()?;
        // Se mira lo último antes de renombrar: lo borrado no vuelve a aparecer.
        if !unchanged() {
            return Ok(false);
        }
        std::fs::rename(&tmp, path).map(|()| true)
    })();
    if !matches!(written, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

struct Chunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    /// El trozo entero: largo, tipo, datos y CRC.
    raw: &'a [u8],
}

/// Los trozos de un PNG hasta `IEND`; `None` si está cortado.
fn chunks(bytes: &[u8]) -> Option<Vec<Chunk<'_>>> {
    let mut rest = bytes.strip_prefix(SIGNATURE.as_slice())?;
    let mut out = Vec::new();
    loop {
        let len = u32::from_be_bytes(rest.get(0..4)?.try_into().ok()?) as usize;
        let total = len.checked_add(12)?;
        let raw = rest.get(..total)?;
        let kind: [u8; 4] = raw[4..8].try_into().ok()?;
        out.push(Chunk { kind, data: &raw[8..8 + len], raw });
        if &kind == b"IEND" {
            return Some(out);
        }
        rest = &rest[total..];
    }
}

/// Los trozos auxiliares que siguen valiendo con los píxeles codificados de
/// nuevo: los de la norma y los marcados como «se puede copiar» (cuarta letra
/// minúscula). Fuera quedan, por ejemplo, el `iDOT` de Apple, que apunta a los
/// datos viejos.
fn keeps(kind: &[u8; 4], color_changed: bool) -> bool {
    if matches!(kind, b"IHDR" | b"IDAT" | b"IEND" | b"PLTE") {
        return false;
    }
    // `sBIT` tiene un byte por canal: sin alfa ya no calza.
    if color_changed && kind == b"sBIT" {
        return false;
    }
    let known = [
        b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCV", b"cLLI", b"bKGD", b"pHYs", b"sPLT", b"tIME",
        b"eXIf", b"tEXt", b"zTXt", b"iTXt",
    ];
    known.contains(&kind) || kind[3].is_ascii_lowercase()
}

/// `encoded` (cabecera y datos nuevos) con los trozos auxiliares de `original`,
/// cada uno antes o después de los datos como estaba.
fn splice(original: &[Chunk<'_>], encoded: &[u8], color_changed: bool) -> Option<Vec<u8>> {
    let new = chunks(encoded)?;
    let data_at = original.iter().position(|chunk| &chunk.kind == b"IDAT")?;
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(new.iter().find(|chunk| &chunk.kind == b"IHDR")?.raw);
    for chunk in original[..data_at].iter().filter(|chunk| keeps(&chunk.kind, color_changed)) {
        out.extend_from_slice(chunk.raw);
    }
    for chunk in new.iter().filter(|chunk| &chunk.kind == b"IDAT") {
        out.extend_from_slice(chunk.raw);
    }
    for chunk in original[data_at..].iter().filter(|chunk| keeps(&chunk.kind, color_changed)) {
        out.extend_from_slice(chunk.raw);
    }
    out.extend_from_slice(new.iter().find(|chunk| &chunk.kind == b"IEND")?.raw);
    Some(out)
}

fn encode(width: u32, height: u32, color: png::ColorType, pixels: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Best);
    encoder.set_filter(png::FilterType::Paeth);
    encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// Los píxeles en RGBA de un PNG RGB o RGBA de 8 bits.
fn decode_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = png::Decoder::new(bytes).read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks_exact(3).flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255]).collect(),
        _ => return None,
    };
    Some((info.width, info.height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un degradado sin comprimir bien (compresión rápida y sin filtro).
    fn sample(color: png::ColorType, alpha: impl Fn(u32) -> u8) -> (Vec<u8>, Vec<u8>) {
        let (w, h) = (96u32, 64u32);
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[x as u8, y as u8, (x + y) as u8]);
                if color == png::ColorType::Rgba {
                    pixels.push(alpha(x));
                }
            }
        }
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, w, h);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            encoder.set_filter(png::FilterType::NoFilter);
            encoder.set_adaptive_filter(png::AdaptiveFilterType::NonAdaptive);
            encoder.set_pixel_dims(Some(png::PixelDimensions { xppu: 5669, yppu: 5669, unit: png::Unit::Meter }));
            encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
            encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
        }
        (out, pixels)
    }

    fn kinds(bytes: &[u8]) -> Vec<String> {
        chunks(bytes).unwrap().iter().map(|c| String::from_utf8_lossy(&c.kind).into_owned()).collect()
    }

    fn color_of(bytes: &[u8]) -> u8 {
        chunks(bytes).unwrap()[0].data[9]
    }

    #[test]
    fn opaco_baja_sin_alfa_con_los_mismos_pixeles_y_sus_datos() {
        let (original, _) = sample(png::ColorType::Rgba, |_| 255);
        let small = recompress_png(&original).expect("baja");
        assert!(small.len() < original.len());
        assert_eq!(color_of(&small), 2);
        assert_eq!(decode_rgba(&small), decode_rgba(&original));
        let kinds = kinds(&small);
        assert!(kinds.contains(&"pHYs".to_string()), "{kinds:?}");
        assert!(kinds.contains(&"sRGB".to_string()), "{kinds:?}");
    }

    #[test]
    fn la_transparencia_se_conserva() {
        let (original, _) = sample(png::ColorType::Rgba, |x| x as u8);
        let small = recompress_png(&original).expect("baja");
        assert_eq!(color_of(&small), 6);
        assert_eq!(decode_rgba(&small), decode_rgba(&original));
    }

    #[test]
    fn lo_ya_achicado_no_se_reescribe() {
        let (original, _) = sample(png::ColorType::Rgb, |_| 255);
        let small = recompress_png(&original).expect("baja");
        assert_eq!(recompress_png(&small), None);
    }

    #[test]
    fn lo_que_no_es_png_o_esta_cortado_no_se_toca() {
        let (original, _) = sample(png::ColorType::Rgba, |_| 255);
        assert_eq!(recompress_png(b"no es un png"), None);
        assert_eq!(recompress_png(&original[..original.len() / 2]), None);
    }

    #[test]
    fn los_trozos_que_apuntan_a_los_datos_viejos_no_se_copian() {
        assert!(!keeps(b"iDOT", false));
        assert!(!keeps(b"IDAT", false));
        assert!(keeps(b"iCCP", true));
        assert!(keeps(b"gAMA", true));
        assert!(keeps(b"sBIT", false));
        assert!(!keeps(b"sBIT", true));
    }

    #[test]
    fn reemplaza_conservando_la_fecha_y_no_revive_lo_borrado() {
        let dir = std::env::temp_dir().join(format!("atic-recompress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        std::fs::write(&path, b"antes").unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        assert!(replace_unchanged(&path, b"ya", 5, modified).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"ya");
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);

        // Cambió desde que se leyó: queda como está.
        assert!(!replace_unchanged(&path, b"x", 5, modified).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"ya");
        // Borrado entre medio: no reaparece.
        std::fs::remove_file(&path).unwrap();
        assert!(!replace_unchanged(&path, b"x", 2, modified).unwrap());
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
