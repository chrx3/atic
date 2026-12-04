//! Liberar espacio: qué ocupa el disco y se puede volver a generar.
//!
//! Lo que se ofrece son compilaciones de proyectos (`target`, `node_modules`,
//! `build` de Gradle), cachés de herramientas (Cargo fuera del proyecto,
//! Gradle, npm, Homebrew…), cachés de apps y lo que deja Xcode, más los
//! instaladores olvidados en Descargas. Nada de documentos ni de sistema.
//!
//! Las reglas de seguridad, como las de Mole (`tw93/mole`), que es GPL y
//! solo sirvió de referencia:
//! - Lo usado en los últimos 7 días va desmarcado: se recompila, pero cuesta.
//! - Las cachés de herramientas de desarrollo (Gradle, npm, Homebrew, las
//!   bibliotecas que baja una compilación como `ort.pyke.io`…) van
//!   desmarcadas: borrarlas obliga a bajar todo de nuevo, y una compilación
//!   que apuntaba a ellas falla hasta rehacerse.
//! - Lo que está en uso (Gradle con su daemon, la caché de una app abierta,
//!   la carpeta desde donde corre Atic) no se puede elegir.
//! - Los instaladores son del usuario: van desmarcados.
//! - Todo va a la Papelera (se puede recuperar). El espacio se libera al
//!   vaciarla, y eso lo confirma el Finder.
//!
//! En Windows, las rutas de cada grupo y la Papelera de reciclaje están en
//! `space_win.rs`; el resto es igual.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Lo que no se muestra: no vale la pena.
const MIN_SIZE: u64 = 20 << 20;
/// Usado hace menos que esto: desmarcado.
pub(super) const RECENT: Duration = Duration::from_secs(7 * 86_400);
/// Hasta qué profundidad se buscan proyectos dentro de cada carpeta.
const PROJECT_DEPTH: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Builds,
    Tools,
    Apps,
    Xcode,
    Installers,
}

impl Kind {
    /// Lo que se revisa solo. Los instaladores están en Descargas, que pide
    /// permiso: se revisan cuando el usuario lo pide (`scan_installers`).
    pub const AUTO: [Kind; 4] = [Kind::Builds, Kind::Tools, Kind::Apps, Kind::Xcode];
}

#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    None,
    /// Hace cuántos segundos se usó por última vez.
    Used(u64),
    /// Lo está usando algo que corre ahora: no se puede elegir.
    InUse(String),
    /// Hay que volver a bajarlo o es del usuario (las Archives de Xcode: en Windows no hay).
    #[cfg_attr(windows, allow(dead_code))]
    Keep,
    /// Una caché de herramientas de desarrollo: se vuelve a descargar (y
    /// hasta entonces una compilación puede fallar), así que va desmarcada.
    Redownload,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub note: Note,
    pub checked: bool,
}

impl Item {
    pub fn locked(&self) -> bool {
        matches!(self.note, Note::InUse(_))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub kind: Kind,
    pub items: Vec<Item>,
}

impl Group {
    /// Lo que se puede liberar (sin lo que está en uso).
    pub fn size(&self) -> u64 {
        self.items.iter().filter(|i| !i.locked()).map(|i| i.size).sum()
    }

    pub fn in_use(&self) -> usize {
        self.items.iter().filter(|i| i.locked()).count()
    }

    pub fn chosen(&self) -> u64 {
        self.items.iter().filter(|i| i.checked).map(|i| i.size).sum()
    }
}

/// El escaneo, que se llena de a un grupo mientras corre.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub groups: Vec<Group>,
    /// El grupo que se está midiendo.
    pub current: Option<Kind>,
    pub done: bool,
}

