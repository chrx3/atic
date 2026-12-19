//! Acciones de Capturas (dominio `capture`): sacar una foto de la pantalla o de una ventana sin
//! abrir la mira, ver qué ventanas hay y leer el texto de una imagen con el OCR del sistema
//! (fase F2 de `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! Corren en el hilo de la conexión del hub, no en el de la interfaz: la captura, el PNG y el
//! OCR son funciones de fondo (las mismas que usa la mira). A propósito aquí NO se pide el
//! permiso de Grabación de pantalla: si falta, la acción queda no disponible con el motivo
//! (`capture::freeze` y `ensure_screen_capture` abrirían Ajustes del Sistema por sorpresa).

use std::path::{Path, PathBuf};

use atic_capture::monitors::{self, MonitorInfo};
use atic_capture::windows::WindowCandidate;
use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};

/// Lo más pesado que se lee para el OCR: una captura 5K en PNG pesa menos que esto.
const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
/// El tope de píxeles de una imagen a leer, como en el OCR del clipboard: un PNG chico en
/// disco puede tener dimensiones enormes y llenar la memoria al decodificarlo.
pub(super) const MAX_IMAGE_PIXELS: u64 = 60_000_000;
/// Cuántas ventanas como mucho trae `capture.list_windows`.
const MAX_WINDOWS: usize = 60;
/// El texto del OCR se corta aquí para no llenar el contexto del agente.
const MAX_TEXT_CHARS: usize = 60_000;

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "capture.take",
            title: "Sacar una captura de pantalla",
            description: "Saca una captura en silencio (sin congelar la pantalla ni abrir la mira de Capturas), la guarda como PNG en la carpeta donde Atic guarda sus capturas y devuelve {path, width, height}. No toca el portapapeles. «target» es \"screen\" (por defecto: una pantalla entera) o \"window\" (una sola ventana, con «window_id» de capture.list_windows). «monitor» elige la pantalla por su número (0 es la primera de capture.list_windows → monitors; sin él, la principal) y solo vale con «screen». «include_cursor» dibuja el puntero (por defecto, lo que diga Ajustes). Ojo con las unidades: en macOS las coordenadas de las pantallas van en puntos y la imagen sale en píxeles nativos (el doble en Retina). Es sensible: Atic le pregunta al usuario antes porque fotografía lo que tiene en pantalla. Con el permiso de Grabación de pantalla de macOS sin dar, no está disponible. Combínala con phone.send_file para mandar una captura al celular, o con capture.ocr para leerle el texto.",
            input: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["screen", "window"], "description": "\"screen\" (por defecto) o \"window\"" },
                    "monitor": { "type": "integer", "description": "Número de la pantalla (0 = la primera; ver capture.list_windows). Solo con target screen; sin él, la principal" },
                    "window_id": { "type": "integer", "description": "Id de la ventana (de capture.list_windows). Obligatorio con target window" },
                    "include_cursor": { "type": "boolean", "description": "Dibujar el puntero en la captura (por defecto, lo que diga Ajustes)" },
                },
            }),
            risk: Risk::Sensitive,
            available: capture_available,
            run: take,
        },
        Action {
            id: "capture.list_windows",
            title: "Ver las ventanas abiertas",
            description: "Lista las ventanas que se pueden capturar ahora, de la de más al frente a la de más atrás: «id» (el que se pasa como window_id a capture.take), «app» (si se conoce), «title», «process_id» y «bounds». También trae las pantallas conectadas en «monitors» con su número («monitor»), si es la principal, su tamaño y su escala. Los títulos pueden mostrar lo que el usuario tiene abierto; en macOS necesitan el permiso de Grabación de pantalla (sin él, no está disponible). Úsala antes de capture.take con target window.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: capture_available,
            run: list_windows,
        },
        Action {
            id: "capture.ocr",
            title: "Leer el texto de una imagen",
            description: "Lee el texto de una imagen PNG o JPG que ya existe en este PC, con el OCR del sistema (Vision en macOS, Windows.Media.Ocr en Windows), y lo devuelve en «text» en orden de lectura, con el ancho y el alto de la imagen. «path» es la ruta absoluta. Con «detect_sensitive»: true suma «sensitive_areas»: los recuadros {x, y, w, h}, en píxeles de la imagen, donde hay datos que conviene tapar (correos, teléfonos, RUT, tarjetas, claves…); el texto no se oculta, solo se marcan. Úsala sobre la captura que dejó capture.take, sobre una imagen del portapapeles guardada o sobre cualquier archivo de imagen.",
            input: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Ruta absoluta de la imagen (.png, .jpg o .jpeg) en este PC" },
                    "detect_sensitive": { "type": "boolean", "description": "Sumar los recuadros de datos sensibles (por defecto false)" },
                },
                "required": ["path"],
            }),
            risk: Risk::Read,
            available: always_available,
            run: ocr,
        },
    ]
}

