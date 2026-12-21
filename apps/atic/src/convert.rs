//! Transformador de formatos: lo que se suelta sobre la pill se convierte a otro
//! formato y el resultado queda junto al original, sin pisar nada.
//!
//! - Imágenes PNG↔JPG: el crate `image`. SVG: `usvg` + `resvg`.
//! - Otras imágenes y PDF (macOS): `sips`, que viene con el sistema.
//! - Audio y video: `ffmpeg`; sin él, macOS puede pasar audio a WAV y M4A con `afconvert`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};

use crate::i18n::{t, tf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetFormat {
    Jpg,
    Png,
    Webp,
    Pdf,
    Mp3,
    Wav,
    M4a,
    Ogg,
    Flac,
    Mp4,
    Mov,
    Gif,
}

impl TargetFormat {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Jpg => "JPG",
            Self::Png => "PNG",
            Self::Webp => "WEBP",
            Self::Pdf => "PDF",
            Self::Mp3 => "MP3",
            Self::Wav => "WAV",
            Self::M4a => "M4A",
            Self::Ogg => "OGG",
            Self::Flac => "FLAC",
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::Gif => "GIF",
        }
    }

    pub fn ext(&self) -> &'static str {
        match self {
            Self::Jpg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Pdf => "pdf",
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
            Self::Flac => "flac",
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Gif => "gif",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Image,
    Pdf,
    Audio,
    Video,
}

const IMAGE: [&str; 11] = ["png", "jpg", "jpeg", "webp", "heic", "heif", "bmp", "tif", "tiff", "gif", "svg"];
// Solo de entrada: `qta` (notas de voz del iPhone), `oga` (Telegram), `weba` (lo que graba un
// navegador), `m4b` (podcasts y audiolibros), `amr` y `caf`. Los abre `ffmpeg`; sin él, macOS
// pasa varios a WAV y M4A con `afconvert`.
const AUDIO: [&str; 18] = [
    "ogg", "oga", "mp3", "wav", "m4a", "aac", "flac", "opus", "aiff", "aif", "aifc", "wma", "qta", "weba", "m4b", "mka", "amr", "caf",
];
// `ts` no: chocaría con TypeScript.
const VIDEO: [&str; 12] = ["mp4", "mov", "mkv", "webm", "m4v", "avi", "wmv", "flv", "mpg", "mpeg", "mts", "m2ts"];

fn ext_of(path: &Path) -> String {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if ext == "jpeg" {
        "jpg".into()
    } else {
        ext
    }
}

fn kind_of(path: &Path) -> Option<Kind> {
    let ext = ext_of(path);
    let ext = ext.as_str();
    if IMAGE.contains(&ext) {
        Some(Kind::Image)
    } else if ext == "pdf" {
        Some(Kind::Pdf)
    } else if AUDIO.contains(&ext) {
        Some(Kind::Audio)
    } else if VIDEO.contains(&ext) {
        Some(Kind::Video)
    } else {
        None
    }
}

/// A qué formatos se pueden pasar estos archivos: según el tipo que tienen todos y
/// sin el formato que ya tienen. Mezclas de tipos, o un tipo desconocido, no ofrecen nada.
pub fn available_targets(paths: &[PathBuf]) -> Vec<TargetFormat> {
    let Some(first) = paths.first().and_then(|p| kind_of(p)) else {
        return Vec::new();
    };
    if paths.iter().any(|p| kind_of(p) != Some(first)) {
        return Vec::new();
    }
    let all: &[TargetFormat] = match first {
        Kind::Image => &[TargetFormat::Jpg, TargetFormat::Png, TargetFormat::Webp, TargetFormat::Pdf],
        Kind::Pdf => &[TargetFormat::Jpg, TargetFormat::Png],
        Kind::Audio => &[TargetFormat::Mp3, TargetFormat::Wav, TargetFormat::M4a, TargetFormat::Ogg, TargetFormat::Flac],
        Kind::Video => &[TargetFormat::Mp4, TargetFormat::Mov, TargetFormat::Gif, TargetFormat::Mp3, TargetFormat::Wav],
    };
    all.iter().copied().filter(|target| !paths.iter().all(|p| ext_of(p) == target.ext())).collect()
}