/// Recorre todo, dejando cada grupo en `shared` apenas está listo.
pub fn scan(shared: Arc<Mutex<Scan>>) {
    let Some(home) = home() else {
        shared.lock().map(|mut s| s.done = true).ok();
        return;
    };
    let busy = Busy::now();
    let mut claimed: Vec<PathBuf> = Vec::new();
    for kind in Kind::AUTO {
        shared.lock().map(|mut s| s.current = Some(kind)).ok();
        #[cfg(not(windows))]
        let mut items = match kind {
            Kind::Builds => builds(&home),
            Kind::Tools => tools(&home, &busy),
            Kind::Apps => app_caches(&home, &busy, &claimed),
            Kind::Xcode => xcode(&home),
            Kind::Installers => Vec::new(),
        };
        // En Windows, «Xcode y simuladores» es lo del sistema (temporales y volcados).
        #[cfg(windows)]
        let mut items = match kind {
            Kind::Builds => builds(&home),
            Kind::Tools => super::space_win::tools(&home, busy.cargo, busy.gradle),
            Kind::Apps => super::space_win::app_caches(&busy.apps),
            Kind::Xcode => super::space_win::system(&busy.exe),
            Kind::Installers => Vec::new(),
        };
        items.retain(|i| i.size >= MIN_SIZE);
        for item in &mut items {
            // Desde aquí corre Atic: borrarlo lo dejaría sin sus archivos.
            if busy.exe.starts_with(&item.path) {
                item.note = Note::InUse("Atic".into());
            }
            if item.locked() {
                item.checked = false;
            }
        }
        items.sort_by(|a, b| b.size.cmp(&a.size));
        claimed.extend(items.iter().map(|i| i.path.clone()));
        if !items.is_empty() {
            shared.lock().map(|mut s| s.groups.push(Group { kind, items })).ok();
        }
    }
    shared
        .lock()
        .map(|mut s| {
            s.current = None;
            s.done = true;
        })
        .ok();
}

fn home() -> Option<PathBuf> {
    // `PILL_SPACE_HOME` (solo desarrollo): revisa otra carpeta como si fuera
    // la del usuario, para probar el flujo entero sin tocar lo de verdad.
    #[cfg(debug_assertions)]
    if let Some(fake) = std::env::var_os("PILL_SPACE_HOME") {
        return Some(PathBuf::from(fake)).filter(|h| h.is_dir());
    }
    #[cfg(windows)]
    return super::space_win::home();
    #[cfg(not(windows))]
    std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_dir())
}

/// Lo que corre ahora y bloquea borrar algo.
struct Busy {
    /// Nombres y claves de las apps abiertas, en minúsculas.
    apps: Vec<String>,
    gradle: bool,
    cargo: bool,
    exe: PathBuf,
}

impl Busy {
    #[cfg(windows)]
    fn now() -> Self {
        let apps = super::space_win::running();
        let has = |name: &str| apps.iter().any(|a| a == name);
        Self {
            // El daemon de Gradle corre como `java`: si hay un Java abierto, se respeta.
            gradle: has("java") || has("gradle"),
            cargo: has("cargo") || has("rustc"),
            exe: std::env::current_exe().unwrap_or_default(),
            apps,
        }
    }

    #[cfg(not(windows))]
    fn now() -> Self {
        let ps = std::process::Command::new("ps")
            .args(["-axww", "-o", "comm="])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase())
            .unwrap_or_default();
        let mut apps = Vec::new();
        for line in ps.lines() {
            // «/Applications/Zen.app/Contents/MacOS/zen» → «zen».
            if let Some(end) = line.find(".app/") {
                if let Some(name) = line[..end].rsplit('/').next() {
                    apps.push(name.to_string());
                }
            }
            if let Some(exe) = line.rsplit('/').next() {
                apps.push(exe.to_string());
            }
        }
        apps.sort();
        apps.dedup();
        Self {
            gradle: ps.contains("gradledaemon") || ps.contains("kotlincompiledaemon") || ps.contains("gradle-daemon"),
            cargo: ps.lines().any(|l| l.ends_with("/cargo") || l.ends_with("/rustc") || l == "cargo" || l == "rustc"),
            apps,
            exe: std::env::current_exe().unwrap_or_default(),
        }
    }

    /// La app de una carpeta de caché (`com.spotify.client`, `Google`, `zen`)
    /// está abierta.
    #[cfg(not(windows))]
    fn app_open(&self, folder: &str) -> Option<String> {
        let folder = folder.to_lowercase();
        let last = folder.rsplit('.').next().unwrap_or(&folder).to_string();
        self.apps
            .iter()
            .find(|app| app.len() > 2 && (**app == folder || **app == last || folder.contains(app.as_str())))
            .cloned()
    }
}

