//! Los archivos del proyecto de un agente que el celular puede pedir
//! ([`crate::proto::ToDesktop::FetchFile`]) y los artefactos que deja un turno
//! ([`crate::proto::ToPhone::ArtifactReady`]).
//!
//! El celular manda solo una ruta relativa. Acá se resuelve contra la raíz del
//! proyecto y se rechaza todo lo que pueda salir de ella o tocar algo sensible:
//! `..`, rutas absolutas, unidades y UNC, symlinks que apuntan afuera, lo que no
//! es un archivo regular, la lista de bloqueo (`.env`, llaves, `.git/`…) y lo que
//! pasa el tope de tamaño.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::proto::MAX_FILE_BYTES;

/// Por qué no se entrega un archivo. El texto va tal cual al celular.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// La ruta no es relativa o trae `..`, una unidad, UNC o caracteres raros.
    BadPath,
    /// Está en la lista de bloqueo.
    Blocked,
    /// No existe, o no es un archivo regular.
    NotFound,
    /// Resuelta (por un symlink) queda fuera de la raíz del proyecto.
    Outside,
    TooBig,
    /// No está en la última lista que se le mostró al celular.
    NotOffered,
}

impl Refusal {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::BadPath => "La ruta no es válida.",
            Self::Blocked => "Ese archivo no se puede bajar desde el celular.",
            Self::NotFound => "El archivo ya no está.",
            Self::Outside => "El archivo está fuera del proyecto.",
            Self::TooBig => "El archivo es demasiado grande para mandarlo.",
            Self::NotOffered => "Vuelve a cargar la lista de cambios.",
        }
    }
}

/// Un archivo ya revisado, listo para mandar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub path: PathBuf,
    pub size: u64,
}

/// Las partes de una ruta relativa que manda el celular, o `None` si no es una
/// ruta relativa limpia: sin `..`, sin raíz, sin unidad (`C:`), sin UNC, sin `:`
/// (también los flujos alternos de NTFS) ni caracteres de control.
pub fn clean_parts(rel: &str) -> Option<Vec<&str>> {
    if rel.is_empty() || rel.len() > 4096 || rel.starts_with(['/', '\\']) {
        return None;
    }
    if rel.chars().any(|c| c.is_control() || c == ':') {
        return None;
    }
    let parts: Vec<&str> = rel.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.is_empty() || parts.iter().any(|p| *p == ".." || p.trim_end_matches([' ', '.']).is_empty()) {
        return None;
    }
    Some(parts)
}

/// Lo que nunca se entrega, aunque git no lo ignore: `.git/` entero, `.env*`,
/// llaves y certificados, `credentials*`, `secrets.*`.
pub fn is_blocked(rel: &str) -> bool {
    let parts: Vec<String> = rel.split(['/', '\\']).filter(|p| !p.is_empty()).map(str::to_ascii_lowercase).collect();
    if parts.iter().any(|p| p == ".git") {
        return true;
    }
    let Some(name) = parts.last() else {
        return true;
    };
    name.starts_with(".env")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("credentials")
        || name.starts_with("secrets.")
        || [".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"].iter().any(|ext| name.ends_with(ext))
        || name == ".npmrc"
        || name == ".netrc"
}

/// Extensiones que se reconocen como resultado de un trabajo (se avisan al
/// terminar un turno y se ofrecen aunque git las ignore).
const ARTIFACT_EXTS: [&str; 18] =
    ["apk", "aab", "ipa", "mp4", "mov", "webm", "mkv", "gif", "png", "jpg", "jpeg", "webp", "zip", "pdf", "dmg", "msi", "mp3", "wav"];

/// Si `rel` parece un artefacto: por su extensión o por estar en `build/outputs/`.
pub fn is_artifact(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    if lower.starts_with("build/outputs/") || lower.contains("/build/outputs/") {
        return true;
    }
    lower.rsplit_once('.').is_some_and(|(_, ext)| ARTIFACT_EXTS.contains(&ext))
}

