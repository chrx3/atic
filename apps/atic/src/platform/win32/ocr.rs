//! «Texto» del estante: el OCR que trae Windows (`Windows.Media.Ocr`), en el
//! idioma del perfil del usuario y, si ese no es español ni inglés, también
//! en uno de esos (el que esté instalado); vale la lectura que saque más.
//! Sin modelos ni dependencias aparte.
//!
//! Las líneas se ordenan y se unen en párrafos con la misma lógica que en
//! macOS (`macos/ocr/layout.rs`, Rust puro).

use std::sync::OnceLock;

use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

#[path = "../macos/ocr/layout.rs"]
mod layout;

/// Una palabra leída y su caja, en píxeles de la imagen.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Lee el texto de una imagen BGRA en orden de lectura, con los párrafos
/// unidos. Corre en un hilo de fondo.
pub fn recognize(width: u32, height: u32, bgra: &[u8]) -> Result<String, String> {
    let lines = read(width, height, bgra)?;
    let pieces = lines
        .into_iter()
        .filter_map(|line| {
            let (x, y, w, h) = union(&line.words)?;
            Some(layout::Piece { text: line.text, x, y, w, h })
        })
        .collect();
    Ok(layout::text(pieces))
}

/// Para lo que se guarda (el texto de las imágenes del portapapeles), en un
/// hilo de fondo de baja prioridad. Windows no tiene modo rápido y preciso:
/// es lo mismo que `recognize`.
pub fn recognize_in_background(width: u32, height: u32, bgra: &[u8]) -> Result<String, String> {
    recognize(width, height, bgra)
}