/// `<carpeta>/<nombre>.<ext>`; si existe, `<nombre> (2).<ext>`, `(3)`… Nunca pisa un archivo.
pub fn unique_output_path(input: &Path, ext: &str) -> PathBuf {
    let dir = input.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archivo".into());
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}).{ext}")))
        .find(|candidate| !candidate.exists())
        .unwrap_or(first)
}

/// Convierte cada archivo. Si fallan todos, devuelve el primer error; si alguno sale
/// bien, devuelve los que salieron y deja los fallos en el log.
pub fn convert_files(paths: Vec<PathBuf>, target: TargetFormat) -> Result<Vec<PathBuf>> {
    let mut done = Vec::new();
    let mut first_error = None;
    for path in &paths {
        match convert_one(path, target) {
            Ok(out) => done.push(out),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), path = %path.display(), "convertir: falló");
                first_error.get_or_insert(error);
            }
        }
    }
    match (done.is_empty(), first_error) {
        (true, Some(error)) => Err(error),
        (true, None) => bail!("No hay archivos para convertir"),
        _ => Ok(done),
    }
}

/// Convierte en un hilo de fondo, avisa el resultado y muestra el archivo nuevo.
pub fn convert_in_background(paths: Vec<PathBuf>, target: TargetFormat) {
    std::thread::spawn(move || match convert_files(paths, target) {
        Ok(outputs) => {
            let body = match outputs.as_slice() {
                [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                many => tf("pill.convert.doneMany", &[("count", &many.len())]),
            };
            crate::platform::tray_icon::notify(&tf("pill.convert.doneTitle", &[("format", &target.label())]), &body, false, None);
            if let Some(first) = outputs.first() {
                let _ = crate::paths::reveal(first);
            }
        }
        Err(error) => {
            crate::platform::tray_icon::notify(t("pill.convert.failedTitle"), &format!("{error:#}"), true, None);
        }
    });
}

fn convert_one(input: &Path, target: TargetFormat) -> Result<PathBuf> {
    let kind = kind_of(input).ok_or_else(|| anyhow!("{}", tf("pill.convert.unsupported", &[("name", &display_name(input))])))?;
    let output = unique_output_path(input, target.ext());
    let result = match kind {
        Kind::Image | Kind::Pdf => convert_image(input, &output, target, kind),
        Kind::Audio => convert_audio(input, &output, target),
        Kind::Video => convert_video(input, &output, target),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(&output);
    }
    result.map(|()| output)
}

fn display_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

// --- Imágenes y PDF ------------------------------------------------------------------

fn convert_image(input: &Path, output: &Path, target: TargetFormat, kind: Kind) -> Result<()> {
    let ext = ext_of(input);
    let raster_target = matches!(target, TargetFormat::Png | TargetFormat::Jpg);
    if kind == Kind::Image && raster_target {
        if matches!(ext.as_str(), "png" | "jpg") {
            return with_image_crate(input, output, target);
        }
        if ext == "svg" {
            return from_svg(input, output, target);
        }
    }
    if cfg!(target_os = "macos") && target != TargetFormat::Webp {
        let format = match target {
            TargetFormat::Jpg => "jpeg",
            TargetFormat::Png => "png",
            _ => "pdf",
        };
        if sips(input, output, format).is_ok() {
            return Ok(());
        }
    }
    if kind == Kind::Image {
        return ffmpeg(input, output, &[], target);
    }
    bail!("{}", tf("pill.convert.needTool", &[("format", &target.label())]))
}

fn sips(input: &Path, output: &Path, format: &str) -> Result<()> {
    let status = Command::new("/usr/bin/sips")
        .args(["-s", "format", format])
        .arg(input)
        .arg("--out")
        .arg(output)
        .output()
        .context("sips")?;
    if status.status.success() && output.exists() {
        Ok(())
    } else {
        bail!("sips falló: {}", String::from_utf8_lossy(&status.stderr).trim())
    }
}

fn with_image_crate(input: &Path, output: &Path, target: TargetFormat) -> Result<()> {
    let image = image::open(input).with_context(|| display_name(input))?;
    save_raster(image.to_rgba8(), output, target)
}

/// PNG conserva la transparencia; JPG la pone sobre fondo blanco.
fn save_raster(rgba: image::RgbaImage, output: &Path, target: TargetFormat) -> Result<()> {
    if target == TargetFormat::Png {
        rgba.save_with_format(output, image::ImageFormat::Png)?;
        return Ok(());
    }
    let (width, height) = rgba.dimensions();
    let mut rgb = image::RgbImage::new(width, height);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = u32::from(pixel[3]);
        let over_white = |c: u8| ((u32::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        rgb.put_pixel(x, y, image::Rgb([over_white(pixel[0]), over_white(pixel[1]), over_white(pixel[2])]));
    }
    let file = std::fs::File::create(output)?;
    let mut writer = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 92).encode_image(&rgb)?;
    Ok(())
}

fn from_svg(input: &Path, output: &Path, target: TargetFormat) -> Result<()> {
    let data = std::fs::read(input)?;
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).map_err(|e| anyhow!("SVG inválido: {e}"))?;
    let size = tree.size().to_int_size();
    let mut pixmap = tiny_skia::Pixmap::new(size.width().max(1), size.height().max(1)).ok_or_else(|| anyhow!("SVG sin tamaño"))?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    let mut rgba = image::RgbaImage::new(pixmap.width(), pixmap.height());
    for (pixel, source) in rgba.pixels_mut().zip(pixmap.pixels()) {
        let color = source.demultiply();
        *pixel = image::Rgba([color.red(), color.green(), color.blue(), color.alpha()]);
    }
    save_raster(rgba, output, target)
}