/// El tipo de un archivo por su extensión.
pub fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "apk" => "application/vnd.android.package-archive",
        "aab" => "application/x-authorware-bin",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "md" | "txt" | "rs" | "kt" | "kts" | "java" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "py" | "toml" | "yaml" | "yml" | "xml" | "css"
        | "gradle" | "sh" | "ps1" | "c" | "h" | "cpp" | "go" | "swift" | "lock" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Resuelve `rel` dentro de `root` con todas las reglas. `root` es la carpeta del
/// proyecto del agente, nunca algo que mande el celular.
pub fn resolve(root: &Path, rel: &str) -> Result<Resolved, Refusal> {
    let parts = clean_parts(rel).ok_or(Refusal::BadPath)?;
    if is_blocked(rel) {
        return Err(Refusal::Blocked);
    }
    let root = std::fs::canonicalize(root).map_err(|_| Refusal::NotFound)?;
    let mut full = root.clone();
    for part in &parts {
        full.push(part);
    }
    // Después de sumar, cada parte tiene que seguir siendo un nombre (ningún prefijo
    // ni raíz se coló por una rareza del sistema).
    if full.strip_prefix(&root).map_or(true, |rest| rest.components().any(|c| !matches!(c, Component::Normal(_)))) {
        return Err(Refusal::BadPath);
    }
    let real = std::fs::canonicalize(&full).map_err(|_| Refusal::NotFound)?;
    // Un symlink (o una unión de Windows) que lleva fuera del proyecto no pasa.
    let inside = real.strip_prefix(&root).map_err(|_| Refusal::Outside)?;
    // Y uno que lleva a algo bloqueado dentro del proyecto, tampoco.
    if is_blocked(&inside.to_string_lossy()) {
        return Err(Refusal::Blocked);
    }
    let meta = std::fs::metadata(&real).map_err(|_| Refusal::NotFound)?;
    if !meta.is_file() {
        return Err(Refusal::NotFound);
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(Refusal::TooBig);
    }
    Ok(Resolved { path: real, size: meta.len() })
}

/// Carpetas que no se recorren buscando artefactos: enormes y sin nada que bajar.
const SKIP_DIRS: [&str; 9] = [".git", "node_modules", ".gradle", ".idea", ".venv", "venv", "__pycache__", "target", ".next"];
/// Profundidad y entradas como mucho al buscar: un proyecto gigante no traba nada.
const MAX_DEPTH: usize = 12;
const MAX_VISITED: usize = 40_000;

/// Un artefacto que dejó un turno.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// Relativa a la raíz, con `/`.
    pub rel_path: String,
    pub size: u64,
    pub modified: SystemTime,
}

/// Los artefactos de `root` modificados desde `since` (aunque git los ignore),
/// lo más nuevo primero y hasta `limit`. No sigue symlinks. En un repo, lo que git
/// sigue y no cambió desde `HEAD` no cuenta aunque sea nuevo en disco: un worktree recién
/// creado deja todo con fecha de ahora (`logo.png`, los `.wav`) sin que nadie lo hiciera.
pub fn find_artifacts(root: &Path, since: SystemTime, limit: usize) -> Vec<Artifact> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_VISITED {
                break;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if kind.is_dir() {
                if depth < MAX_DEPTH && !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !is_artifact(&rel) || is_blocked(&rel) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if modified >= since && meta.len() > 0 && meta.len() <= MAX_FILE_BYTES {
                found.push(Artifact { rel_path: rel, size: meta.len(), modified });
            }
        }
        if visited > MAX_VISITED {
            break;
        }
    }
    if !found.is_empty() {
        if let Some(clean) = clean_tracked(root) {
            found.retain(|artifact| !clean.contains(&artifact.rel_path));
        }
    }
    found.sort_by(|a, b| b.modified.cmp(&a.modified));
    found.truncate(limit);
    found
}