/// Las líneas leídas, cada una con sus palabras y dónde están (para tapar
/// justo lo que hay que tapar). Corre en un hilo de fondo.
pub fn recognize_lines(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<Vec<Word>>, String> {
    let lines = read(width, height, bgra)?;
    Ok(lines.into_iter().map(|line| line.words).collect())
}

/// Una línea leída: su texto y sus palabras, en píxeles de la imagen original.
struct Line {
    text: String,
    words: Vec<Word>,
}

fn fail(error: windows::core::Error) -> String {
    error.message().to_string()
}

/// La caja que junta todas las palabras de una línea: (x, y, ancho, alto).
fn union(words: &[Word]) -> Option<(f64, f64, f64, f64)> {
    let first = words.first()?;
    let (mut left, mut top) = (first.x, first.y);
    let (mut right, mut bottom) = (first.x + first.w, first.y + first.h);
    for word in &words[1..] {
        left = left.min(word.x);
        top = top.min(word.y);
        right = right.max(word.x + word.w);
        bottom = bottom.max(word.y + word.h);
    }
    Some((left as f64, top as f64, (right - left) as f64, (bottom - top) as f64))
}

/// Lee con cada motor y se queda con la lectura que reconoció más.
fn read(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<Line>, String> {
    // El hilo de fondo puede no tener WinRT iniciado; si ya lo estaba, da igual.
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let engines = engines()?;
    let max = OcrEngine::MaxImageDimension().map_err(fail)?;
    let (bitmap, sx, sy) = bitmap(width, height, bgra, max)?;
    let mut best: Option<(usize, Vec<Line>)> = None;
    let mut last_error = None;
    for engine in &engines {
        let lines = match engine.RecognizeAsync(&bitmap).and_then(|op| op.get()) {
            Ok(result) => lines_of(&result, sx, sy)?,
            Err(error) => {
                last_error = Some(fail(error));
                continue;
            }
        };
        let score = score(&lines);
        // Ante un empate gana el primero (el del perfil).
        if best.as_ref().is_none_or(|(top, _)| score > *top) {
            best = Some((score, lines));
        }
    }
    match (best, last_error) {
        (Some((_, lines)), _) => Ok(lines),
        (None, Some(error)) => Err(error),
        (None, None) => Ok(Vec::new()),
    }
}

/// Cuánto se leyó: las letras y cifras de todas las palabras.
fn score(lines: &[Line]) -> usize {
    lines
        .iter()
        .flat_map(|line| &line.words)
        .map(|word| word.text.chars().filter(|c| c.is_alphanumeric()).count())
        .sum()
}

/// Las líneas de un resultado, con las cajas llevadas a la imagen original
/// (`sx`, `sy`: cuánto se achicó en cada eje).
fn lines_of(result: &OcrResult, sx: f32, sy: f32) -> Result<Vec<Line>, String> {
    let mut lines = Vec::new();
    for line in result.Lines().map_err(fail)? {
        let mut words = Vec::new();
        for word in line.Words().map_err(fail)? {
            let rect = word.BoundingRect().map_err(fail)?;
            words.push(Word {
                text: word.Text().map_err(fail)?.to_string_lossy(),
                x: rect.X * sx,
                y: rect.Y * sy,
                w: rect.Width * sx,
                h: rect.Height * sy,
            });
        }
        let text = line.Text().map_err(fail)?.to_string_lossy();
        if text.trim().is_empty() && words.is_empty() {
            continue;
        }
        lines.push(Line { text, words });
    }
    Ok(lines)
}

/// La imagen como `SoftwareBitmap`. Si pasa de `max` px por lado, achicada
/// (sin deformarla): Windows no lee imágenes más grandes. Devuelve además
/// cuánto hay que multiplicar las cajas en x e y para volver al original.
fn bitmap(width: u32, height: u32, bgra: &[u8], max: u32) -> Result<(SoftwareBitmap, f32, f32), String> {
    let len = width as usize * height as usize * 4;
    if width == 0 || height == 0 || bgra.len() < len {
        return Err("la captura no tiene el tamaño esperado".into());
    }
    let bgra = &bgra[..len];
    let (w, h) = fit(width, height, max);
    let small;
    let pixels: &[u8] = if (w, h) == (width, height) {
        bgra
    } else {
        // El orden de los canales da igual para achicar.
        let image = image::RgbaImage::from_raw(width, height, bgra.to_vec()).ok_or("la captura no tiene el tamaño esperado")?;
        small = image::imageops::resize(&image, w, h, image::imageops::FilterType::Triangle).into_raw();
        &small
    };
    let writer = DataWriter::new().map_err(fail)?;
    writer.WriteBytes(pixels).map_err(fail)?;
    let buffer = writer.DetachBuffer().map_err(fail)?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(fail)?;
    Ok((bitmap, width as f32 / w as f32, height as f32 / h as f32))
}

/// El tamaño que cabe en `max` px por lado, con la misma proporción.
fn fit(width: u32, height: u32, max: u32) -> (u32, u32) {
    let max = max.max(1);
    if width <= max && height <= max {
        return (width, height);
    }
    let scale = max as f64 / width.max(height) as f64;
    let side = |n: u32| ((n as f64 * scale).floor() as u32).clamp(1, max);
    (side(width), side(height))
}

/// Siempre se prueban: el usuario escribe en español y casi toda la interfaz
/// que captura tiene inglés.
const ALWAYS: [&str; 2] = ["es", "en"];

/// Los motores, el del perfil primero. Se crean una vez: `OcrEngine` es
/// ágil (`Send + Sync`) y crearlo carga el modelo del idioma.
fn engines() -> Result<Vec<OcrEngine>, String> {
    static ENGINES: OnceLock<Vec<OcrEngine>> = OnceLock::new();
    if let Some(engines) = ENGINES.get() {
        return Ok(engines.clone());
    }
    let mut engines = Vec::new();
    // Sin ningún idioma del perfil instalado para OCR, da error o nulo.
    let profile = OcrEngine::TryCreateFromUserProfileLanguages().ok();
    let profile_tag = profile
        .as_ref()
        .and_then(|engine| engine.RecognizerLanguage().ok())
        .and_then(|language| language.LanguageTag().ok())
        .map(|tag| tag.to_string_lossy());
    engines.extend(profile);
    let available: Vec<String> = OcrEngine::AvailableRecognizerLanguages()
        .map(|list| list.into_iter().filter_map(|language| language.LanguageTag().ok()).map(|tag| tag.to_string_lossy()).collect())
        .unwrap_or_default();
    for tag in extra_languages(profile_tag.as_deref(), &available) {
        let engine = Language::CreateLanguage(&HSTRING::from(tag.as_str())).and_then(|language| OcrEngine::TryCreateFromLanguage(&language));
        match engine {
            Ok(engine) => engines.push(engine),
            Err(error) => tracing::warn!(%tag, error = %fail(error), "ocr: no se pudo crear el motor"),
        }
    }
    if engines.is_empty() {
        return Err(crate::i18n::t("pill.platform.ocrUnavailable").into());
    }
    // Solo se guarda lo que anduvo: un fallo pasajero se reintenta la próxima vez.
    Ok(ENGINES.get_or_init(|| engines).clone())
}

/// La lengua de una etiqueta BCP 47 (`es-CL` → `es`).
fn base(tag: &str) -> String {
    tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase()
}

/// Qué otro idioma probar además del perfil (`profile`): si el perfil no es
/// español ni inglés (o no hay motor del perfil), el primero de `ALWAYS` que
/// esté instalado. Solo uno: cada motor más es otra lectura completa, y el de
/// español lee bien el inglés.
fn extra_languages(profile: Option<&str>, available: &[String]) -> Vec<String> {
    if profile.is_some_and(|tag| ALWAYS.contains(&base(tag).as_str())) {
        return Vec::new();
    }
    ALWAYS
        .iter()
        .find_map(|want| available.iter().find(|tag| base(tag) == *want))
        .cloned()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|tag| tag.to_string()).collect()
    }

    #[test]
    fn perfil_en_espanol_o_ingles_no_suma_motores() {
        assert!(extra_languages(Some("es-CL"), &tags(&["es-ES", "en-US"])).is_empty());
        assert!(extra_languages(Some("en-US"), &tags(&["es-ES", "en-US"])).is_empty());
    }

    #[test]
    fn otro_perfil_suma_espanol_y_si_no_hay_ingles() {
        assert_eq!(extra_languages(Some("fr-FR"), &tags(&["fr-FR", "en-US", "es-MX"])), ["es-MX"]);
        assert_eq!(extra_languages(Some("de-DE"), &tags(&["de-DE", "en-GB"])), ["en-GB"]);
        assert!(extra_languages(Some("ja"), &tags(&["ja"])).is_empty());
    }

    #[test]
    fn sin_motor_del_perfil_igual_prueba_espanol() {
        assert_eq!(extra_languages(None, &tags(&["en-US", "es-ES"])), ["es-ES"]);
    }

    #[test]
    fn achicar_mantiene_la_proporcion() {
        assert_eq!(fit(800, 600, 10_000), (800, 600));
        assert_eq!(fit(20_000, 5_000, 10_000), (10_000, 2_500));
        assert_eq!(fit(3_000, 30_000, 10_000), (1_000, 10_000));
        assert_eq!(fit(100_000, 1, 10_000), (10_000, 1));
    }

    #[test]
    fn la_caja_de_la_linea_junta_sus_palabras() {
        let word = |x: f32, y: f32, w: f32, h: f32| Word { text: "a".into(), x, y, w, h };
        assert_eq!(union(&[word(10.0, 5.0, 20.0, 10.0), word(40.0, 3.0, 10.0, 14.0)]), Some((10.0, 3.0, 40.0, 14.0)));
        assert_eq!(union(&[]), None);
    }
}
