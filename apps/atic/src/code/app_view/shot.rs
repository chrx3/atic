//! Las capturas: se achican, se codifican y quedan en disco, una carpeta por conversación,
//! para que la persona las vea en el hilo y en la tarjeta del subagente.

use std::path::{Path, PathBuf};
use std::sync::Once;

use image::{DynamicImage, ImageFormat};

/// Lo más que mide el lado largo de una captura.
const MAX_SIDE: u32 = 1600;
/// Sobre este peso, el PNG pasa a JPEG.
const MAX_BYTES: usize = 1_200_000;
/// Cuántas capturas se guardan por conversación.
const KEEP: usize = 40;
/// Las carpetas de conversaciones sin capturas nuevas en este plazo se borran.
const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Un recorte en fracciones de la imagen (0 a 1).
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Una captura lista: su archivo y lo que se le manda al agente.
#[derive(Clone, Debug)]
pub struct Shot {
    pub path: PathBuf,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// La carpeta de las capturas de Atic (`<datos>/app-view`).
pub fn root() -> Option<PathBuf> {
    crate::paths::atic_data_dir().map(|data| data.join("app-view"))
}

/// ¿Es un archivo de los nuestros? Lo que diga un agente no alcanza para abrir otra cosa.
pub fn is_capture(path: &Path) -> bool {
    root().is_some_and(|root| {
        path.starts_with(&root)
            && !path.components().any(|part| matches!(part, std::path::Component::ParentDir))
            && path.extension().is_some_and(|ext| ext == "png" || ext == "jpg")
    })
}

/// Un nombre de carpeta seguro para la clave de una conversación.
fn folder(key: &str) -> String {
    let name: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(80).collect();
    if name.is_empty() { "_".into() } else { name }
}

/// Recorta, achica y codifica.
pub fn encode(image: DynamicImage, region: Option<Region>) -> Result<(Vec<u8>, &'static str, u32, u32), String> {
    let image = match region {
        None => image,
        Some(region) => {
            let (w, h) = (f64::from(image.width()), f64::from(image.height()));
            let x = (region.x.clamp(0.0, 1.0) * w) as u32;
            let y = (region.y.clamp(0.0, 1.0) * h) as u32;
            let width = ((region.width.clamp(0.0, 1.0) * w).round() as u32).min(image.width().saturating_sub(x));
            let height = ((region.height.clamp(0.0, 1.0) * h).round() as u32).min(image.height().saturating_sub(y));
            if width == 0 || height == 0 {
                return Err("`region` queda fuera de la imagen: van en fracciones de 0 a 1".into());
            }
            image.crop_imm(x, y, width, height)
        }
    };
    let image = if image.width().max(image.height()) > MAX_SIDE { image.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle) } else { image };
    // Sin alfa: es la foto de una ventana.
    let image = DynamicImage::ImageRgb8(image.to_rgb8());
    let (width, height) = (image.width(), image.height());
    let write = |format: ImageFormat| -> Result<Vec<u8>, String> {
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, format).map_err(|error| format!("no se pudo codificar la captura: {error}"))?;
        Ok(out.into_inner())
    };
    let png = write(ImageFormat::Png)?;
    if png.len() <= MAX_BYTES {
        return Ok((png, "image/png", width, height));
    }
    Ok((write(ImageFormat::Jpeg)?, "image/jpeg", width, height))
}

/// Guarda la captura de la conversación `key` con la variante en el nombre.
pub fn save(key: &str, variant: &str, image: DynamicImage, region: Option<Region>) -> Result<Shot, String> {
    static CLEAN: Once = Once::new();
    let root = root().ok_or("no hay carpeta de datos")?;
    CLEAN.call_once(|| remove_old(&root, MAX_AGE));
    let dir = root.join(folder(key));
    std::fs::create_dir_all(&dir).map_err(|error| format!("no se pudo crear la carpeta de capturas: {error}"))?;
    let (bytes, mime, width, height) = encode(image, region)?;
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or_default();
    let name = if variant.is_empty() { "app" } else { variant };
    let path = dir.join(format!("{millis}-{name}.{}", if mime == "image/png" { "png" } else { "jpg" }));
    std::fs::write(&path, &bytes).map_err(|error| format!("no se pudo guardar la captura: {error}"))?;
    let all = list_in(&dir);
    for old in all.iter().take(all.len().saturating_sub(KEEP)) {
        let _ = std::fs::remove_file(old);
    }
    Ok(Shot { path, mime, bytes, width, height })
}

/// La variante de un archivo de captura (`<millis>-<variante>.png`).
pub fn variant_of(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    stem.split_once('-').map(|(_, variant)| variant).filter(|v| *v != "app").unwrap_or_default().to_string()
}

fn list_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| path.is_file()).collect();
    // El nombre empieza con la hora: ordenados, de la más antigua a la más nueva.
    files.sort();
    files
}

/// Las capturas guardadas de una conversación, de la más antigua a la más nueva. Toca el disco.
#[cfg(test)]
pub fn saved(key: &str) -> Vec<PathBuf> {
    root().map(|root| list_in(&root.join(folder(key)))).unwrap_or_default()
}

fn remove_old(root: &Path, max_age: std::time::Duration) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let recent = list_in(&path)
            .iter()
            .filter_map(|file| file.metadata().and_then(|meta| meta.modified()).ok())
            .any(|at| at.elapsed().map_or(true, |age| age < max_age));
        if path.is_dir() && !recent {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn una_captura_grande_se_achica_y_se_recorta() {
        let big = DynamicImage::new_rgba8(3200, 2000);
        let (_, mime, width, height) = encode(big.clone(), None).unwrap();
        assert_eq!((mime, width, height), ("image/png", 1600, 1000));
        let (_, _, width, height) = encode(big.clone(), Some(Region { x: 0.5, y: 0.0, width: 0.25, height: 0.1 })).unwrap();
        assert_eq!((width, height), (800, 200));
        assert!(encode(big, Some(Region { x: 1.0, y: 0.0, width: 0.5, height: 0.5 })).is_err());
    }

    #[test]
    fn se_guardan_con_su_variante_y_solo_se_abren_las_nuestras() {
        let shot = save("c1:prueba", "oscuro", DynamicImage::new_rgb8(10, 10), None).unwrap();
        assert!(is_capture(&shot.path));
        assert_eq!(variant_of(&shot.path), "oscuro");
        assert_eq!(saved("c1:prueba"), [shot.path.clone()]);
        assert!(!is_capture(Path::new("/etc/passwd.png")));
        assert!(!is_capture(&root().unwrap().join("..").join("config.png")));
        assert!(!is_capture(&root().unwrap().join("x").join("nota.json")));
        let _ = std::fs::remove_dir_all(shot.path.parent().unwrap());
    }
}