/// Los archivos que git sigue bajo `root` y que no cambiaron desde `HEAD` (ni en el índice
/// ni en disco), relativos a `root` con `/`. `None` si `root` no está en un repo o no hay
/// git: entonces vale solo la fecha. En un repo sin commits nada está sin cambios.
fn clean_tracked(root: &Path) -> Option<HashSet<String>> {
    let tracked = git_paths(root, &["ls-files", "-z", "--cached"])?;
    let Some(changed) = git_paths(root, &["diff", "--name-only", "-z", "--relative", "HEAD"]) else {
        return Some(HashSet::new());
    };
    Some(tracked.into_iter().filter(|path| !changed.contains(path)).collect())
}

/// Las rutas que imprime git (separadas por NUL, `-z`), o `None` si falló.
fn git_paths(root: &Path, args: &[&str]) -> Option<HashSet<String>> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(root).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok().filter(|output| output.status.success())?;
    Some(output.stdout.split(|b| *b == 0).filter(|path| !path.is_empty()).map(|path| String::from_utf8_lossy(path).into_owned()).collect())
}

/// Cuántos calces trae un [`crate::proto::ToPhone::FileMatches`] como mucho.
pub const SEARCH_MAX_RESULTS: usize = 200;
/// Entradas miradas como mucho en una búsqueda: un proyecto gigante no traba nada.
const SEARCH_MAX_VISITED: usize = 50_000;
/// Cuánto recorre una búsqueda como mucho: pasado esto, devuelve lo que lleva.
const SEARCH_BUDGET: Duration = Duration::from_millis(1500);

/// Carpetas que no se recorren buscando por nombre. Los `.apk` viven en `build/`
/// (ignorado por git), así que acá no vale el `.gitignore`: se salta solo lo enorme
/// y sin nada que bajar.
const SEARCH_SKIP_DIRS: [&str; 7] = [".git", "node_modules", "target", ".gradle", ".idea", ".venv", "__pycache__"];

/// Un archivo que calzó en una búsqueda ([`search_files`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Relativa a la raíz, con `/`: ya quedó ofrecida y se baja con
    /// [`crate::proto::ToDesktop::FetchFile`].
    pub rel_path: String,
    pub size: u64,
    pub modified: SystemTime,
}

/// Milisegundos desde 1970; 0 si el reloj no da.
pub fn modified_ms(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Una letra sin su tilde, o `None` si no tiene (se deja en minúsculas).
fn unaccent(c: char) -> Option<char> {
    Some(match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' | 'ā' | 'Á' | 'À' | 'Ä' | 'Â' | 'Ã' | 'Å' | 'Ā' => 'a',
        'é' | 'è' | 'ë' | 'ê' | 'ē' | 'É' | 'È' | 'Ë' | 'Ê' | 'Ē' => 'e',
        'í' | 'ì' | 'ï' | 'î' | 'ī' | 'Í' | 'Ì' | 'Ï' | 'Î' | 'Ī' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'ø' | 'ō' | 'Ó' | 'Ò' | 'Ö' | 'Ô' | 'Õ' | 'Ø' | 'Ō' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'ū' | 'Ú' | 'Ù' | 'Ü' | 'Û' | 'Ū' => 'u',
        'ñ' | 'Ñ' => 'n',
        'ç' | 'Ç' => 'c',
        'ý' | 'ÿ' | 'Ý' => 'y',
        _ => return None,
    })
}

