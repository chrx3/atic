//! Más fuentes del lanzador (`launcher.rs`): los paneles de Ajustes del Sistema (macOS) o de
//! Configuración (Windows), las secciones de los Ajustes de Atic, las filas de reserva cuando
//! no hay nada («Buscar en la web», «en Spotlight») y los archivos sueltos de Spotlight.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::i18n::{t, tf};
use crate::launcher::{Item, Target};

/// Un texto que vive lo que la app: los alias de `Item` son `'static`. Solo se usa en lo que
/// se arma una vez por idioma (`settings_panes`), así que no crece.
fn leak(words: Vec<String>) -> &'static [&'static str] {
    Box::leak(words.into_iter().map(|w| &*Box::leak(w.into_boxed_str())).collect::<Vec<_>>().into_boxed_slice())
}

/// Los paneles del sistema, armados una vez por idioma (leer los .appex toma ~100 ms).
pub fn settings_panes() -> Vec<Item> {
    static CACHE: Mutex<Option<(bool, Vec<Item>)>> = Mutex::new(None);
    let english = crate::i18n::english();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, items)) = cache.as_ref().filter(|(lang, _)| *lang == english) {
        return items.clone();
    }
    let items = platform_panes(english);
    *cache = Some((english, items.clone()));
    items
}

fn pane(url: String, title: String, subtitle: &str, aliases: &'static [&'static str]) -> Item {
    Item {
        id: format!("pane:{url}").into(),
        title: title.into(),
        subtitle: subtitle.to_string().into(),
        target: Target::Open(url),
        is_app: false,
        exe: None,
        aliases,
    }
}

/// macOS: cada panel de Ajustes del Sistema es un `.appex` con el punto de extensión
/// `com.apple.Settings.extension.ui`; su identificador abre el panel con
/// `x-apple.systempreferences:`. El nombre sale de su `InfoPlist.loctable` y las palabras
/// clave («imprimir, colas…»), de su `.searchTerms` en el idioma de Atic.
#[cfg(target_os = "macos")]
fn platform_panes(english: bool) -> Vec<Item> {
    const DIR: &str = "/System/Library/ExtensionKit/Extensions";
    const POINT: &str = "com.apple.Settings.extension.ui";
    let Ok(entries) = std::fs::read_dir(DIR) else {
        return Vec::new();
    };
    let langs: &[&str] = if english { &["en"] } else { &["es_419", "es"] };
    let subtitle = t("pill.launcher.paneSub");
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let appex = entry.path();
        let info_path = appex.join("Contents/Info.plist");
        // Filtro barato antes de convertir: el plist binario guarda los textos tal cual.
        let Ok(bytes) = std::fs::read(&info_path) else { continue };
        if !bytes.windows(POINT.len()).any(|w| w == POINT.as_bytes()) {
            continue;
        }
        let Some(info) = plist_json(&info_path) else { continue };
        let attrs = &info["EXAppExtensionAttributes"];
        if attrs["EXExtensionPointIdentifier"].as_str() != Some(POINT) {
            continue;
        }
        let settings = &attrs["SettingsExtensionAttributes"];
        if settings["allowsXAppleSystemPreferencesURLScheme"].as_bool() == Some(false) {
            continue;
        }
        let Some(id) = info["CFBundleIdentifier"].as_str() else { continue };
        let resources = appex.join("Contents/Resources");
        let table = plist_json(&resources.join("InfoPlist.loctable"));
        let title = table
            .as_ref()
            .and_then(|table| langs.iter().find_map(|lang| table[*lang]["CFBundleDisplayName"].as_str()))
            .or_else(|| info["CFBundleDisplayName"].as_str())
            .or_else(|| info["CFBundleName"].as_str());
        let Some(title) = title.map(str::to_string) else { continue };
        if !seen.insert(title.clone()) {
            continue;
        }
        let words = settings["searchTermsFileName"]
            .as_str()
            .and_then(|name| {
                ["es_419", "es", "en"]
                    .iter()
                    .filter(|lang| !english || **lang == "en")
                    .find_map(|lang| plist_json(&resources.join(format!("{lang}.lproj/{name}.searchTerms"))))
            })
            .map(|terms| search_words(&terms))
            .unwrap_or_default();
        out.push(pane(format!("x-apple.systempreferences:{id}"), title, subtitle, leak(words)));
    }
    out.sort_by(|a, b| a.title.cmp(&b.title));
    out
}