// --- Audio y video -------------------------------------------------------------------

fn convert_audio(input: &Path, output: &Path, target: TargetFormat) -> Result<()> {
    let codec: &[&str] = match target {
        TargetFormat::Mp3 => &["-vn", "-codec:a", "libmp3lame", "-q:a", "2"],
        TargetFormat::Wav => &["-vn", "-c:a", "pcm_s16le"],
        TargetFormat::M4a => &["-vn", "-c:a", "aac", "-b:a", "192k"],
        TargetFormat::Ogg => &["-vn", "-c:a", "libvorbis", "-q:a", "5"],
        _ => &["-vn", "-c:a", "flac"],
    };
    match ffmpeg(input, output, codec, target) {
        Err(error) if find_tool("ffmpeg").is_none() => afconvert(input, output, target).map_err(|_| error),
        other => other,
    }
}

fn convert_video(input: &Path, output: &Path, target: TargetFormat) -> Result<()> {
    let codec: &[&str] = match target {
        TargetFormat::Mov | TargetFormat::Mp4 => {
            &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "+faststart"]
        }
        TargetFormat::Gif => &["-vf", "fps=12,scale=640:-1:flags=lanczos", "-an", "-loop", "0"],
        TargetFormat::Mp3 => &["-vn", "-codec:a", "libmp3lame", "-q:a", "2"],
        _ => &["-vn", "-c:a", "pcm_s16le"],
    };
    ffmpeg(input, output, codec, target)
}

/// macOS: pasar audio a WAV o M4A sin ffmpeg.
fn afconvert(input: &Path, output: &Path, target: TargetFormat) -> Result<()> {
    let args: &[&str] = match target {
        TargetFormat::Wav => &["-f", "WAVE", "-d", "LEI16"],
        TargetFormat::M4a => &["-f", "m4af", "-d", "aac"],
        _ => bail!("sin afconvert"),
    };
    let out = Command::new("/usr/bin/afconvert").args(args).arg(input).arg(output).output()?;
    if out.status.success() {
        Ok(())
    } else {
        bail!("afconvert falló")
    }
}

fn ffmpeg(input: &Path, output: &Path, options: &[&str], target: TargetFormat) -> Result<()> {
    let tool = find_tool("ffmpeg").ok_or_else(|| anyhow!("{}", tf("pill.convert.needFfmpeg", &[("format", &target.label())])))?;
    let result = Command::new(tool)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-n"])
        .arg("-i")
        .arg(input)
        .args(options)
        .arg(output)
        .output()
        .context("ffmpeg")?;
    if result.status.success() && output.exists() {
        Ok(())
    } else {
        let detail = String::from_utf8_lossy(&result.stderr);
        bail!("{}", tf("pill.convert.ffmpegFailed", &[("name", &display_name(input)), ("detail", &detail.trim().lines().last().unwrap_or(""))]))
    }
}