// --- Medir -----------------------------------------------------------------------

/// Lo que ocupa en disco (bloques, no largo: un archivo con huecos cuenta lo
/// que de verdad usa). No sigue enlaces. Las subcarpetas se miden en paralelo.
pub fn size_of(path: &Path) -> u64 {
    use rayon::prelude::*;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return allocated(&meta);
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return allocated(&meta);
    };
    let entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    allocated(&meta) + entries.par_iter().map(|p| size_of(p)).sum::<u64>()
}

#[cfg(unix)]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}

pub(super) fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path).and_then(|m| m.modified()).ok()
}

pub(super) fn ago(time: SystemTime) -> u64 {
    SystemTime::now().duration_since(time).map(|d| d.as_secs()).unwrap_or(0)
}

/// Un elemento con su tamaño; marcado salvo que se haya usado hace poco.
pub(super) fn item(name: String, path: PathBuf, last_used: Option<SystemTime>) -> Item {
    let size = size_of(&path);
    let used = last_used.map(ago);
    let recent = used.is_some_and(|s| s < RECENT.as_secs());
    Item {
        name,
        path,
        size,
        note: used.map_or(Note::None, Note::Used),
        checked: !recent,
    }
}

// --- Compilaciones de proyectos ---------------------------------------------------

/// Las carpetas donde suele haber proyectos. Sin Escritorio, Documentos ni
/// Descargas: macOS pide permiso para entrar y el aviso saldría de la nada.
fn project_roots(home: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    return super::space_win::project_roots(home);
    #[cfg(not(windows))]
    ["dev", "Developer", "Projects", "projects", "code", "Code", "src", "repos", "workspace", "GitHub"]
        .iter()
        .map(|r| home.join(r))
        .filter(|p| p.is_dir())
        .collect()
}

/// Lo que se regenera de un proyecto según sus archivos marcadores (la idea
/// de `kondo`): `(marcador, carpeta)`.
pub(crate) const ARTIFACTS: [(&str, &str); 8] = [
    ("Cargo.toml", "target"),
    ("package.json", "node_modules"),
    ("package.json", ".next"),
    ("build.gradle", "build"),
    ("build.gradle.kts", "build"),
    ("settings.gradle.kts", ".gradle"),
    ("settings.gradle", ".gradle"),
    ("Package.swift", ".build"),
];

/// Las carpetas regenerables de un proyecto.
pub(crate) fn artifacts_of(has: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = ARTIFACTS
        .iter()
        .filter(|(marker, artifact)| has(marker) && has(artifact))
        .map(|(_, artifact)| *artifact)
        .collect();
    out.dedup();
    out
}

/// Cuándo se tocó el proyecto: lo último entre git, sus archivos de arriba
/// y la compilación misma.
fn project_used(dir: &Path, artifact: &Path) -> Option<SystemTime> {
    let mut times: Vec<SystemTime> = [dir.join(".git/index"), dir.join(".git/HEAD"), artifact.to_path_buf()]
        .iter()
        .filter_map(|p| modified(p))
        .collect();
    for child in [dir.to_path_buf(), artifact.to_path_buf()] {
        if let Ok(entries) = std::fs::read_dir(&child) {
            times.extend(entries.flatten().take(64).filter_map(|e| e.metadata().and_then(|m| m.modified()).ok()));
        }
    }
    times.into_iter().max()
}

