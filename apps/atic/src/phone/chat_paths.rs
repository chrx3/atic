//! Archivos por ruta que el celular pide desde una conversación
//! ([`atic_sync::feature::CHAT_FILES`]): una imagen o un archivo que el agente nombró y que
//! queda fuera de su proyecto (una captura en `/tmp`, algo en `~/Downloads`).
//!
//! Un pedido solo vale si la ruta está en la carpeta del agente (que incluye su worktree) o
//! si el agente la nombró en lo que el PC le mandó al celular ([`note_entries`]); y nunca si
//! es sensible: carpetas de llaves y credenciales, archivos `.env`, llaves, el llavero de
//! Atic y lo que guarda en su carpeta de datos. Lo que dice la conversación puede venir de un
//! texto ajeno (inyección de instrucciones): la lista de bloqueo manda sobre todo lo demás.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use atic_core::MutexExt;

/// Tope de una imagen y de cualquier otro archivo, en bytes.
pub const MAX_IMAGE_BYTES: u64 = 20 << 20;
pub const MAX_OTHER_BYTES: u64 = 4 << 20;

/// Cuántas rutas nombradas se recuerdan por agente, y de cuántos agentes.
const MAX_MENTIONS: usize = 2000;
const MAX_AGENTS: usize = 64;
/// Cuántas rutas se sacan, como mucho, de una parte de la conversación.
const MAX_PER_ENTRY: usize = 200;

/// Por qué no se entrega un archivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Disabled,
    BadPath,
    NotFound,
    Blocked,
    OutOfScope,
    /// El tope que pasó, en bytes.
    TooBig(u64),
}

impl Refusal {
    /// El motivo, listo para mostrarlo en el celular.
    pub fn reason(self) -> String {
        match self {
            Refusal::Disabled => crate::i18n::t("pill.phone.path.disabled").to_string(),
            Refusal::BadPath | Refusal::NotFound => crate::i18n::t("pill.phone.path.notFound").to_string(),
            Refusal::Blocked => crate::i18n::t("pill.phone.path.blocked").to_string(),
            Refusal::OutOfScope => crate::i18n::t("pill.phone.path.outOfScope").to_string(),
            Refusal::TooBig(limit) => crate::i18n::tf("pill.phone.path.tooBig", &[("mb", &(limit >> 20))]),
        }
    }
}

/// Lo que cambia entre equipos y pruebas: dónde está la carpeta del usuario y la de datos de Atic.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub home: Option<PathBuf>,
    pub atic_data: Option<PathBuf>,
}

impl Env {
    pub fn current() -> Self {
        Self { home: crate::paths::home(), atic_data: crate::paths::atic_data_dir() }
    }
}

/// Un archivo aprobado: la ruta real y su tamaño.
#[derive(Debug, PartialEq, Eq)]
pub struct Approved {
    pub path: PathBuf,
    pub size: u64,
}

/// Revisa el pedido `raw` de un celular. `root` es la carpeta del agente; `mentioned` dice si
/// el agente nombró esa ruta (ya normalizada, ver [`mention_key`]).
pub fn check(env: &Env, raw: &str, root: Option<&Path>, mentioned: impl Fn(&str) -> bool) -> Result<Approved, Refusal> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(Refusal::BadPath);
    }
    let wanted = expand(raw.trim(), root, env.home.as_deref()).and_then(|p| lexical(&p)).ok_or(Refusal::BadPath)?;
    // Lo sensible no se confirma ni existiendo: primero la ruta tal como llegó…
    if is_sensitive(env, &wanted) {
        return Err(Refusal::Blocked);
    }
    let real = std::fs::canonicalize(&wanted).map_err(|_| Refusal::NotFound)?;
    // …y después la real (un symlink que lleva a una carpeta de llaves no pasa).
    if is_sensitive(env, &real) {
        return Err(Refusal::Blocked);
    }
    let meta = std::fs::metadata(&real).map_err(|_| Refusal::NotFound)?;
    if !meta.is_file() {
        return Err(Refusal::NotFound);
    }
    let in_root = root.and_then(|root| std::fs::canonicalize(root).ok()).is_some_and(|root| real.starts_with(root));
    if !in_root && !mentioned(&mention_key(&wanted)) {
        return Err(Refusal::OutOfScope);
    }
    let name = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let limit = if atic_sync::project::mime_for(&name).starts_with("image/") { MAX_IMAGE_BYTES } else { MAX_OTHER_BYTES };
    if meta.len() > limit {
        return Err(Refusal::TooBig(limit));
    }
    Ok(Approved { path: real, size: meta.len() })
}

