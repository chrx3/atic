//! El adaptador web: un navegador de la familia Chromium ya instalado, sin ventana y con un
//! perfil temporal, fotografía una dirección local del servidor que se lanzó.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::config::{Scheme, Size};
use super::process::{Log, Tree};

/// Lo más que se espera al navegador.
const BROWSER_LIMIT: Duration = Duration::from_secs(45);
/// El tiempo virtual que se le deja a la página para cargar y correr su JavaScript.
const PAGE_BUDGET_MS: u32 = 5000;

/// Otro navegador (o uno en una ruta poco común), elegido por la persona en su entorno.
const BROWSER_ENV: &str = "ATIC_BROWSER";

/// El primer navegador Chromium instalado, o el de `ATIC_BROWSER`.
pub fn find_browser() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(BROWSER_ENV).map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    candidates().into_iter().find(|path| path.is_file())
}

#[cfg(target_os = "macos")]
fn candidates() -> Vec<PathBuf> {
    const APPS: &[&str] = &[
        "Google Chrome.app/Contents/MacOS/Google Chrome",
        "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "Brave Browser.app/Contents/MacOS/Brave Browser",
        "Chromium.app/Contents/MacOS/Chromium",
        "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    ];
    let roots = [Some(PathBuf::from("/Applications")), crate::paths::home().map(|home| home.join("Applications"))];
    APPS.iter().flat_map(|app| roots.iter().flatten().map(move |root| root.join(app))).collect()
}

#[cfg(windows)]
fn candidates() -> Vec<PathBuf> {
    const APPS: &[&str] = &[
        r"Google\Chrome\Application\chrome.exe",
        r"Microsoft\Edge\Application\msedge.exe",
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
        r"Chromium\Application\chrome.exe",
    ];
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter().filter_map(|name| std::env::var_os(name).map(PathBuf::from)).collect();
    APPS.iter().flat_map(|app| roots.iter().map(move |root| root.join(app))).collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn candidates() -> Vec<PathBuf> {
    ["google-chrome", "chromium", "microsoft-edge", "brave-browser"].iter().filter_map(|name| atic_agents::exe::resolve(name)).collect()
}

/// El origen (`esquema://host:puerto`) de una dirección local. `None` si no es `http(s)` a
/// este mismo equipo, con puerto explícito.
pub fn local_origin(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // Con usuario («localhost:80@otro.sitio») el destino no es el que parece.
    if authority.contains(['@', '\\']) || url.contains(char::is_whitespace) {
        return None;
    }
    let (host, port) = authority.rsplit_once(':')?;
    if !["localhost", "127.0.0.1", "[::1]"].contains(&host) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|port| *port > 0)?;
    Some((format!("{scheme}://{authority}"), port))
}

/// La dirección a fotografiar: la del proyecto o, con `path`, otra ruta del mismo servidor.
pub fn target(base: &str, path: Option<&str>) -> Result<String, String> {
    let Some((origin, _)) = local_origin(base) else {
        return Err(format!("solo se abren direcciones locales del servidor lanzado (`http://127.0.0.1:${{PORT}}/`), no «{base}»"));
    };
    match path.map(str::trim).filter(|path| !path.is_empty()) {
        None => Ok(base.to_string()),
        Some(path) if path.starts_with('/') && !path.starts_with("//") && !path.contains(['\\']) && !path.contains(char::is_whitespace) => {
            Ok(format!("{origin}{path}"))
        }
        Some(path) => Err(format!("`path` es una ruta del mismo servidor, como `/ajustes?x=1`, no «{path}»")),
    }
}

/// Los argumentos del navegador para una foto.
pub fn args(url: &str, size: Size, scheme: Option<Scheme>, external: bool, profile: &Path, out: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "--headless=new",
        "--disable-gpu",
        "--hide-scrollbars",
        "--mute-audio",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-sync",
        "--disable-background-networking",
        // Sin esto macOS pregunta por el llavero con un diálogo.
        "--use-mock-keychain",
        "--password-store=basic",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    args.push(format!("--user-data-dir={}", profile.display()));
    args.push(format!("--window-size={},{}", size.width, size.height));
    args.push(format!("--virtual-time-budget={PAGE_BUDGET_MS}"));
    // En Blink: 0 es oscuro y 1 es claro. Sin variante, claro: que no dependa del sistema.
    args.push(format!("--blink-settings=preferredColorScheme={}", if scheme == Some(Scheme::Dark) { 0 } else { 1 }));
    if !external {
        // Nada fuera de este equipo: ni recursos ni una redirección.
        args.push("--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1".into());
        args.push("--no-proxy-server".into());
    }
    args.push(format!("--screenshot={}", out.display()));
    args.push(url.to_string());
    args
}

/// Fotografía `url` en `dir` (una carpeta temporal nuestra).
pub fn screenshot(browser: &Path, url: &str, size: Size, scheme: Option<Scheme>, external: bool, dir: &Path, cancelled: &dyn Fn() -> bool) -> Result<image::DynamicImage, String> {
    let profile = dir.join("browser-profile");
    let out = dir.join("page.png");
    let _ = std::fs::remove_file(&out);
    std::fs::create_dir_all(&profile).map_err(|error| format!("no se pudo crear el perfil temporal: {error}"))?;
    let mut command = Command::new(browser);
    command.args(args(url, size, scheme, external, &profile, &out));
    let log = Arc::new(Log::default());
    let tree = Tree::spawn(&mut command, &log).map_err(|error| format!("no se pudo abrir el navegador «{}»: {error}", browser.display()))?;
    let started = Instant::now();
    let mut written = None;
    // Algunas versiones guardan la foto y no se van: con el archivo completo basta.
    loop {
        if tree.exit().is_some() {
            break;
        }
        match (std::fs::metadata(&out).map(|meta| meta.len()), written) {
            (Ok(len), Some((previous, since))) if len == previous && len > 0 => {
                if Instant::now().duration_since(since) > Duration::from_secs(2) {
                    break;
                }
            }
            (Ok(len), _) => written = Some((len, Instant::now())),
            _ => {}
        }
        if cancelled() || started.elapsed() > BROWSER_LIMIT {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    tree.kill();
    let image = image::open(&out).map_err(|_| format!("el navegador no dejó ninguna captura; su salida:\n{}", log.tail(12, 2000)));
    let _ = std::fs::remove_file(&out);
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_direcciones_de_este_equipo_con_puerto() {
        assert_eq!(local_origin("http://127.0.0.1:3000/a?b=1"), Some(("http://127.0.0.1:3000".into(), 3000)));
        assert_eq!(local_origin("https://localhost:8/"), Some(("https://localhost:8".into(), 8)));
        assert_eq!(local_origin("http://[::1]:5173"), Some(("http://[::1]:5173".into(), 5173)));
        for bad in [
            "http://example.com:80/",
            "http://127.0.0.1/",
            "http://localhost:80@evil.test/",
            "http://localhost.evil.test:80/",
            "file:///etc/passwd",
            "data:text/html,hola",
            "http://127.0.0.1:0/",
            "http://127.0.0.1:80/ --no-sandbox",
        ] {
            assert_eq!(local_origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn la_ruta_pedida_no_sale_del_servidor() {
        let base = "http://127.0.0.1:3000/app";
        assert_eq!(target(base, None).unwrap(), base);
        assert_eq!(target(base, Some("/ajustes?x=1")).unwrap(), "http://127.0.0.1:3000/ajustes?x=1");
        for bad in ["//evil.test/", "http://evil.test/", "ajustes", "/a b", "/\\evil.test"] {
            assert!(target(base, Some(bad)).is_err(), "{bad}");
        }
        assert!(target("https://example.com:443/", None).is_err());
    }

    #[test]
    fn el_navegador_va_sin_ventana_con_su_perfil_y_sin_internet() {
        let size = Size { width: 800, height: 600 };
        let args = args("http://127.0.0.1:1/", size, Some(Scheme::Dark), false, Path::new("/p"), Path::new("/o.png"));
        for needed in ["--headless=new", "--user-data-dir=/p", "--use-mock-keychain", "--window-size=800,600", "--blink-settings=preferredColorScheme=0"] {
            assert!(args.iter().any(|arg| arg == needed), "{needed}");
        }
        assert!(args.iter().any(|arg| arg.starts_with("--host-resolver-rules=")));
        assert_eq!(args.last().map(String::as_str), Some("http://127.0.0.1:1/"));
        let open = super::args("http://127.0.0.1:1/", size, None, true, Path::new("/p"), Path::new("/o.png"));
        assert!(!open.iter().any(|arg| arg.starts_with("--host-resolver-rules=")));
        assert!(open.iter().any(|arg| arg == "--blink-settings=preferredColorScheme=1"));
    }
}