/// El programa en el `PATH` o en los lugares de siempre de Homebrew.
fn find_tool(name: &str) -> Option<PathBuf> {
    let from_path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    let fixed = ["/opt/homebrew/bin", "/usr/local/bin"].into_iter().map(PathBuf::from);
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    from_path.chain(fixed).map(|dir| dir.join(&exe)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn labels(paths: &[PathBuf]) -> Vec<&'static str> {
        available_targets(paths).iter().map(TargetFormat::label).collect()
    }

    #[test]
    fn imagenes_no_ofrecen_su_propio_formato() {
        assert_eq!(labels(&paths(&["/a/foto.png"])), ["JPG", "WEBP", "PDF"]);
        assert_eq!(labels(&paths(&["/a/foto.JPEG"])), ["PNG", "WEBP", "PDF"]);
        assert_eq!(labels(&paths(&["/a/logo.svg"])), ["JPG", "PNG", "WEBP", "PDF"]);
    }

    #[test]
    fn pdf_audio_y_video() {
        assert_eq!(labels(&paths(&["/a/doc.pdf"])), ["JPG", "PNG"]);
        assert_eq!(labels(&paths(&["/a/voz.ogg"])), ["MP3", "WAV", "M4A", "FLAC"]);
        assert_eq!(labels(&paths(&["/a/peli.mp4"])), ["MOV", "GIF", "MP3", "WAV"]);
        assert_eq!(labels(&paths(&["/a/peli.mkv"])), ["MP4", "MOV", "GIF", "MP3", "WAV"]);
        // Las que llegan de otras apps y equipos: Telegram, el iPhone, un navegador, una cámara.
        for voz in ["/a/voz.oga", "/a/nota.qta", "/a/grabacion.weba", "/a/libro.m4b"] {
            assert_eq!(labels(&paths(&[voz])), ["MP3", "WAV", "M4A", "OGG", "FLAC"], "{voz}");
        }
        for video in ["/a/clip.wmv", "/a/camara.MTS", "/a/viejo.mpg"] {
            assert_eq!(labels(&paths(&[video])), ["MP4", "MOV", "GIF", "MP3", "WAV"], "{video}");
        }
        assert!(labels(&paths(&["/a/main.ts"])).is_empty());
    }

    #[test]
    fn mezclas_y_desconocidos_no_ofrecen_nada() {
        assert!(labels(&paths(&["/a/foto.png", "/a/voz.mp3"])).is_empty());
        assert!(labels(&paths(&["/a/notas.txt"])).is_empty());
        assert!(labels(&[]).is_empty());
        assert_eq!(labels(&paths(&["/a/1.png", "/a/2.png"])), ["JPG", "WEBP", "PDF"]);
        // Con una mezcla de PNG y JPG, ninguno de los dos se descarta.
        assert_eq!(labels(&paths(&["/a/1.png", "/a/2.jpg"])), ["JPG", "PNG", "WEBP", "PDF"]);
    }

    #[test]
    fn la_salida_nunca_pisa_nada() {
        let dir = std::env::temp_dir().join(format!("atic-convert-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("foto.png");
        assert_eq!(unique_output_path(&input, "jpg"), dir.join("foto.jpg"));
        std::fs::write(dir.join("foto.jpg"), b"x").unwrap();
        assert_eq!(unique_output_path(&input, "jpg"), dir.join("foto (2).jpg"));
        std::fs::write(dir.join("foto (2).jpg"), b"x").unwrap();
        assert_eq!(unique_output_path(&input, "jpg"), dir.join("foto (3).jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn un_png_pasa_a_jpg_sobre_blanco() {
        let dir = std::env::temp_dir().join(format!("atic-convert-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("transparente.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 0])).save(&input).unwrap();
        let out = convert_files(vec![input.clone()], TargetFormat::Jpg).unwrap();
        assert_eq!(out, vec![dir.join("transparente.jpg")]);
        let jpg = image::open(&out[0]).unwrap().to_rgb8();
        assert!(jpg.pixels().all(|p| p.0.iter().all(|&c| c > 240)), "lo transparente debe quedar blanco");
        // Convertir de nuevo no pisa el resultado.
        let again = convert_files(vec![input], TargetFormat::Jpg).unwrap();
        assert_eq!(again, vec![dir.join("transparente (2).jpg")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