/// `~` y las rutas relativas (a la carpeta del agente) pasan a absolutas.
fn expand(raw: &str, root: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    if raw == "~" {
        return None;
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return Some(home?.join(rest));
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(root?.join(path))
    }
}

/// Quita `.` y resuelve `..` sin tocar el disco; `None` si sube más allá de la raíz.
fn lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// La forma en que se guardan y se comparan las rutas nombradas.
pub fn mention_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) { text.to_lowercase() } else { text }
}

/// Carpetas bajo la del usuario que nunca se entregan.
const HOME_BLOCKED_DIRS: &[&str] = &[
    ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".tauri", ".claude", ".codex", ".azure", ".gemini", ".config/gh", ".config/gcloud", ".config/opencode",
    ".local/share/opencode", "Library/Keychains", "Library/Cookies", "AppData/Roaming/gnupg",
];
/// Archivos sueltos de la carpeta del usuario que nunca se entregan.
const HOME_BLOCKED_FILES: &[&str] = &[".netrc", ".git-credentials", ".npmrc", ".pypirc", ".pgpass", ".boto"];
/// Carpetas del sistema con configuración y claves.
#[cfg(unix)]
const SYSTEM_BLOCKED_DIRS: &[&str] = &["/etc", "/private/etc", "/var/db", "/private/var/db", "/var/root", "/private/var/root"];
#[cfg(not(unix))]
const SYSTEM_BLOCKED_DIRS: &[&str] = &[];
/// De la carpeta de datos de Atic solo se entregan estas (relativas a ella): los worktrees de los
/// agentes y las imágenes pegadas en Atic Code. Lo demás (claves, base de datos, cuentas…) no.
const ATIC_DATA_ALLOWED: &[&str] = &["worktrees", "pill/code-attachments"];

/// Si la ruta es de algo sensible. Mira la ruta tal cual (absoluta y sin `..`).
pub fn is_sensitive(env: &Env, path: &Path) -> bool {
    let text = path.to_string_lossy();
    // Los nombres de archivo y `.git` van por la regla de los proyectos; además, lo que dice «secreto».
    if atic_sync::project::is_blocked(&text) {
        return true;
    }
    if let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase()) {
        let named = name.contains("secret")
            || name.contains("credential")
            || name.ends_with(".env")
            || name.starts_with("id_dsa")
            || [".p8", ".ppk", ".kdbx", ".keychain", ".keychain-db", ".htpasswd", ".dockercfg"].iter().any(|ext| name.ends_with(ext));
        if named {
            return true;
        }
    }
    if SYSTEM_BLOCKED_DIRS.iter().any(|dir| path.starts_with(dir)) {
        return true;
    }
    for base in bases(env.home.as_deref()) {
        if HOME_BLOCKED_DIRS.iter().any(|dir| path.starts_with(base.join(dir))) || HOME_BLOCKED_FILES.iter().any(|file| path == base.join(file)) {
            return true;
        }
    }
    for base in bases(env.atic_data.as_deref()) {
        if let Ok(rest) = path.strip_prefix(&base) {
            return !ATIC_DATA_ALLOWED.iter().any(|allowed| rest.starts_with(allowed));
        }
    }
    false
}