fn builds(home: &Path) -> Vec<Item> {
    let mut found: Vec<(PathBuf, &'static str)> = Vec::new();
    for root in project_roots(home) {
        walk_projects(&root, 0, &mut found);
    }
    found.sort();
    found.dedup();
    found
        .into_iter()
        .map(|(dir, artifact)| {
            let path = dir.join(artifact);
            let project = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let used = project_used(&dir, &path);
            item(format!("{project} · {artifact}"), path, used)
        })
        .collect()
}

fn walk_projects(dir: &Path, depth: usize, found: &mut Vec<(PathBuf, &'static str)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let names: Vec<String> = entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    let artifacts = artifacts_of(has);
    for artifact in &artifacts {
        found.push((dir.to_path_buf(), artifact));
    }
    if depth >= PROJECT_DEPTH {
        return;
    }
    for name in &names {
        // Ni lo oculto ni lo regenerable: ahí no hay proyectos propios.
        if name.starts_with('.') || artifacts.contains(&name.as_str()) || ["node_modules", "target", "build", "Library", "AppData"].contains(&name.as_str()) {
            continue;
        }
        let path = dir.join(name);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            walk_projects(&path, depth + 1, found);
        }
    }
}

// --- Cachés de herramientas -----------------------------------------------------------

#[cfg(not(windows))]
fn tools(home: &Path, busy: &Busy) -> Vec<Item> {
    let caches = home.join("Library/Caches");
    let mut out = Vec::new();
    // Carpetas de compilación de Cargo fuera del proyecto (las marca
    // `CACHEDIR.TAG`), como la de la pill.
    if let Ok(entries) = std::fs::read_dir(&caches) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.join("CACHEDIR.TAG").is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let used = modified(&path.join("debug")).or_else(|| modified(&path));
                let mut it = item(format!("{name} · Rust"), path, used);
                if busy.cargo {
                    it.note = Note::InUse("cargo".into());
                }
                out.push(it);
            }
        }
    }
    let known: [(&str, &str, Option<&str>); 11] = [
        (".gradle/caches", "Gradle", Some("gradle")),
        (".npm/_cacache", "npm", None),
        ("Library/Caches/pnpm", "pnpm", None),
        ("Library/pnpm/store", "pnpm · store", None),
        ("Library/Caches/Yarn", "Yarn", None),
        ("Library/Caches/pip", "pip", None),
        ("Library/Caches/Homebrew", "Homebrew", None),
        ("Library/Caches/ms-playwright", "Playwright", None),
        ("Library/Caches/Mozilla.sccache", "sccache", Some("cargo")),
        ("Library/Caches/CocoaPods", "CocoaPods", None),
        ("Library/Caches/go-build", "Go", None),
    ];
    let mut seen: Vec<PathBuf> = out.iter().map(|i| i.path.clone()).collect();
    for (rel, name, lock) in known {
        let path = home.join(rel);
        if !path.is_dir() {
            continue;
        }
        seen.push(path.clone());
        let mut it = item(name.to_string(), path, None);
        let in_use = match lock {
            Some("gradle") => busy.gradle,
            Some("cargo") => busy.cargo,
            _ => false,
        };
        it.note = if in_use { Note::InUse(name.to_lowercase()) } else { Note::Redownload };
        it.checked = false;
        out.push(it);
    }
    // Las demás cachés de herramientas de desarrollo (no de una app).
    if let Ok(entries) = std::fs::read_dir(&caches) {
        for entry in entries.flatten() {
            let path = entry.path();
            let folder = entry.file_name().to_string_lossy().into_owned();
            if !dev_cache(&folder) || seen.contains(&path) || !path.is_dir() || path.join("CACHEDIR.TAG").is_file() {
                continue;
            }
            let mut it = item(folder, path, None);
            it.note = Note::Redownload;
            it.checked = false;
            out.push(it);
        }
    }
    out
}

/// ¿Es una caché de una herramienta de desarrollo (por su nombre)?
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn dev_cache(folder: &str) -> bool {
    const TOOLS: [&str; 36] = [
        "ort.pyke.io", "node-gyp", "typescript", "cypress", "electron", "jetbrains", "puppeteer", "deno", "bun",
        "huggingface", "torch", "whisper", "sentry", "prisma", "esbuild", "vscode", "yarn", "pip", "pnpm", "npm",
        "homebrew", "playwright", "sccache", "go-build", "cocoapods", "gradle", "android", "flutter", "dart",
        "composer", "bundler", "maven", "coursier", "swiftpm", "carthage", "cargo",
    ];
    let folder = folder.to_lowercase();
    TOOLS.iter().any(|tool| folder.contains(tool))
}