/// En macOS hace falta el permiso de Grabación de pantalla; solo se consulta (nunca se pide ni
/// se abre Ajustes). En Windows no hay permiso que mirar.
fn capture_available() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use crate::platform::permissions::{state, Permission, State};
        if state(Permission::ScreenRecording) != State::Granted {
            return Err("Atic no tiene el permiso de Grabación de pantalla de macOS: el usuario debe darlo en Ajustes de Atic → Permisos (o en Ajustes del Sistema → Privacidad y seguridad → Grabación de pantalla).".to_string());
        }
    }
    Ok(())
}

fn campo(input: &Value, key: &str) -> Result<String, String> {
    input.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("Falta «{key}»."))
}

/// La pantalla pedida por su número en el orden de `monitors::enumerate`; sin número, la
/// principal (o la primera si ninguna se marca como tal). Puro a propósito, para probarlo.
fn pick_monitor(all: &[MonitorInfo], wanted: Option<i64>) -> Result<&MonitorInfo, String> {
    if all.is_empty() {
        return Err("No se encontró ninguna pantalla.".to_string());
    }
    match wanted {
        Some(number) => usize::try_from(number).ok().and_then(|index| all.get(index)).ok_or_else(|| {
            format!("No existe la pantalla {number}: hay {} (de 0 a {}); mira capture.list_windows → monitors.", all.len(), all.len() - 1)
        }),
        None => Ok(all.iter().find(|monitor| monitor.is_primary).unwrap_or(&all[0])),
    }
}

/// El id de ventana tal como lo entiende el motor de captura, y solo si es de una de las
/// ventanas que hay ahora (así un id viejo o inventado da un error claro).
fn pick_window(candidates: &[WindowCandidate], wanted: i64) -> Result<isize, String> {
    let id = isize::try_from(wanted).map_err(|_| format!("El id de ventana {wanted} no es válido."))?;
    if candidates.iter().any(|candidate| candidate.hwnd == id) {
        Ok(id)
    } else {
        Err(format!("No hay una ventana con el id {wanted} (¿se cerró?): mira las de ahora con capture.list_windows."))
    }
}

/// Las ventanas capturables de ahora, sin la de la pill.
fn current_windows(monitors: &[MonitorInfo]) -> Vec<WindowCandidate> {
    let overlay = crate::win::overlay_hwnd();
    atic_capture::windows::enumerate_candidates(0, monitors).into_iter().filter(|candidate| overlay == 0 || candidate.hwnd != overlay).collect()
}

fn take(input: Value, _: &Requester) -> Result<Value, String> {
    let target = input.get("target").and_then(Value::as_str).unwrap_or("screen");
    let cursor = input.get("include_cursor").and_then(Value::as_bool).unwrap_or_else(crate::capture::include_cursor);
    let all = monitors::enumerate();
    let frame = match target {
        "screen" => {
            let monitor = pick_monitor(&all, input.get("monitor").and_then(Value::as_i64))?;
            atic_capture::engine::capture_rect(monitor.bounds, cursor)
        }
        "window" => {
            let wanted = input.get("window_id").and_then(Value::as_i64).ok_or("Con target window falta «window_id»: sácalo de capture.list_windows.")?;
            atic_capture::engine::capture_window(pick_window(&current_windows(&all), wanted)?)
        }
        other => return Err(format!("«target» debe ser screen o window, no «{other}».")),
    }
    .map_err(|error| format!("No se pudo capturar: {error}"))?;
    let png = frame.to_png().map_err(|error| format!("No se pudo codificar la captura: {error}"))?;
    let path = crate::capture::write_png(&png)?;
    Ok(take_json(&path, frame.width(), frame.height()))
}

fn take_json(path: &Path, width: u32, height: u32) -> Value {
    json!({ "path": path.to_string_lossy(), "width": width, "height": height })
}

fn list_windows(_: Value, _: &Requester) -> Result<Value, String> {
    let all = monitors::enumerate();
    let candidates = current_windows(&all);
    Ok(windows_json(&candidates, &all, app_name))
}