/// La carpeta tal cual y su ruta real (en macOS, `/tmp` y `/var` son enlaces).
fn bases(dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let mut bases = vec![dir.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(dir) {
        if real != dir {
            bases.push(real);
        }
    }
    bases
}

// --- Lo que el agente nombró --------------------------------------------------------------

/// Las rutas absolutas que aparecen en el texto de una parte de la conversación: entre
/// comillas invertidas, en el destino de un enlace de Markdown o sueltas entre espacios.
fn mentioned_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut push = |candidate: &str| {
        let candidate = clean_candidate(candidate);
        if looks_absolute(&candidate) && candidate.len() <= atic_sync::MAX_FETCH_PATH && found.len() < MAX_PER_ENTRY && !found.contains(&candidate) {
            found.push(candidate);
        }
    };
    for (at, span) in text.split('`').enumerate() {
        if at % 2 == 1 {
            push(span);
        }
    }
    let mut rest = text;
    while let Some(start) = rest.find("](") {
        rest = &rest[start + 2..];
        if let Some(end) = rest.find(')') {
            push(&rest[..end]);
        }
    }
    for word in text.split_whitespace() {
        push(word);
    }
    found
}

/// Sin comillas ni puntuación alrededor, sin `file://` y sin el `:línea:columna` del final.
fn clean_candidate(raw: &str) -> String {
    let mut text = raw.trim().trim_start_matches(['(', '[', '{', '<', '"', '\'']).trim_end_matches([')', ']', '}', '>', '"', '\'', ',', ';', '.', '!', '?', ':']);
    text = text.strip_prefix("file://").unwrap_or(text);
    let mut end = text.len();
    for _ in 0..2 {
        match text[..end].rsplit_once(':') {
            Some((head, tail)) if !head.is_empty() && !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => end = head.len(),
            _ => break,
        }
    }
    text[..end].to_string()
}

fn looks_absolute(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/');
    (text.starts_with('/') && !text.starts_with("//") && text.len() > 1) || text.starts_with("~/") || drive
}

#[derive(Default)]
struct Seen {
    order: VecDeque<String>,
    set: HashSet<String>,
}

#[derive(Default)]
struct Mentions {
    by_agent: HashMap<String, Seen>,
    agents: VecDeque<String>,
}

static MENTIONS: LazyLock<Mutex<Mentions>> = LazyLock::new(Default::default);

/// Recuerda las rutas que el agente `agent_id` nombró en estas partes de la conversación (se llama
/// con lo que se le manda al celular, antes de mandarlo).
pub fn note_entries(agent_id: &str, entries: &[atic_sync::AgentEntry]) {
    note_with(agent_id, entries, crate::paths::home().as_deref());
}

fn note_with(agent_id: &str, entries: &[atic_sync::AgentEntry], home: Option<&Path>) {
    let mut keys: Vec<String> = Vec::new();
    for entry in entries {
        let mut texts = vec![entry.text.as_str()];
        if let Some(tool) = &entry.tool {
            texts.push(tool.target.as_str());
            texts.extend(tool.detail.as_deref());
        }
        for text in texts {
            for candidate in mentioned_in(text) {
                if let Some(path) = expand(&candidate, None, home).and_then(|p| lexical(&p)) {
                    keys.push(mention_key(&path));
                }
            }
        }
    }
    if keys.is_empty() {
        return;
    }
    let mut mentions = MENTIONS.lock_or_recover();
    if !mentions.by_agent.contains_key(agent_id) {
        if mentions.agents.len() >= MAX_AGENTS {
            if let Some(oldest) = mentions.agents.pop_front() {
                mentions.by_agent.remove(&oldest);
            }
        }
        mentions.agents.push_back(agent_id.to_string());
    }
    let seen = mentions.by_agent.entry(agent_id.to_string()).or_default();
    for key in keys {
        if seen.set.insert(key.clone()) {
            seen.order.push_back(key);
            if seen.order.len() > MAX_MENTIONS {
                if let Some(old) = seen.order.pop_front() {
                    seen.set.remove(&old);
                }
            }
        }
    }
}