/// Las palabras de un `.searchTerms`: `{tema: {localizableStrings: [{index: "a, b", title}]}}`.
#[cfg(target_os = "macos")]
fn search_words(terms: &serde_json::Value) -> Vec<String> {
    let mut words = Vec::new();
    for topic in terms.as_object().into_iter().flat_map(|o| o.values()) {
        for entry in topic["localizableStrings"].as_array().into_iter().flatten() {
            if let Some(title) = entry["title"].as_str() {
                words.push(title.trim().to_string());
            }
            for word in entry["index"].as_str().unwrap_or_default().split(',') {
                let word = word.trim();
                if word.chars().count() >= 3 {
                    words.push(word.to_string());
                }
            }
        }
    }
    words.sort();
    words.dedup();
    words
}

/// Un plist (binario o XML) como JSON, con `plutil`, que viene con macOS.
#[cfg(target_os = "macos")]
fn plist_json(path: &Path) -> Option<serde_json::Value> {
    let out = std::process::Command::new("plutil").args(["-convert", "json", "-o", "-"]).arg(path).output().ok()?;
    out.status.success().then(|| serde_json::from_slice(&out.stdout).ok()).flatten()
}

/// Windows: `ms-settings:` no se puede listar; van los paneles más buscados, con nombre en los
/// dos idiomas y palabras con que se buscan.
#[cfg(windows)]
fn platform_panes(english: bool) -> Vec<Item> {
    const PANES: &[(&str, &str, &str, &[&str])] = &[
        ("ms-settings:", "Configuración", "Settings", &["ajustes", "preferencias", "settings", "control"]),
        ("ms-settings:printers", "Impresoras y escáneres", "Printers & scanners", &["impresora", "imprimir", "escaner", "printer", "print", "scanner"]),
        ("ms-settings:bluetooth", "Bluetooth y dispositivos", "Bluetooth & devices", &["bluetooth", "dispositivos", "audifonos", "devices", "headphones"]),
        ("ms-settings:network-wifi", "Wi-Fi", "Wi-Fi", &["wifi", "red", "internet", "network", "wireless"]),
        ("ms-settings:network", "Red e Internet", "Network & internet", &["red", "internet", "ethernet", "vpn", "proxy", "network"]),
        ("ms-settings:display", "Pantalla", "Display", &["pantalla", "resolucion", "escala", "monitor", "brillo", "display", "resolution", "brightness"]),
        ("ms-settings:nightlight", "Luz nocturna", "Night light", &["luz nocturna", "night light", "luz azul"]),
        ("ms-settings:sound", "Sonido", "Sound", &["sonido", "audio", "volumen", "parlantes", "microfono", "sound", "speakers", "microphone"]),
        ("ms-settings:notifications", "Notificaciones", "Notifications", &["notificaciones", "avisos", "no molestar", "notifications", "focus"]),
        ("ms-settings:powersleep", "Energía y suspensión", "Power & sleep", &["energia", "suspension", "apagado", "power", "sleep"]),
        ("ms-settings:batterysaver", "Batería", "Battery", &["bateria", "ahorro", "battery", "saver"]),
        ("ms-settings:storagesense", "Almacenamiento", "Storage", &["almacenamiento", "disco", "espacio", "storage", "disk"]),
        ("ms-settings:personalization-background", "Fondo de escritorio", "Background", &["fondo", "wallpaper", "background"]),
        ("ms-settings:colors", "Colores", "Colors", &["colores", "tema", "modo oscuro", "colors", "dark mode", "theme"]),
        ("ms-settings:taskbar", "Barra de tareas", "Taskbar", &["barra de tareas", "taskbar"]),
        ("ms-settings:appsfeatures", "Aplicaciones instaladas", "Installed apps", &["aplicaciones", "desinstalar", "programas", "apps", "uninstall"]),
        ("ms-settings:defaultapps", "Aplicaciones predeterminadas", "Default apps", &["predeterminadas", "navegador", "default apps", "browser"]),
        ("ms-settings:startupapps", "Aplicaciones de inicio", "Startup apps", &["inicio", "arranque", "startup"]),
        ("ms-settings:signinoptions", "Opciones de inicio de sesión", "Sign-in options", &["contraseña", "pin", "huella", "password", "sign in", "hello"]),
        ("ms-settings:yourinfo", "Cuentas", "Accounts", &["cuenta", "usuario", "account", "user"]),
        ("ms-settings:dateandtime", "Fecha y hora", "Date & time", &["fecha", "hora", "zona horaria", "date", "time", "time zone"]),
        ("ms-settings:regionlanguage", "Idioma y región", "Language & region", &["idioma", "region", "teclado", "language", "keyboard"]),
        ("ms-settings:mousetouchpad", "Mouse", "Mouse", &["mouse", "raton", "cursor", "touchpad"]),
        ("ms-settings:privacy", "Privacidad y seguridad", "Privacy & security", &["privacidad", "permisos", "privacy", "permissions"]),
        ("ms-settings:privacy-microphone", "Permisos del micrófono", "Microphone permissions", &["microfono", "microphone"]),
        ("ms-settings:privacy-webcam", "Permisos de la cámara", "Camera permissions", &["camara", "webcam", "camera"]),
        ("ms-settings:windowsupdate", "Windows Update", "Windows Update", &["actualizaciones", "actualizar", "updates", "update"]),
        ("ms-settings:easeofaccess", "Accesibilidad", "Accessibility", &["accesibilidad", "accessibility", "lupa", "narrador"]),
        ("ms-settings:about", "Acerca de", "About", &["acerca", "version", "especificaciones", "about", "specs"]),
        ("taskmgr.exe", "Administrador de tareas", "Task Manager", &["procesos", "administrador", "task manager", "processes"]),
        ("control.exe", "Panel de control", "Control Panel", &["panel de control", "control panel"]),
    ];
    let subtitle = t("pill.launcher.paneSub");
    PANES
        .iter()
        .map(|(uri, es, en, aliases)| pane(uri.to_string(), if english { en } else { es }.to_string(), subtitle, aliases))
        .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_panes(_: bool) -> Vec<Item> {
    Vec::new()
}

/// Las secciones de los Ajustes de Atic: «atajos», «permisos»… abren su página.
pub fn atic_settings_sections() -> Vec<Item> {
    crate::settings::Section::ALL
        .iter()
        .map(|&section| Item {
            id: format!("atic-settings:{}", section.label()).into(),
            title: section.label().into(),
            subtitle: t("pill.launcher.aticSettingsSub").into(),
            target: Target::AticSettings(section),
            is_app: false,
            exe: None,
            aliases: &[],
        })
        .collect()
}

/// Lo que se ofrece cuando la búsqueda no encuentra nada: la web y la búsqueda del sistema.
pub fn fallbacks(query: &str) -> Vec<Item> {
    let encoded = encode(query);
    let mut out = vec![Item {
        id: "fallback:web".into(),
        title: tf("pill.launcher.webTitle", &[("q", &query)]).into(),
        subtitle: t("pill.launcher.webSub").into(),
        target: Target::Open(format!("https://www.google.com/search?q={encoded}")),
        is_app: false,
        exe: None,
        aliases: &[],
    }];
    #[cfg(target_os = "macos")]
    out.push(Item {
        id: "fallback:system".into(),
        title: tf("pill.launcher.systemSearchTitle", &[("q", &query)]).into(),
        subtitle: t("pill.launcher.systemSearchSub").into(),
        target: Target::SystemSearch(query.to_string()),
        is_app: false,
        exe: None,
        aliases: &[],
    });
    #[cfg(windows)]
    out.push(Item {
        id: "fallback:system".into(),
        title: tf("pill.launcher.systemSearchTitle", &[("q", &query)]).into(),
        subtitle: t("pill.launcher.systemSearchSub").into(),
        target: Target::Open(format!("search-ms:query={encoded}")),
        is_app: false,
        exe: None,
        aliases: &[],
    });
    out
}

/// Para una URL: letras, números y `-_.~` tal cual; lo demás, en `%XX` (UTF-8).
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// macOS: Spotlight con la búsqueda escrita (`NSWorkspace showSearchResultsForQueryString:`).
#[cfg(target_os = "macos")]
pub fn spotlight(query: &str) -> Result<(), String> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    let text = NSString::from_str(query);
    // SAFETY: `sharedWorkspace` no tiene precondiciones y el texto vive durante la llamada.
    let shown: bool = unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        msg_send![workspace, showSearchResultsForQueryString: &*text]
    };
    shown.then_some(()).ok_or_else(|| "Spotlight no se abrió".to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn spotlight(_: &str) -> Result<(), String> {
    Ok(())
}

/// Cuántos archivos sueltos se muestran como máximo.
pub const FILES_SHOWN: usize = 6;

/// macOS: archivos cuyo nombre contiene `query`, del índice de Spotlight (`mdfind -name`),
/// dentro de la carpeta de usuario y sin carpetas, apps ni lo oculto; los más recientes
/// primero. Corta a los 1,5 s: con una palabra muy común, `mdfind` puede tardar.
#[cfg(target_os = "macos")]
pub fn find_files(query: &str) -> Vec<Item> {
    use std::io::{BufRead, BufReader};
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Vec::new() };
    let Ok(mut child) = std::process::Command::new("mdfind")
        .args(["-onlyin"])
        .arg(&home)
        .args(["-name", query])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut paths = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let path = PathBuf::from(line);
            if wanted_file(&path, &home) {
                paths.push(path);
            }
            if paths.len() >= 200 || std::time::Instant::now() >= deadline {
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    rank_files(paths, &home)
}

#[cfg(not(target_os = "macos"))]
pub fn find_files(_: &str) -> Vec<Item> {
    Vec::new()
}

/// Un archivo común: no está en `~/Library` ni en algo oculto, ni dentro de un paquete
/// (`.app`, `.photoslibrary`…), ni es una carpeta.
fn wanted_file(path: &Path, home: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(home) else { return false };
    let mut parts = rest.components().map(|c| c.as_os_str().to_string_lossy());
    let first = parts.next();
    if first.as_deref().is_none_or(|first| first == "Library") {
        return false;
    }
    let all: Vec<_> = rest.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let (last, dirs) = all.split_last().map(|(l, d)| (l.clone(), d.to_vec())).unwrap_or_default();
    if last.starts_with('.') || dirs.iter().any(|d| d.starts_with('.') || d.contains(".app") || d.ends_with("library") || matches!(d.as_str(), "node_modules" | "__pycache__" | "site-packages" | "venv")) {
        return false;
    }
    path.is_file()
}

/// Los más recientes primero, hasta `FILES_SHOWN`, con la carpeta (con `~`) de subtítulo.
fn rank_files(paths: Vec<PathBuf>, home: &Path) -> Vec<Item> {
    let mut dated: Vec<(std::time::SystemTime, PathBuf)> = paths
        .into_iter()
        .map(|path| (std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), path))
        .collect();
    dated.sort_by(|a, b| b.0.cmp(&a.0));
    dated
        .into_iter()
        .take(FILES_SHOWN)
        .map(|(_, path)| {
            let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let folder = path.parent().map(|dir| match dir.strip_prefix(home) {
                Ok(rest) => format!("~/{}", rest.display()),
                Err(_) => dir.display().to_string(),
            });
            Item {
                id: format!("file:{}", path.display()).into(),
                title: title.into(),
                subtitle: folder.unwrap_or_default().into(),
                target: Target::File(path),
                is_app: false,
                exe: None,
                aliases: &[],
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_busqueda_va_bien_escrita_en_la_url() {
        assert_eq!(encode("impresora hp"), "impresora+hp");
        assert_eq!(encode("año & más"), "a%C3%B1o+%26+m%C3%A1s");
    }

    #[test]
    fn sin_resultados_ofrece_la_web_y_la_busqueda_del_sistema() {
        let rows = fallbacks("impresor");
        assert!(matches!(&rows[0].target, Target::Open(url) if url.ends_with("q=impresor")));
        assert_eq!(rows.len(), if cfg!(any(windows, target_os = "macos")) { 2 } else { 1 });
    }

    #[test]
    fn los_archivos_ocultos_de_library_o_de_paquetes_no_cuentan() {
        let home = Path::new("/Users/x");
        // `is_file` falla en rutas que no existen: aquí solo importa el descarte por ruta.
        for path in ["/Users/x/Library/Caches/a.txt", "/Users/x/.config/a.txt", "/Users/x/Apps/Foo.app/Contents/a.txt", "/Users/x/dev/p/node_modules/a.js", "/Users/x/dev/p/__pycache__/a.pyc", "/Users/x/Pictures/Fotos.photoslibrary/a.jpg", "/tmp/a.txt"] {
            assert!(!wanted_file(Path::new(path), home), "{path}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn en_mac_las_impresoras_se_encuentran_por_sus_palabras() {
        // Lee los paneles reales del sistema: sin la carpeta (otro macOS), no hay nada que probar.
        let panes = platform_panes(false);
        if panes.is_empty() {
            return;
        }
        let printers = panes
            .iter()
            .find(|p| matches!(&p.target, Target::Open(url) if url.contains("Print-Scan")))
            .expect("el panel de impresoras");
        assert!(printers.title.to_lowercase().contains("impresoras"), "{}", printers.title);
        assert!(printers.aliases.iter().any(|w| w.to_lowercase().contains("imprim")), "{:?}", printers.aliases);
    }
}