/// El nombre de la app dueña de la ventana, donde se puede saber barato.
#[cfg(target_os = "macos")]
fn app_name(process_id: u32) -> Option<String> {
    let name = crate::platform::running_name(process_id as i32, None);
    (!name.is_empty()).then_some(name)
}

#[cfg(not(target_os = "macos"))]
fn app_name(_: u32) -> Option<String> {
    None
}

/// La respuesta de `capture.list_windows` a partir de lo enumerado. Puro (el nombre de la app
/// entra como función) para probarlo con datos de prueba.
fn windows_json(candidates: &[WindowCandidate], all: &[MonitorInfo], app_of: fn(u32) -> Option<String>) -> Value {
    let windows: Vec<Value> = candidates
        .iter()
        .take(MAX_WINDOWS)
        .map(|candidate| {
            json!({
                "id": candidate.hwnd,
                "app": app_of(candidate.process_id),
                "title": candidate.title,
                "process_id": candidate.process_id,
                "bounds": candidate.visual_bounds,
            })
        })
        .collect();
    let monitors: Vec<Value> = all
        .iter()
        .enumerate()
        .map(|(number, monitor)| json!({ "monitor": number, "primary": monitor.is_primary, "bounds": monitor.bounds, "scale": monitor.scale }))
        .collect();
    json!({ "windows": windows, "truncated": candidates.len() > MAX_WINDOWS, "monitors": monitors })
}

/// La ruta de la imagen: absoluta y de un tipo que sabemos leer. Lo que hay en el disco lo
/// revisa quien corre la acción. Puro a propósito.
fn validate_image_path(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(format!("La ruta debe ser absoluta (en este PC): «{}».", path.display()));
    }
    let extension = path.extension().map(|extension| extension.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !matches!(extension.as_str(), "png" | "jpg" | "jpeg") {
        return Err(format!("Solo se leen imágenes PNG o JPG (.png, .jpg, .jpeg): «{}».", path.display()));
    }
    Ok(path)
}

/// De RGBA (lo que decodifica `image`) a BGRA (lo que lee el OCR), píxel a píxel.
fn bgra_from_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = rgba.to_vec();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    bgra
}

/// Rechaza una imagen con más de `MAX_IMAGE_PIXELS`, leyendo solo su encabezado.
pub(super) fn check_pixels(path: &Path) -> Result<(), String> {
    let (width, height) = image::image_dimensions(path).map_err(|error| format!("No se pudo leer la imagen (¿es un PNG o JPG válido?): {error}"))?;
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(format!("La imagen es demasiado grande para leerla ({width}×{height} píxeles; el tope es 60 millones)."));
    }
    Ok(())
}

/// Decodifica un PNG o JPG del disco a (ancho, alto, BGRA).
fn read_bgra(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let meta = std::fs::metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("La imagen no existe en este PC: «{}».", path.display()),
        _ => format!("No se pudo revisar la imagen «{}»: {error}", path.display()),
    })?;
    if !meta.is_file() {
        return Err(format!("«{}» no es un archivo.", path.display()));
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err("La imagen pesa demasiado para leerla (el tope es 50 MiB).".to_string());
    }
    check_pixels(path)?;
    let decoded = image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|error| format!("No se pudo abrir la imagen: {error}"))?
        .decode()
        .map_err(|error| format!("No se pudo leer la imagen (¿es un PNG o JPG válido?): {error}"))?
        .to_rgba8();
    let (width, height) = decoded.dimensions();
    Ok((width, height, bgra_from_rgba(decoded.as_raw())))
}

/// Los recuadros a tapar, redondeados a píxel entero.
fn areas_json(areas: &[crate::redact::Area]) -> Vec<Value> {
    areas
        .iter()
        .map(|area| json!({ "x": area.x.round(), "y": area.y.round(), "w": area.w.round(), "h": area.h.round() }))
        .collect()
}

fn clip_text(text: String) -> (String, bool) {
    if text.chars().count() <= MAX_TEXT_CHARS {
        (text, false)
    } else {
        (text.chars().take(MAX_TEXT_CHARS).collect(), true)
    }
}