/// Si el agente nombró esa ruta (con la forma de [`mention_key`]).
pub fn was_mentioned(agent_id: &str, key: &str) -> bool {
    MENTIONS.lock_or_recover().by_agent.get(agent_id).is_some_and(|seen| seen.set.contains(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atic_sync::{AgentEntry, EntryKind, ToolCall, ToolStatus};

    fn temp(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-chat-paths-{}-{what}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    /// La unidad para que una ruta de prueba sea absoluta: `C:` en Windows, nada en el resto.
    fn drive() -> &'static str {
        if cfg!(windows) { "C:" } else { "" }
    }

    fn write(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; bytes]).unwrap();
    }

    struct Fixture {
        base: PathBuf,
        env: Env,
        root: PathBuf,
    }

    fn fixture(what: &str) -> Fixture {
        let base = temp(what);
        let env = Env { home: Some(base.join("home")), atic_data: Some(base.join("home/Library/Application Support/com.ciat.atic")) };
        let root = base.join("proyecto");
        std::fs::create_dir_all(&root).unwrap();
        Fixture { base, env, root }
    }

    fn nobody(_: &str) -> bool {
        false
    }

    #[test]
    fn lo_de_la_carpeta_del_agente_se_entrega_con_ruta_absoluta_o_relativa() {
        let f = fixture("carpeta");
        write(&f.root.join("docs/captura.png"), 10);
        let approved = check(&f.env, f.root.join("docs/captura.png").to_str().unwrap(), Some(&f.root), nobody).unwrap();
        assert_eq!(approved, Approved { path: f.root.join("docs/captura.png"), size: 10 });
        assert!(check(&f.env, "docs/captura.png", Some(&f.root), nobody).is_ok());
        assert!(check(&f.env, "./docs/../docs/captura.png", Some(&f.root), nobody).is_ok());
        // Una relativa sin carpeta de agente no sirve, ni una que sale de ella.
        assert_eq!(check(&f.env, "docs/captura.png", None, nobody), Err(Refusal::BadPath));
        write(&f.base.join("afuera.txt"), 1);
        assert_eq!(check(&f.env, "../afuera.txt", Some(&f.root), nobody), Err(Refusal::OutOfScope));
        // Una carpeta no es un archivo.
        assert_eq!(check(&f.env, "docs", Some(&f.root), nobody), Err(Refusal::NotFound));
        assert_eq!(check(&f.env, "no-existe.png", Some(&f.root), nobody), Err(Refusal::NotFound));
    }

    #[test]
    fn fuera_de_la_carpeta_solo_si_el_agente_lo_nombro() {
        let f = fixture("nombrado");
        let shot = f.base.join("tmp/pantallazo.png");
        write(&shot, 5);
        let text = shot.to_str().unwrap();
        assert_eq!(check(&f.env, text, Some(&f.root), nobody), Err(Refusal::OutOfScope));
        let named = |key: &str| key == mention_key(&shot);
        assert_eq!(check(&f.env, text, Some(&f.root), named).unwrap().size, 5);
        // Otra ruta sin nombrar sigue fuera.
        write(&f.base.join("tmp/otro.png"), 5);
        assert_eq!(check(&f.env, f.base.join("tmp/otro.png").to_str().unwrap(), Some(&f.root), named), Err(Refusal::OutOfScope));
        // Con `~` también.
        let home_file = f.base.join("home/Downloads/informe.pdf");
        write(&home_file, 3);
        let named_home = |key: &str| key == mention_key(&home_file);
        assert!(check(&f.env, "~/Downloads/informe.pdf", Some(&f.root), named_home).is_ok());
        assert_eq!(check(&f.env, "~/Downloads/informe.pdf", Some(&f.root), nobody), Err(Refusal::OutOfScope));
    }

    #[test]
    fn lo_sensible_no_se_entrega_ni_dentro_de_la_carpeta_ni_nombrado() {
        let f = fixture("sensible");
        let everyone = |_: &str| true;
        let home = f.base.join("home");
        let data = f.env.atic_data.clone().unwrap();
        for sensitive in [
            home.join(".ssh/id_rsa"),
            home.join(".ssh/config"),
            home.join(".aws/credentials"),
            home.join(".gnupg/pubring.kbx"),
            home.join(".kube/config"),
            home.join(".docker/config.json"),
            home.join(".tauri/atic.key"),
            home.join("Library/Keychains/login.keychain-db"),
            home.join(".claude/settings.json"),
            home.join(".codex/auth.json"),
            home.join(".config/gh/hosts.yml"),
            home.join(".netrc"),
            home.join(".git-credentials"),
            home.join("proyecto/.env"),
            home.join("proyecto/.env.production"),
            home.join("proyecto/certificado.pem"),
            home.join("proyecto/firma.key"),
            home.join("proyecto/mis-secretos.txt"),
            home.join("proyecto/Client_Secret.json"),
            home.join("proyecto/aws-credentials.txt"),
            f.root.join(".env"),
            f.root.join("config/server.pem"),
            f.root.join("app/secrets.yaml"),
            f.root.join(".git/config"),
            data.join("secrets.dev.json"),
            data.join("pill/phone-key.dev"),
            data.join("config.json"),
            data.join("accounts/uno.json"),
            data.join("atic.db3"),
        ] {
            write(&sensitive, 4);
            let wanted = sensitive.to_str().unwrap();
            assert_eq!(check(&f.env, wanted, Some(&f.root), everyone), Err(Refusal::Blocked), "{wanted}");
            assert_eq!(check(&f.env, wanted, Some(sensitive.parent().unwrap()), nobody), Err(Refusal::Blocked), "{wanted} desde su carpeta");
        }
        // Con `~` y con rodeos.
        assert_eq!(check(&f.env, "~/.ssh/id_rsa", Some(&f.root), everyone), Err(Refusal::Blocked));
        assert_eq!(check(&f.env, "~/proyecto/../.ssh/id_rsa", Some(&f.root), everyone), Err(Refusal::Blocked));
        assert_eq!(check(&f.env, "../home/.ssh/id_rsa", Some(&f.root), everyone), Err(Refusal::Blocked));
        // Lo de la carpeta de Atic que sí sirve: los worktrees y las imágenes pegadas.
        write(&data.join("worktrees/abc/src/lib.rs"), 2);
        write(&data.join("pill/code-attachments/pegado.png"), 2);
        assert!(check(&f.env, data.join("worktrees/abc/src/lib.rs").to_str().unwrap(), Some(&data.join("worktrees/abc")), nobody).is_ok());
        assert!(check(&f.env, data.join("pill/code-attachments/pegado.png").to_str().unwrap(), Some(&f.root), everyone).is_ok());
        // …pero un .env dentro de un worktree no.
        write(&data.join("worktrees/abc/.env"), 2);
        assert_eq!(check(&f.env, data.join("worktrees/abc/.env").to_str().unwrap(), Some(&data.join("worktrees/abc")), nobody), Err(Refusal::Blocked));
    }

    #[cfg(unix)]
    #[test]
    fn un_enlace_hacia_una_llave_no_pasa() {
        let f = fixture("enlace");
        write(&f.base.join("home/.ssh/id_ed25519"), 4);
        std::os::unix::fs::symlink(f.base.join("home/.ssh/id_ed25519"), f.root.join("foto.png")).unwrap();
        assert_eq!(check(&f.env, "foto.png", Some(&f.root), |_| true), Err(Refusal::Blocked));
        // Uno hacia afuera, sin nombrar, tampoco.
        write(&f.base.join("otro/dato.txt"), 1);
        std::os::unix::fs::symlink(f.base.join("otro/dato.txt"), f.root.join("dato.txt")).unwrap();
        assert_eq!(check(&f.env, "dato.txt", Some(&f.root), nobody), Err(Refusal::OutOfScope));
    }

    #[test]
    fn el_tope_es_de_20_mb_para_imagenes_y_4_mb_para_lo_demas() {
        let f = fixture("tope");
        write(&f.root.join("grande.png"), MAX_IMAGE_BYTES as usize);
        write(&f.root.join("enorme.png"), MAX_IMAGE_BYTES as usize + 1);
        write(&f.root.join("notas.txt"), MAX_OTHER_BYTES as usize);
        write(&f.root.join("log.txt"), MAX_OTHER_BYTES as usize + 1);
        write(&f.root.join("video.mp4"), MAX_OTHER_BYTES as usize + 1);
        assert!(check(&f.env, "grande.png", Some(&f.root), nobody).is_ok());
        assert_eq!(check(&f.env, "enorme.png", Some(&f.root), nobody), Err(Refusal::TooBig(MAX_IMAGE_BYTES)));
        assert!(check(&f.env, "notas.txt", Some(&f.root), nobody).is_ok());
        assert_eq!(check(&f.env, "log.txt", Some(&f.root), nobody), Err(Refusal::TooBig(MAX_OTHER_BYTES)));
        assert_eq!(check(&f.env, "video.mp4", Some(&f.root), nobody), Err(Refusal::TooBig(MAX_OTHER_BYTES)));
        assert!(Refusal::TooBig(MAX_OTHER_BYTES).reason().contains('4'));
    }

    #[test]
    fn las_rutas_nombradas_salen_del_texto_y_de_las_herramientas() {
        let found = mentioned_in("Guardé la captura en `/tmp/capturas/pantalla 1.png` y el informe en /Users/ana/Informe.pdf. Mira [el log](/var/log/app.log) y ~/Descargas/foto.jpg:12, https://sitio.cl/a.png no, //comentario tampoco, ni /");
        assert_eq!(found, vec!["/tmp/capturas/pantalla 1.png", "/var/log/app.log", "/Users/ana/Informe.pdf", "~/Descargas/foto.jpg"]);
        assert!(mentioned_in("(\"/a/b.txt\"), '/c/d.txt';").contains(&"/a/b.txt".to_string()));
        assert_eq!(mentioned_in("C:\\Users\\ana\\foto.png y C:/tmp/x.txt").len(), 2);
        assert!(mentioned_in("sin rutas por aquí").is_empty());
    }

    #[test]
    fn lo_que_se_le_manda_al_celular_queda_como_nombrado_por_agente() {
        let entry = |text: &str, target: &str| AgentEntry {
            kind: EntryKind::Assistant,
            text: text.into(),
            images: vec![],
            tool: (!target.is_empty()).then(|| ToolCall {
                id: "t".into(),
                verb: "Read".into(),
                target: target.into(),
                status: ToolStatus::Done,
                detail: Some("salió en /tmp/salida/resultado.png".into()),
                diff: None,
                truncated: false,
            }),
        };
        // En Windows una ruta sin unidad (`/tmp/x`) no es absoluta: ahí van con `C:`.
        let d = drive();
        let home = PathBuf::from(format!("{d}/Users/ana"));
        let entry = |text: &str, target: &str| {
            let mut e = entry(&text.replace("/tmp/", &format!("{d}/tmp/")), &target.replace("/repo/", &format!("{d}/repo/")));
            if let Some(tool) = e.tool.as_mut() {
                tool.detail = tool.detail.as_ref().map(|t| t.replace("/tmp/", &format!("{d}/tmp/")));
            }
            e
        };
        note_with("agente-1", &[entry("Mira /tmp/captura.png y ~/Descargas/../Escritorio/foto.jpg", "/repo/src/main.rs"), entry("nada", "")], Some(&home));
        let key = |p: &str| mention_key(Path::new(&format!("{d}{p}")));
        assert!(was_mentioned("agente-1", &key("/tmp/captura.png")));
        assert!(was_mentioned("agente-1", &key("/Users/ana/Escritorio/foto.jpg")));
        assert!(was_mentioned("agente-1", &key("/repo/src/main.rs")));
        assert!(was_mentioned("agente-1", &key("/tmp/salida/resultado.png")));
        // Cada agente tiene lo suyo.
        assert!(!was_mentioned("agente-2", &key("/tmp/captura.png")));
        assert!(!was_mentioned("agente-1", &key("/tmp/otra.png")));
    }

    #[test]
    fn lo_nombrado_tiene_tope_por_agente_y_en_total() {
        let d = drive();
        let text = |i: usize| AgentEntry { kind: EntryKind::Assistant, text: format!("{d}/tmp/tope/{i}.png"), images: vec![], tool: None };
        let key = |i: usize| mention_key(Path::new(&format!("{d}/tmp/tope/{i}.png")));
        let entries: Vec<_> = (0..MAX_MENTIONS + 5).map(text).collect();
        note_with("agente-tope", &entries, None);
        assert!(!was_mentioned("agente-tope", &key(0)), "lo más viejo se olvida");
        assert!(was_mentioned("agente-tope", &key(MAX_MENTIONS + 4)));
        for i in 0..MAX_AGENTS + 2 {
            note_with(&format!("agente-lleno-{i}"), &[text(1)], None);
        }
        assert!(!was_mentioned("agente-lleno-0", &key(1)));
        assert!(was_mentioned(&format!("agente-lleno-{}", MAX_AGENTS + 1), &key(1)));
    }
}