// --- Cachés de apps -------------------------------------------------------------------

#[cfg(not(windows))]
fn app_caches(home: &Path, busy: &Busy, claimed: &[PathBuf]) -> Vec<Item> {
    let caches = home.join("Library/Caches");
    let Ok(entries) = std::fs::read_dir(&caches) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let folder = entry.file_name().to_string_lossy().into_owned();
        // Lo de Apple lo maneja el sistema (y mucho está protegido).
        // Las de herramientas de desarrollo van con las suyas (`tools`).
        if folder.starts_with("com.apple.") || folder.starts_with('.') || dev_cache(&folder) || claimed.iter().any(|c| c.starts_with(&path) || path.starts_with(c)) {
            continue;
        }
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let mut it = item(pretty_folder(&folder), path, None);
        if let Some(app) = busy.app_open(&folder) {
            it.note = Note::InUse(app);
        }
        out.push(it);
    }
    out
}

/// `com.spotify.client` → `Spotify`; `zen` → `Zen`.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn pretty_folder(folder: &str) -> String {
    let parts: Vec<&str> = folder.split('.').collect();
    let name = if parts.len() >= 3 && parts[0].len() <= 3 {
        // Dominio al revés: el nombre es lo que sigue a la empresa.
        parts[2..].iter().find(|p| !["client", "app", "desktop", "helper", "mac", "macos"].contains(p)).unwrap_or(&parts[1])
    } else {
        &folder
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => folder.to_string(),
    }
}

// --- Xcode y Descargas ------------------------------------------------------------------

#[cfg(not(windows))]
fn xcode(home: &Path) -> Vec<Item> {
    let dev = home.join("Library/Developer");
    let mut out = Vec::new();
    for (rel, name, keep) in [
        ("Xcode/DerivedData", "DerivedData", false),
        ("Xcode/iOS DeviceSupport", "iOS DeviceSupport", false),
        ("CoreSimulator/Caches", "Simulator · cachés", false),
        ("Xcode/Archives", "Archives", true),
    ] {
        let path = dev.join(rel);
        if path.is_dir() {
            let mut it = item(name.to_string(), path, None);
            // Las Archives sirven para leer los cierres de las apps publicadas.
            if keep {
                it.note = Note::Keep;
                it.checked = false;
            }
            out.push(it);
        }
    }
    out
}

/// Los instaladores de Descargas (la primera vez, macOS pide permiso).
pub fn scan_installers() -> Option<Group> {
    let mut items = installers(&home()?);
    items.retain(|i| i.size >= MIN_SIZE);
    items.sort_by(|a, b| b.size.cmp(&a.size));
    (!items.is_empty()).then_some(Group { kind: Kind::Installers, items })
}

fn installers(home: &Path) -> Vec<Item> {
    let Ok(entries) = std::fs::read_dir(home.join("Downloads")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            #[cfg(windows)]
            let exts = super::space_win::INSTALLERS.as_slice();
            #[cfg(not(windows))]
            let exts = [".dmg", ".pkg", ".iso", ".xip"].as_slice();
            exts.iter().any(|ext| name.ends_with(ext))
        })
        .map(|e| {
            let path = e.path();
            let used = modified(&path);
            let mut it = item(e.file_name().to_string_lossy().into_owned(), path, used);
            it.checked = false;
            it
        })
        .collect()
}

// --- Papelera ---------------------------------------------------------------------------

/// Cómo va el traslado a la Papelera, para mostrarlo mientras corre (en Windows, una
/// carpeta con cientos de miles de archivos tarda minutos) y poder detenerlo entre un
/// elemento y el siguiente.
#[derive(Debug, Default)]
pub struct Progress {
    /// Cuántos elementos ya se intentaron.
    pub done: usize,
    /// Lo movido hasta ahora (bytes) y desde dónde.
    pub moved: u64,
    pub moved_paths: Vec<PathBuf>,
    /// Lo que no se pudo mover (o borrar), con su tamaño: con el disco lleno la Papelera
    /// falla y se ofrece borrarlo sin pasar por ella.
    pub failed: Vec<(PathBuf, u64)>,
    /// Se pidió detener: el que se está moviendo termina; los demás quedan.
    pub cancel: bool,
}