/// En minúsculas y sin tildes, para comparar la consulta con las rutas.
fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match unaccent(c) {
            Some(base) => out.push(base),
            None => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// Los archivos de `root` que calzan con `query`, lo más parecido primero y hasta
/// `limit`. No respeta el `.gitignore` (los `.apk` viven en `build/`), pero salta las
/// carpetas de [`SEARCH_SKIP_DIRS`], lo bloqueado ([`is_blocked`]) y los symlinks.
/// `truncated`: hay más, pero se cortó por los topes (entradas, tiempo o `limit`).
///
/// La consulta trae palabras separadas por espacio, todas tienen que estar en la ruta
/// (en minúsculas y sin tildes); un token que parte con `.` o `*.` filtra por extensión
/// exacta. Sin nada que buscar (vacía o puros espacios) no vuelve nada.
pub fn search_files(root: &Path, query: &str, limit: usize) -> (Vec<SearchHit>, bool) {
    let mut text: Vec<String> = Vec::new();
    let mut exts: Vec<String> = Vec::new();
    for token in query.split_whitespace().take(32) {
        let token = norm(token);
        let ext = token.strip_prefix("*.").or_else(|| token.strip_prefix('.'));
        match ext {
            Some(e) if !e.is_empty() => exts.push(format!(".{e}")),
            _ if !token.is_empty() => text.push(token),
            _ => {}
        }
    }
    if text.is_empty() && exts.is_empty() {
        return (Vec::new(), false);
    }
    let deadline = Instant::now() + SEARCH_BUDGET;
    // (mejor nivel, peor nivel, archivo): nombre exacto > nombre que parte con >
    // contiene en el nombre > solo en la ruta; a igual nivel, lo más nuevo primero.
    let mut ranked: Vec<(u8, u8, SearchHit)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    let mut since_check = 0usize;
    let mut cut = false;
    'walk: while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > SEARCH_MAX_VISITED {
                cut = true;
                break 'walk;
            }
            since_check += 1;
            if since_check >= 1024 {
                since_check = 0;
                if Instant::now() > deadline {
                    cut = true;
                    break 'walk;
                }
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if kind.is_dir() {
                if !SEARCH_SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(path);
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let rel = match path.strip_prefix(root) {
                Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            };
            if is_blocked(&rel) {
                continue;
            }
            let norm_rel = norm(&rel);
            if !text.iter().all(|t| norm_rel.contains(t)) {
                continue;
            }
            let file_name = norm(rel.rsplit('/').next().unwrap_or(""));
            if !exts.iter().all(|e| file_name.ends_with(e.as_str())) {
                continue;
            }
            let (mut best, mut worst) = (3u8, 3u8);
            for t in &text {
                let level = if file_name == *t {
                    0
                } else if file_name.starts_with(t.as_str()) {
                    1
                } else if file_name.contains(t.as_str()) {
                    2
                } else {
                    3
                };
                best = best.min(level);
                worst = worst.max(level);
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            ranked.push((best, worst, SearchHit { rel_path: rel, size: meta.len(), modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH) }));
        }
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(b.2.modified.cmp(&a.2.modified)));
    let truncated = cut || ranked.len() > limit;
    ranked.truncate(limit);
    (ranked.into_iter().map(|(_, _, hit)| hit).collect(), truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_rutas_relativas_limpias() {
        assert_eq!(clean_parts("src/main.rs"), Some(vec!["src", "main.rs"]));
        assert_eq!(clean_parts("./app\\build/x.apk"), Some(vec!["app", "build", "x.apk"]));
        for bad in ["", "/etc/passwd", "\\\\server\\share\\x", "C:\\Windows\\win.ini", "c:x", "../x", "a/../../x", "a/..", "a/ .. /b", "a\u{0}b", "a/file.txt:secreto", "...", "a/. ."] {
            assert_eq!(clean_parts(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn la_lista_de_bloqueo() {
        for blocked in [".env", ".env.local", "config/.ENV.production", "keys/server.pem", "a.key", "id_rsa", "id_rsa.pub", "cert.p12", "release.keystore", "upload.jks", "credentials.json", "secrets.toml", ".git/config", "sub/.git/HEAD"] {
            assert!(is_blocked(blocked), "{blocked}");
        }
        for ok in ["src/env.rs", "environment.md", "app/build/outputs/apk/app-release.apk", "keyboard.rs", "docs/secrets-guide.md"] {
            assert!(!is_blocked(ok), "{ok}");
        }
    }

    #[test]
    fn reconoce_los_artefactos() {
        assert!(is_artifact("app/build/outputs/apk/debug/app-debug.apk"));
        assert!(is_artifact("build/outputs/mapping/release/mapping.txt"));
        assert!(is_artifact("demo.MP4"));
        assert!(is_artifact("docs/informe.pdf"));
        assert!(!is_artifact("src/main.rs"));
        assert!(!is_artifact("outputs/build.rs"));
        assert_eq!(mime_for("app-release.apk"), "application/vnd.android.package-archive");
    }

    fn mtime_tree() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-busca-{}", crate::ticket::new_token()));
        std::fs::create_dir_all(dir.join("app/build/outputs/apk")).unwrap();
        std::fs::create_dir_all(dir.join("app/src/main/java/com/ejemplo")).unwrap();
        std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/algo")).unwrap();
        std::fs::write(dir.join("app/build/outputs/apk/app-debug.apk"), b"apk").unwrap();
        std::fs::write(dir.join("app/build/outputs/apk/app-release.apk"), b"apk").unwrap();
        std::fs::write(dir.join("app/src/main/java/com/ejemplo/App.kt"), b"kt").unwrap();
        std::fs::write(dir.join("app/src/main/java/com/ejemplo/Canción.mp4"), b"mp4").unwrap();
        std::fs::write(dir.join("app/nota.txt"), b"nota").unwrap();
        std::fs::write(dir.join(".env"), b"CLAVE=1").unwrap();
        std::fs::write(dir.join(".git/objects/pack.apk"), b"git").unwrap();
        std::fs::write(dir.join("node_modules/algo/x.apk"), b"npm").unwrap();
        toca(&dir, "app/build/outputs/apk/app-debug.apk", 1_700_000_200);
        toca(&dir, "app/build/outputs/apk/app-release.apk", 1_700_000_100);
        dir
    }

    /// Mtime fijo, para que el orden por fecha no dependa del reloj.
    fn toca(root: &Path, rel: &str, secs: u64) {
        let path = root.join(rel);
        let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let times = std::fs::FileTimes::new().set_modified(t);
        std::fs::File::options().write(true).open(&path).unwrap().set_times(times).unwrap();
    }

    #[test]
    fn buscar_por_nombre_y_extension() {
        let root = mtime_tree();
        // Solo la extensión vale: trae todo lo que termina así, aunque esté en `build/`.
        let (hits, truncated) = search_files(&root, ".apk", 200);
        assert!(!truncated);
        let rels: Vec<&str> = hits.iter().map(|h| h.rel_path.as_str()).collect();
        assert_eq!(rels, ["app/build/outputs/apk/app-debug.apk", "app/build/outputs/apk/app-release.apk"]);
        // `*.apk` es lo mismo.
        assert_eq!(search_files(&root, "*.apk", 200).0.len(), 2);
        // Sin nada que buscar no vuelve nada.
        assert_eq!(search_files(&root, "   ", 200), (Vec::new(), false));
        // Todo tiene que estar en la ruta; minúsculas y sin tildes.
        let (hits, _) = search_files(&root, "CANCION mp4", 200);
        assert_eq!(hits.iter().map(|h| h.rel_path.as_str()).collect::<Vec<_>>(), ["app/src/main/java/com/ejemplo/Canción.mp4"]);
        // Lo bloqueado y las carpetas pesadas nunca salen.
        let (hits, _) = search_files(&root, "env", 200);
        assert!(hits.is_empty());
        let (hits, _) = search_files(&root, "pack", 200);
        assert!(hits.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn buscar_ordena_del_nombre_exact_a_la_ruta() {
        let root = std::env::temp_dir().join(format!("atic-ordena-{}", crate::ticket::new_token()));
        std::fs::create_dir_all(root.join("debug-old")).unwrap();
        std::fs::write(root.join("debug.log"), b"1").unwrap();
        std::fs::write(root.join("debug-app.txt"), b"2").unwrap();
        std::fs::write(root.join("mi-debug.txt"), b"3").unwrap();
        std::fs::write(root.join("debug-old/nota.txt"), b"4").unwrap();
        for (rel, secs) in [("debug.log", 4), ("debug-app.txt", 3), ("mi-debug.txt", 2), ("debug-old/nota.txt", 1)] {
            toca(&root, rel, 1_700_000_000 + secs);
        }
        // Nombre que parte con > contiene en el nombre > solo en la ruta.
        let (hits, truncated) = search_files(&root, "debug", 200);
        assert!(!truncated);
        let rels: Vec<&str> = hits.iter().map(|h| h.rel_path.as_str()).collect();
        assert_eq!(rels, ["debug.log", "debug-app.txt", "mi-debug.txt", "debug-old/nota.txt"]);
        // El nombre exacto va primero.
        let (hits, _) = search_files(&root, "debug.log", 200);
        assert_eq!(hits.iter().map(|h| h.rel_path.as_str()).collect::<Vec<_>>(), ["debug.log"]);
        // A igual nivel, lo más nuevo primero.
        std::fs::create_dir_all(root.join("otros")).unwrap();
        std::fs::write(root.join("otros/viejo.apk"), b"1").unwrap();
        std::fs::write(root.join("nuevo.apk"), b"2").unwrap();
        toca(&root, "otros/viejo.apk", 1_700_000_000);
        toca(&root, "nuevo.apk", 1_700_000_100);
        let (hits, _) = search_files(&root, ".apk", 200);
        assert_eq!(hits.iter().map(|h| h.rel_path.as_str()).collect::<Vec<_>>(), ["nuevo.apk", "otros/viejo.apk"]);
        // Con tope chico se avisa que hay más.
        let (hits, truncated) = search_files(&root, "debug", 2);
        assert!(truncated && hits.len() == 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn un_artefacto_tiene_que_ser_nuevo_para_git() {
        let root = std::env::temp_dir().join(format!("atic-artefactos-{}", crate::ticket::new_token()));
        std::fs::create_dir_all(root.join("assets")).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.name=Atic", "-c", "user.email=atic@example.com", "-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !git(&["init", "-q"]) {
            // Sin git no hay nada que probar.
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        std::fs::write(root.join("assets/logo.png"), b"png").unwrap();
        std::fs::write(root.join("assets/tono.wav"), b"wav").unwrap();
        std::fs::write(root.join(".gitignore"), b"build/\n").unwrap();
        assert!(git(&["add", "."]) && git(&["commit", "-q", "-m", "inicio"]));
        let since = SystemTime::UNIX_EPOCH;
        let rels = |root: &Path| {
            let mut rels: Vec<String> = find_artifacts(root, since, 50).into_iter().map(|a| a.rel_path).collect();
            rels.sort();
            rels
        };
        // Recién extraídos: nuevos en disco, pero git los tiene iguales a HEAD.
        assert!(rels(&root).is_empty());
        // Cambiado, nuevo sin seguir e ignorado: esos sí los dejó alguien.
        std::fs::write(root.join("assets/tono.wav"), b"wav nuevo").unwrap();
        std::fs::write(root.join("assets/grabacion.wav"), b"wav").unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("build/app.apk"), b"apk").unwrap();
        assert_eq!(rels(&root), ["assets/grabacion.wav", "assets/tono.wav", "build/app.apk"]);
        // Desde una subcarpeta del repo, las rutas siguen siendo relativas a ella.
        assert_eq!(rels(&root.join("assets")), ["grabacion.wav", "tono.wav"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fuera_de_un_repo_vale_la_fecha() {
        let root = mtime_tree();
        let found: Vec<String> = find_artifacts(&root, SystemTime::UNIX_EPOCH, 50).into_iter().map(|a| a.rel_path).collect();
        assert!(found.contains(&"app/build/outputs/apk/app-debug.apk".to_string()), "{found:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn buscar_no_sigue_symlinks() {
        let root = mtime_tree();
        let fuera = std::env::temp_dir().join(format!("atic-fuera-{}", crate::ticket::new_token()));
        std::fs::create_dir_all(&fuera).unwrap();
        std::fs::write(fuera.join("ajeno.apk"), b"x").unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(fuera.join("ajeno.apk"), root.join("enlace.apk")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(fuera.join("ajeno.apk"), root.join("enlace.apk")).is_ok();
        if linked {
            let (hits, _) = search_files(&root, ".apk", 200);
            assert_eq!(hits.len(), 2);
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&fuera);
    }
}