fn ocr(input: Value, _: &Requester) -> Result<Value, String> {
    let path = validate_image_path(&campo(&input, "path")?)?;
    let (width, height, bgra) = read_bgra(&path)?;
    let text = crate::ocr::recognize(width, height, &bgra).map_err(|error| format!("El OCR no pudo leer la imagen: {error}"))?;
    let (text, truncated) = clip_text(text);
    let mut result = json!({ "text": text, "truncated": truncated, "width": width, "height": height });
    if input.get("detect_sensitive").and_then(Value::as_bool).unwrap_or(false) {
        let lines = crate::ocr::recognize_lines(width, height, &bgra).map_err(|error| format!("El OCR no pudo ubicar el texto: {error}"))?;
        result["sensitive_areas"] = json!(areas_json(&crate::redact::sensitive_areas(&lines)));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atic_capture::Rect as PhysRect;

    fn monitor(id: &str, x: i32, primary: bool) -> MonitorInfo {
        MonitorInfo { id: id.into(), bounds: PhysRect::new(x, 0, 1440, 900), work_area: PhysRect::new(x, 0, 1440, 870), is_primary: primary, scale: 2.0 }
    }

    fn window(hwnd: isize, title: &str, process_id: u32) -> WindowCandidate {
        WindowCandidate { hwnd, title: title.into(), visual_bounds: PhysRect::new(10, 20, 800, 600), process_id, z_index: 0, monitor_id: "monitor-0".into() }
    }

    #[test]
    fn sin_numero_se_elige_la_pantalla_principal() {
        let all = vec![monitor("monitor-0", 0, false), monitor("monitor-1", 1440, true)];
        assert_eq!(pick_monitor(&all, None).unwrap().id, "monitor-1");
        // Sin ninguna marcada como principal, la primera.
        let sin_principal = vec![monitor("monitor-0", 0, false), monitor("monitor-1", 1440, false)];
        assert_eq!(pick_monitor(&sin_principal, None).unwrap().id, "monitor-0");
    }

    #[test]
    fn la_pantalla_pedida_debe_existir() {
        let all = vec![monitor("monitor-0", 0, true), monitor("monitor-1", 1440, false)];
        assert_eq!(pick_monitor(&all, Some(1)).unwrap().id, "monitor-1");
        for wanted in [2, 99, -1] {
            let error = pick_monitor(&all, Some(wanted)).unwrap_err();
            assert!(error.contains("No existe la pantalla"), "{error}");
        }
        assert!(pick_monitor(&[], None).is_err());
    }

    #[test]
    fn solo_se_captura_una_ventana_que_existe() {
        let candidates = vec![window(42, "Notas", 100), window(77, "Terminal", 101)];
        assert_eq!(pick_window(&candidates, 77).unwrap(), 77);
        let error = pick_window(&candidates, 5).unwrap_err();
        assert!(error.contains("capture.list_windows"), "{error}");
        assert!(pick_window(&[], 42).is_err());
    }

    #[test]
    fn la_lista_de_ventanas_trae_ventanas_y_pantallas() {
        fn app(pid: u32) -> Option<String> {
            (pid == 100).then(|| "Notas".to_string())
        }
        let candidates = vec![window(42, "Mi nota", 100), window(77, "", 101)];
        let all = vec![monitor("monitor-0", 0, true), monitor("monitor-1", 1440, false)];
        let reply = windows_json(&candidates, &all, app);
        let windows = reply["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0]["id"], json!(42));
        assert_eq!(windows[0]["app"], json!("Notas"));
        assert_eq!(windows[0]["title"], json!("Mi nota"));
        assert_eq!(windows[0]["bounds"], json!({ "x": 10, "y": 20, "width": 800, "height": 600 }));
        // Sin app conocida: null, no un texto inventado.
        assert_eq!(windows[1]["app"], Value::Null);
        assert_eq!(reply["truncated"], json!(false));
        let screens = reply["monitors"].as_array().unwrap();
        assert_eq!(screens.len(), 2);
        assert_eq!(screens[0]["monitor"], json!(0));
        assert_eq!(screens[0]["primary"], json!(true));
        assert_eq!(screens[1]["monitor"], json!(1));
        assert_eq!(screens[1]["bounds"]["x"], json!(1440));
    }

    #[test]
    fn la_lista_de_ventanas_tiene_tope() {
        let candidates: Vec<WindowCandidate> = (0..MAX_WINDOWS as isize + 5).map(|id| window(id + 1, "v", 1)).collect();
        let reply = windows_json(&candidates, &[], |_| None);
        assert_eq!(reply["windows"].as_array().unwrap().len(), MAX_WINDOWS);
        assert_eq!(reply["truncated"], json!(true));
    }

    #[test]
    fn la_captura_responde_ruta_y_tamano() {
        let reply = take_json(Path::new("/tmp/atic/Captura.png"), 2880, 1800);
        assert_eq!(reply, json!({ "path": "/tmp/atic/Captura.png", "width": 2880, "height": 1800 }));
    }

    #[test]
    fn la_ruta_de_la_imagen_debe_ser_absoluta_y_png_o_jpg() {
        for path in ["", "foto.png", "./foto.png", "../foto.jpg"] {
            assert!(validate_image_path(path).is_err(), "{path}");
        }
        let base = std::env::temp_dir();
        for name in ["nota.txt", "video.mp4", "sin_extension"] {
            let error = validate_image_path(&base.join(name).to_string_lossy()).unwrap_err();
            assert!(error.contains("PNG o JPG"), "{name}: {error}");
        }
        for name in ["a.png", "a.PNG", "a.jpg", "a.jpeg", "a.JPG"] {
            let path = base.join(name);
            assert_eq!(validate_image_path(&path.to_string_lossy()).unwrap(), path);
        }
    }

    #[test]
    fn el_rgba_pasa_a_bgra() {
        assert_eq!(bgra_from_rgba(&[1, 2, 3, 4, 10, 20, 30, 40]), vec![3, 2, 1, 4, 30, 20, 10, 40]);
        assert!(bgra_from_rgba(&[]).is_empty());
    }

    #[test]
    fn una_imagen_del_disco_se_lee_a_bgra() {
        let dir = std::env::temp_dir().join(format!("atic-capture-actions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("dos_pixeles.png");
        // Rojo y azul, de 2×1: el orden de los canales es lo que se comprueba.
        image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap().save(&png).unwrap();
        let (width, height, bgra) = read_bgra(&png).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(bgra, vec![0, 0, 255, 255, 255, 0, 0, 255]);
        // Una ruta que no existe y una carpeta dan error claro.
        assert!(read_bgra(&dir.join("no_existe.png")).unwrap_err().contains("no existe"));
        assert!(read_bgra(&dir).unwrap_err().contains("no es un archivo"));
        // Un archivo que no es imagen tampoco se lee.
        let falsa = dir.join("falsa.png");
        std::fs::write(&falsa, b"esto no es un png").unwrap();
        assert!(read_bgra(&falsa).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn los_recuadros_sensibles_salen_en_pixeles_enteros() {
        let areas = [crate::redact::Area { x: 38.4, y: 8.0, w: 154.0, h: 16.2 }];
        assert_eq!(areas_json(&areas), vec![json!({ "x": 38.0, "y": 8.0, "w": 154.0, "h": 16.0 })]);
        assert!(areas_json(&[]).is_empty());
    }

    #[test]
    fn el_texto_largo_se_corta() {
        assert_eq!(clip_text("hola".to_string()), ("hola".to_string(), false));
        let (cut, truncated) = clip_text("a".repeat(MAX_TEXT_CHARS + 10));
        assert!(truncated);
        assert_eq!(cut.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn las_acciones_de_capturas_estan_bien_declaradas() {
        let list = actions();
        let ids: Vec<&str> = list.iter().map(|action| action.id).collect();
        assert_eq!(ids, ["capture.take", "capture.list_windows", "capture.ocr"]);
        let by_id = |id: &str| list.iter().find(|action| action.id == id).unwrap();
        assert_eq!(by_id("capture.take").risk, Risk::Sensitive);
        assert_eq!(by_id("capture.list_windows").risk, Risk::Read);
        assert_eq!(by_id("capture.ocr").risk, Risk::Read);
        assert_eq!(by_id("capture.ocr").input["required"], json!(["path"]));
        // La captura anuncia la combinación con el celular.
        assert!(by_id("capture.take").description.contains("phone.send_file"));
        // Sin captura de pantalla en vivo, ocr corre siempre.
        assert!((by_id("capture.ocr").available)().is_ok());
    }

    #[test]
    fn ocr_pide_la_ruta_y_rechaza_lo_que_no_es_imagen() {
        let who = Requester::External;
        assert!(ocr(json!({}), &who).unwrap_err().contains("path"));
        assert!(ocr(json!({ "path": "relativa.png" }), &who).unwrap_err().contains("absoluta"));
        let txt = std::env::temp_dir().join("atic-capture-actions-nota.txt");
        assert!(ocr(json!({ "path": txt.to_string_lossy() }), &who).unwrap_err().contains("PNG o JPG"));
    }
}