/// Manda a la Papelera. Devuelve lo que se movió (bytes) y los errores.
#[cfg(test)]
pub fn trash(items: &[(PathBuf, u64)]) -> (u64, Vec<String>) {
    trash_with(items, &Mutex::new(Progress::default()))
}

/// Manda a la Papelera de a uno, contando en `progress`. Devuelve lo que se movió (bytes)
/// y los errores.
pub fn trash_with(items: &[(PathBuf, u64)], progress: &Mutex<Progress>) -> (u64, Vec<String>) {
    each_with(items, progress, trash_one)
}

/// Borra de una vez, sin pasar por la Papelera: lo que queda cuando el disco está tan
/// lleno que ni moverlo a la Papelera se puede (borrar no necesita espacio). Solo
/// rutas que salieron del escaneo.
pub fn delete_with(items: &[(PathBuf, u64)], progress: &Mutex<Progress>) -> (u64, Vec<String>) {
    each_with(items, progress, delete_one)
}

fn delete_one(path: &Path) -> Result<(), String> {
    let result = std::fs::symlink_metadata(path)
        .and_then(|meta| if meta.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) });
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn each_with(items: &[(PathBuf, u64)], progress: &Mutex<Progress>, one: impl Fn(&Path) -> Result<(), String>) -> (u64, Vec<String>) {
    let mut moved = 0;
    let mut errors = Vec::new();
    for (path, size) in items {
        if progress.lock().map(|p| p.cancel).unwrap_or(false) {
            break;
        }
        let result = one(path);
        let mut state = progress.lock().unwrap_or_else(|e| e.into_inner());
        state.done += 1;
        match result {
            Ok(()) => {
                moved += size;
                state.moved = moved;
                state.moved_paths.push(path.clone());
            }
            Err(error) => {
                state.failed.push((path.clone(), *size));
                errors.push(format!("{}: {error}", path.display()));
            }
        }
    }
    (moved, errors)
}

#[cfg(target_os = "macos")]
fn trash_one(path: &Path) -> Result<(), String> {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    objc2::rc::autoreleasepool(|_| unsafe {
        let text = NSString::from_str(&path.to_string_lossy());
        let url: Retained<AnyObject> = msg_send![class!(NSURL), fileURLWithPath: &*text];
        let manager: Retained<AnyObject> = msg_send![class!(NSFileManager), defaultManager];
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = msg_send![
            &manager,
            trashItemAtURL: &*url,
            resultingItemURL: std::ptr::null_mut::<*mut AnyObject>(),
            error: &mut error
        ];
        if ok.as_bool() {
            return Ok(());
        }
        // El motivo de verdad (con el disco lleno: «not enough space»), para el registro.
        let reason = if error.is_null() {
            String::new()
        } else {
            let text: Option<Retained<NSString>> = msg_send![&*error, localizedDescription];
            let code: isize = msg_send![&*error, code];
            format!(" ({}, {code})", text.map(|t| t.to_string()).unwrap_or_default())
        };
        Err(format!("{}{reason}", crate::i18n::t("pill.system.space.trashFailed")))
    })
}

#[cfg(windows)]
fn trash_one(path: &Path) -> Result<(), String> {
    super::space_win::trash_one(path)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn trash_one(_: &Path) -> Result<(), String> {
    Err(crate::i18n::t("pill.system.space.trashFailed").to_string())
}

/// Lo que hay en la Papelera.
pub fn trash_size() -> u64 {
    #[cfg(windows)]
    return super::space_win::trash_size();
    #[cfg(not(windows))]
    home().map_or(0, |h| size_of(&h.join(".Trash")))
}

/// Vaciar la Papelera con el Finder, que pide confirmación como siempre.
pub fn empty_trash() -> Result<(), String> {
    crate::launcher::system_action(crate::launcher::Action::Trash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconoce_lo_regenerable_por_sus_marcadores() {
        let names = ["Cargo.toml", "target", "src", "package.json", "node_modules"];
        let has = |n: &str| names.contains(&n);
        assert_eq!(artifacts_of(has), ["target", "node_modules"]);
        // Sin el marcador, una carpeta `build` es del usuario.
        let names = ["build", "README.md"];
        let has = |n: &str| names.contains(&n);
        assert!(artifacts_of(has).is_empty());
    }

    #[test]
    fn las_caches_de_desarrollo_se_reconocen() {
        assert!(dev_cache("ort.pyke.io"));
        assert!(dev_cache("ms-playwright"));
        assert!(dev_cache("com.github.Electron.ShipIt"));
        assert!(!dev_cache("com.spotify.client"));
        assert!(!dev_cache("zen"));
    }

    #[test]
    fn nombres_de_carpetas_de_cache() {
        assert_eq!(pretty_folder("com.spotify.client"), "Spotify");
        assert_eq!(pretty_folder("zen"), "Zen");
        assert_eq!(pretty_folder("com.microsoft.VSCode"), "VSCode");
        assert_eq!(pretty_folder("Google"), "Google");
    }

    #[test]
    fn mide_lo_que_ocupa_una_carpeta() {
        let dir = std::env::temp_dir().join(format!("atic-space-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/f"), vec![1u8; 100_000]).unwrap();
        std::fs::write(dir.join("g"), vec![1u8; 50_000]).unwrap();
        let size = size_of(&dir);
        std::fs::remove_dir_all(&dir).ok();
        assert!(size >= 150_000, "{size}");
    }

    /// Manda un archivo de prueba a la Papelera de verdad (con
    /// `--ignored`): comprueba la llamada a `NSFileManager`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn manda_a_la_papelera() {
        let file = std::env::temp_dir().join(format!("atic-papelera-{}.txt", std::process::id()));
        std::fs::write(&file, b"prueba de Atic").unwrap();
        let (moved, errors) = trash(&[(file.clone(), 14)]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(moved, 14);
        assert!(!file.exists());
    }

    /// Con el disco lleno la Papelera falla: lo que no se movió queda en `failed` y
    /// se puede borrar de una vez, carpetas y archivos.
    #[test]
    fn borra_sin_papelera_lo_que_fallo() {
        let dir = std::env::temp_dir().join(format!("atic-space-delete-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("target/debug")).unwrap();
        std::fs::write(dir.join("target/debug/x"), b"x").unwrap();
        std::fs::write(dir.join("f.dmg"), b"y").unwrap();
        let items = vec![(dir.join("target"), 10), (dir.join("f.dmg"), 5), (dir.join("ya-no-esta"), 1)];
        let progress = Mutex::new(Progress::default());
        let failing = each_with(&items[..1], &progress, |_| Err("sin espacio".into()));
        assert_eq!(failing.0, 0);
        let failed = progress.lock().unwrap().failed.clone();
        assert_eq!(failed, vec![(dir.join("target"), 10)]);
        let progress = Mutex::new(Progress::default());
        let (deleted, errors) = delete_with(&items, &progress);
        let gone = !dir.join("target").exists() && !dir.join("f.dmg").exists();
        std::fs::remove_dir_all(&dir).ok();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(deleted, 16);
        assert!(gone);
        assert!(progress.lock().unwrap().failed.is_empty());
    }

    #[test]
    fn lo_usado_hace_poco_va_desmarcado() {
        let dir = std::env::temp_dir().join(format!("atic-space-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fresh = item("x".into(), dir.clone(), Some(SystemTime::now()));
        let old = item("y".into(), dir.clone(), Some(SystemTime::now() - Duration::from_secs(30 * 86_400)));
        std::fs::remove_dir_all(&dir).ok();
        assert!(!fresh.checked);
        assert!(old.checked);
        assert!(matches!(old.note, Note::Used(s) if s >= 29 * 86_400));
    }
}
