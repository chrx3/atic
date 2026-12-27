//! `.atic/app.json`: cómo abrir una copia aparte de la app de un proyecto, y la aprobación de
//! la persona sin la que no corre nada de eso.
//!
//! El archivo viene del repo, o sea que puede ser ajeno: `build` y `run` son comandos. Se leen
//! sin shell, y solo se ejecutan si la persona aprobó en la interfaz exactamente ese contenido
//! (una huella del archivo ya interpretado; si cambia, se vuelve a pedir). Ni un agente ni una
//! herramienta MCP pueden aprobar: [`trust`] solo lo llama el botón (`ui.rs`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// El archivo por proyecto, relativo a la raíz.
pub const CONFIG_FILE: &str = ".atic/app.json";
/// Lo aprobado, en la carpeta de datos de Atic (nunca en el repo).
const TRUST_FILE: &str = "app-trust.json";

const DEFAULT_BUILD_TIMEOUT_S: u64 = 900;
const DEFAULT_READY_TIMEOUT_S: u64 = 120;
const DEFAULT_IDLE_MIN: u64 = 10;

/// Los límites del tamaño de la ventana de un navegador.
pub const MIN_SIDE: u32 = 240;
pub const MAX_SIDE: u32 = 2560;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Desktop,
    Web,
    Terminal,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Desktop => "desktop",
            Kind::Web => "web",
            Kind::Terminal => "terminal",
        }
    }
}

/// Un comando: texto que se parte en palabras (con comillas, sin shell) o la lista ya partida.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Line {
    Text(String),
    Args(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildFull {
    pub run: Line,
    #[serde(rename = "timeoutS", default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

/// `build`: el comando solo, o con su tiempo máximo.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Build {
    Line(Line),
    Full(BuildFull),
}

/// `ready.port`: `true` es el puerto `${PORT}`, o un número fijo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PortSpec {
    Own(bool),
    Fixed(u16),
}

/// Cuándo la copia está lista: todo lo que se declare tiene que cumplirse.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Ready {
    /// Un texto que aparece en su salida.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<PortSpec>,
    /// Tiene una ventana visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// Lo que se espera todavía después de cumplirse lo demás.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Light,
    Dark,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Variant {
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Argumentos que se agregan al final de `run`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Solo web: el `prefers-color-scheme` del navegador.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<Scheme>,
}

/// El archivo tal cual. Lo desconocido se rechaza para pillar typos al tiro.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AppFile {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    pub run: Line,
    /// Carpeta donde corren `build` y `run`, relativa a la raíz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub ready: Ready,
    /// Solo web: la dirección local a mostrar (por defecto `http://127.0.0.1:${PORT}/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Solo web: deja que la página cargue cosas de internet (fuentes, CDN). Por defecto no.
    #[serde(default)]
    pub external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<Variant>,
    /// Minutos sin uso tras los que se cierra sola.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_min: Option<u64>,
}

/// Dónde está el proyecto de una conversación.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// El checkout principal: es la llave de la aprobación.
    pub repo: PathBuf,
    /// La carpeta donde trabaja la conversación (su worktree, si va aislada).
    pub worktree: PathBuf,
}

impl Project {
    /// El archivo que vale: el del worktree; si no lo trae (por ejemplo, aún sin commitear), el
    /// del checkout principal.
    pub fn config_path(&self) -> Option<PathBuf> {
        [&self.worktree, &self.repo].into_iter().map(|root| root.join(CONFIG_FILE)).find(|path| path.is_file())
    }
}

/// Corre git en `dir` y devuelve su salida; `None` si no salió bien.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']).to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// El proyecto de una conversación que trabaja en `cwd`. `known` es (checkout principal,
/// worktree) de un subagente aislado. Toca el disco y corre git: nunca en el hilo de la interfaz.
pub fn locate(cwd: &Path, known: Option<(PathBuf, PathBuf)>) -> Project {
    if let Some((repo, worktree)) = known {
        return Project { repo, worktree };
    }
    let Some(top) = git(cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from) else {
        // Sin git: la carpeta más cercana hacia arriba que traiga el archivo.
        let root = cwd.ancestors().find(|dir| dir.join(CONFIG_FILE).is_file()).unwrap_or(cwd).to_path_buf();
        return Project { repo: root.clone(), worktree: root };
    };
    // En un worktree enlazado, el `.git` común es el del checkout principal.
    let main = git(cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .map(PathBuf::from)
        .filter(|common| common.file_name().is_some_and(|name| name == ".git"))
        .and_then(|common| common.parent().map(Path::to_path_buf));
    Project { repo: main.unwrap_or_else(|| top.clone()), worktree: top }
}

/// Lee y valida el archivo del proyecto. El error está escrito para que el agente lo arregle.
pub fn load(project: &Project) -> Result<AppFile, String> {
    let Some(path) = project.config_path() else {
        return Err(format!(
            "este proyecto no trae `{CONFIG_FILE}`: créalo en «{}» con `kind` (desktop, web o terminal), `run` y, si hace falta, `build`, `env`, `ready` y `variants` (ver docs/VER_LA_APP.md de Atic). La persona tiene que aprobarlo en Atic Code antes de que corra",
            project.worktree.display()
        ));
    };
    let text = std::fs::read_to_string(&path).map_err(|error| format!("no pude leer «{}»: {error}", path.display()))?;
    parse(&text)
}

/// El texto del archivo, validado.
pub fn parse(text: &str) -> Result<AppFile, String> {
    let file: AppFile = serde_json::from_str(text).map_err(|error| format!("«{CONFIG_FILE}» no vale: {error}"))?;
    let bad = |what: &str| Err(format!("«{CONFIG_FILE}»: {what}"));
    split(&file.run)?;
    if let Some(build) = &file.build {
        split(match build {
            Build::Line(line) => line,
            Build::Full(full) => &full.run,
        })?;
    }
    if let Some(cwd) = &file.cwd {
        // Solo carpetas: en Windows «/etc» y «C:x» no cuentan como absolutas y también se salen.
        if !Path::new(cwd).components().all(|part| matches!(part, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
            return bad("`cwd` es una ruta relativa a la raíz del proyecto, sin «..»");
        }
    }
    let names = file.env.iter().chain(file.variants.iter().flat_map(|variant| variant.env.iter()));
    for (name, value) in names {
        if name.trim().is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return bad("`env` trae un nombre o un valor que no sirve como variable de entorno");
        }
    }
    for (n, variant) in file.variants.iter().enumerate() {
        if variant.name.is_empty() || variant.name.len() > 32 || !variant.name.chars().all(|c| c.is_alphanumeric() || "-_".contains(c)) {
            return bad("cada variante lleva un `name` corto, de letras, números, `-` o `_`");
        }
        if file.variants[..n].iter().any(|other| other.name == variant.name) {
            return bad("hay dos variantes con el mismo `name`");
        }
    }
    Ok(file)
}

/// El programa y sus argumentos, sin shell: espacios separan, comillas simples o dobles agrupan.
pub fn split(line: &Line) -> Result<Vec<String>, String> {
    let words = match line {
        Line::Args(args) => args.clone(),
        Line::Text(text) => {
            let mut words = Vec::new();
            let mut word = String::new();
            let (mut quote, mut started) = (None, false);
            for letter in text.chars() {
                match quote {
                    Some(end) if letter == end => quote = None,
                    Some(_) => word.push(letter),
                    None if letter == '"' || letter == '\'' => (quote, started) = (Some(letter), true),
                    None if letter.is_whitespace() => {
                        if started {
                            words.push(std::mem::take(&mut word));
                            started = false;
                        }
                    }
                    None => {
                        word.push(letter);
                        started = true;
                    }
                }
            }
            if quote.is_some() {
                return Err(format!("«{CONFIG_FILE}»: faltan comillas por cerrar en `{text}`"));
            }
            if started {
                words.push(word);
            }
            words
        }
    };
    if words.first().map_or(true, |program| program.trim().is_empty()) {
        return Err(format!("«{CONFIG_FILE}»: hay un comando vacío"));
    }
    if words.iter().any(|word| word.contains('\0')) {
        return Err(format!("«{CONFIG_FILE}»: un comando trae un NUL"));
    }
    Ok(words)
}

/// Lo que cambia en cada ejecución.
#[derive(Clone, Debug)]
pub struct Vars {
    pub repo: PathBuf,
    pub worktree: PathBuf,
    /// La carpeta temporal propia de esta copia.
    pub tmp: PathBuf,
    /// Un puerto libre.
    pub port: u16,
}

impl Vars {
    pub fn fill(&self, text: &str) -> String {
        text.replace("${WORKTREE}", &self.worktree.display().to_string())
            .replace("${REPO}", &self.repo.display().to_string())
            .replace("${TMP}", &self.tmp.display().to_string())
            .replace("${PORT}", &self.port.to_string())
    }
}

/// Lo que hay que hacer para abrir una variante, ya con las variables reemplazadas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub kind: Kind,
    pub variant: String,
    pub build: Option<(Vec<String>, u64)>,
    pub run: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub ready_log: Option<String>,
    pub ready_port: Option<u16>,
    pub ready_window: bool,
    pub ready_timeout_s: u64,
    pub delay_ms: u64,
    pub url: Option<String>,
    pub external: bool,
    pub size: Size,
    pub scheme: Option<Scheme>,
    pub idle_min: u64,
}

impl AppFile {
    pub fn variant_names(&self) -> Vec<String> {
        self.variants.iter().map(|variant| variant.name.clone()).collect()
    }

    /// La variante pedida o, sin pedir, la primera (ninguna si el archivo no trae).
    fn variant(&self, name: Option<&str>) -> Result<Variant, String> {
        match name {
            None => Ok(self.variants.first().cloned().unwrap_or_default()),
            Some(name) => self.variants.iter().find(|variant| variant.name == name).cloned().ok_or_else(|| {
                let names = self.variant_names();
                if names.is_empty() {
                    format!("«{CONFIG_FILE}» no declara variantes: no pases `variant`")
                } else {
                    format!("no existe la variante «{name}»; hay: {}", names.join(", "))
                }
            }),
        }
    }

    pub fn plan(&self, variant: Option<&str>, vars: &Vars) -> Result<Plan, String> {
        let variant = self.variant(variant)?;
        let fill = |words: Vec<String>| words.iter().map(|word| vars.fill(word)).collect::<Vec<_>>();
        let build = match &self.build {
            None => None,
            Some(Build::Line(line)) => Some((fill(split(line)?), DEFAULT_BUILD_TIMEOUT_S)),
            Some(Build::Full(full)) => Some((fill(split(&full.run)?), full.timeout_s.unwrap_or(DEFAULT_BUILD_TIMEOUT_S).clamp(1, 3600))),
        };
        let mut run = fill(split(&self.run)?);
        run.extend(variant.args.iter().map(|arg| vars.fill(arg)));
        let mut env = self.env.clone();
        env.extend(variant.env.clone());
        let ready_port = match self.ready.port {
            Some(PortSpec::Fixed(port)) => Some(port),
            Some(PortSpec::Own(true)) => Some(vars.port),
            Some(PortSpec::Own(false)) => None,
            // Una web sin decir nada: cuando atienda en el puerto que se le dio.
            None if self.kind == Kind::Web && self.ready.log.is_none() => Some(vars.port),
            None => None,
        };
        let size = self.size.unwrap_or(Size { width: 1280, height: 800 });
        let cwd = match &self.cwd {
            Some(dir) => vars.worktree.join(dir),
            None => vars.worktree.clone(),
        };
        Ok(Plan {
            kind: self.kind,
            variant: variant.name.clone(),
            build,
            run,
            cwd,
            env: env.iter().map(|(name, value)| (name.clone(), vars.fill(value))).collect(),
            ready_log: self.ready.log.as_ref().map(|text| vars.fill(text)).filter(|text| !text.is_empty()),
            ready_port,
            // De escritorio, sin decir otra cosa, lista es con una ventana a la vista.
            ready_window: self.ready.window.unwrap_or(self.kind == Kind::Desktop),
            ready_timeout_s: self.ready.timeout_s.unwrap_or(DEFAULT_READY_TIMEOUT_S).clamp(1, 900),
            delay_ms: self.ready.delay_ms.unwrap_or(if self.kind == Kind::Desktop { 800 } else { 0 }).min(30_000),
            url: (self.kind == Kind::Web).then(|| vars.fill(self.url.as_deref().unwrap_or("http://127.0.0.1:${PORT}/"))),
            external: self.external,
            size: Size { width: size.width.clamp(MIN_SIDE, MAX_SIDE), height: size.height.clamp(MIN_SIDE, MAX_SIDE) },
            scheme: variant.color_scheme,
            idle_min: self.idle_min.unwrap_or(DEFAULT_IDLE_MIN).clamp(1, 60),
        })
    }

    /// La huella de todo el archivo ya interpretado: cambiar cualquier cosa (un comando, una
    /// variable, una variante) deja sin efecto la aprobación anterior.
    pub fn fingerprint(&self) -> u64 {
        fnv1a64(serde_json::to_string(self).unwrap_or_default().as_bytes())
    }
}

/// FNV-1a de 64 bits, sin dependencias: distingue un archivo de otro.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Lo aprobado: por repo, el contenido entero del archivo ya interpretado. Se compara el
/// contenido y no una huella: con una de 64 bits se podría armar a propósito otro `app.json`
/// que calce con el aprobado. Cada entrada se guarda suelta, así una que no se entienda (de
/// otra versión de Atic) no se lleva a las demás.
#[derive(Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    repos: HashMap<String, serde_json::Value>,
}

fn trust_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(Mutex::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn repo_key(repo: &Path) -> String {
    crate::code::worktrees::canonical(repo).unwrap_or_else(|_| repo.to_path_buf()).display().to_string()
}

fn trust_path() -> Option<PathBuf> {
    crate::paths::atic_data_dir().map(|data| data.join(TRUST_FILE))
}

/// ¿La persona aprobó justo este contenido para este repo?
pub fn is_trusted(repo: &Path, file: &AppFile) -> bool {
    let _guard = trust_lock();
    trust_path().is_some_and(|path| trusted_in(&path, repo, file))
}

/// Si el archivo de aprobaciones falta o no se entiende, nada está aprobado.
fn trusted_in(path: &Path, repo: &Path, file: &AppFile) -> bool {
    let stored = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<TrustFile>(&bytes).ok());
    let approved = stored.and_then(|mut stored| stored.repos.remove(&repo_key(repo)));
    approved.and_then(|value| serde_json::from_value::<AppFile>(value).ok()).is_some_and(|approved| approved == *file)
}

/// Anota la aprobación. Solo la llama el botón de la interfaz, con la persona delante.
pub fn trust(repo: &Path, file: &AppFile) -> std::io::Result<()> {
    let _guard = trust_lock();
    let path = trust_path().ok_or_else(|| std::io::Error::other("sin carpeta de datos"))?;
    trust_in(&path, repo, file)
}

/// Relee antes de escribir (otro Atic abierto comparte el archivo). Lo que no se puede leer no
/// se pisa; lo que no se entiende se pisa solo después de dejar una copia al lado.
fn trust_in(path: &Path, repo: &Path, file: &AppFile) -> std::io::Result<()> {
    let mut stored = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<TrustFile>(&bytes) {
            Ok(stored) => stored,
            Err(error) => {
                let copy = atic_core::keep_broken(path).ok_or_else(|| std::io::Error::other(format!("«{}» está dañado y no se pudo copiar: {error}", path.display())))?;
                tracing::warn!(%error, copia = %copy.display(), "atic_app: aprobaciones ilegibles, se parte de cero");
                TrustFile::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => TrustFile::default(),
        Err(error) => return Err(error),
    };
    stored.repos.insert(repo_key(repo), serde_json::to_value(file).map_err(std::io::Error::other)?);
    let text = serde_json::to_string_pretty(&stored).map_err(std::io::Error::other)?;
    atic_core::write_atomic_str(path, &text).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-app-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn vars() -> Vars {
        Vars { repo: "/r".into(), worktree: "/w t".into(), tmp: "/tmp/x".into(), port: 4321 }
    }

    const FULL: &str = r#"{
        "kind": "desktop",
        "build": {"run": "make app", "timeoutS": 60},
        "run": "${WORKTREE}/out/app --data ${TMP}/d",
        "env": {"DATA": "${TMP}/data", "MODE": "a"},
        "variants": [{"name": "claro", "env": {"MODE": "light"}}, {"name": "oscuro", "args": ["--dark"]}]
    }"#;

    #[test]
    fn las_variables_se_reemplazan_despues_de_partir_el_comando() {
        let plan = parse(FULL).unwrap().plan(None, &vars()).unwrap();
        // Una ruta con espacios sigue siendo un solo argumento.
        assert_eq!(plan.run, ["/w t/out/app", "--data", "/tmp/x/d"]);
        assert_eq!(plan.variant, "claro");
        assert_eq!(plan.env, [("DATA".to_string(), "/tmp/x/data".to_string()), ("MODE".to_string(), "light".to_string())]);
        assert_eq!(plan.build, Some((vec!["make".to_string(), "app".to_string()], 60)));
        assert!(plan.ready_window, "de escritorio espera la ventana");
    }

    #[test]
    fn la_variante_pedida_suma_sus_argumentos() {
        let file = parse(FULL).unwrap();
        let plan = file.plan(Some("oscuro"), &vars()).unwrap();
        assert_eq!(plan.run.last().map(String::as_str), Some("--dark"));
        assert_eq!(plan.env[1].1, "a");
        let error = file.plan(Some("azul"), &vars()).unwrap_err();
        assert!(error.contains("claro, oscuro"), "{error}");
    }

    #[test]
    fn una_web_sin_decir_nada_espera_su_puerto_y_abre_en_local() {
        let plan = parse(r#"{"kind": "web", "run": ["serve", "-p", "${PORT}"]}"#).unwrap().plan(None, &vars()).unwrap();
        assert_eq!(plan.ready_port, Some(4321));
        assert_eq!(plan.url.as_deref(), Some("http://127.0.0.1:4321/"));
        assert!(!plan.ready_window && !plan.external);
        assert_eq!(plan.size, Size { width: 1280, height: 800 });
    }

    #[test]
    fn lo_desconocido_o_peligroso_se_rechaza() {
        for bad in [
            r#"{"kind": "desktop", "run": "a", "shell": true}"#,
            r#"{"kind": "movil", "run": "a"}"#,
            r#"{"kind": "desktop", "run": ""}"#,
            r#"{"kind": "desktop", "run": "a 'b"}"#,
            r#"{"kind": "desktop", "run": "a", "cwd": "../otro"}"#,
            r#"{"kind": "desktop", "run": "a", "cwd": "/etc"}"#,
            r#"{"kind": "desktop", "run": "a", "env": {"A=B": "1"}}"#,
            r#"{"kind": "desktop", "run": "a", "variants": [{"name": "../x"}]}"#,
            r#"{"kind": "desktop", "run": "a", "variants": [{"name": "x"}, {"name": "x"}]}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cualquier_cambio_cambia_la_huella_pero_el_formato_no() {
        let base = parse(FULL).unwrap().fingerprint();
        let reformatted = serde_json::to_string_pretty(&parse(FULL).unwrap()).unwrap();
        assert_eq!(parse(&reformatted).unwrap().fingerprint(), base);
        for (from, to) in [("make app", "make evil"), ("out/app", "out/otra"), ("\"light\"", "\"dark\""), ("--dark", "--x"), ("\"a\"", "\"b\"")] {
            let changed = FULL.replacen(from, to, 1);
            assert_ne!(changed, FULL);
            assert_ne!(parse(&changed).unwrap().fingerprint(), base, "{from} → {to}");
        }
    }

    #[test]
    fn la_aprobacion_vale_solo_para_ese_contenido_y_ese_repo() {
        let (one, two) = (temp("uno"), temp("dos"));
        let approved = parse(FULL).unwrap();
        let changed = parse(&FULL.replacen("make app", "make evil", 1)).unwrap();
        assert!(!is_trusted(&one, &approved));
        trust(&one, &approved).unwrap();
        assert!(is_trusted(&one, &approved));
        assert!(!is_trusted(&one, &changed), "cambió el archivo");
        assert!(!is_trusted(&two, &approved), "otro repo");
        let _ = std::fs::remove_dir_all(one);
        let _ = std::fs::remove_dir_all(two);
    }

    #[test]
    fn un_archivo_de_aprobaciones_danado_no_aprueba_nada_y_deja_copia() {
        // En un archivo propio: el de verdad lo comparten las demás pruebas.
        let dir = temp("danado");
        let (path, repo) = (dir.join(TRUST_FILE), dir.join("repo"));
        let file = parse(FULL).unwrap();
        for broken in ["{a medias", r#"{"repos": []}"#] {
            std::fs::write(&path, broken).unwrap();
            assert!(!trusted_in(&path, &repo, &file));
            trust_in(&path, &repo, &file).unwrap();
            assert!(trusted_in(&path, &repo, &file));
        }
        assert_eq!(std::fs::read_to_string(dir.join(format!("{TRUST_FILE}.invalido"))).unwrap(), "{a medias");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn una_entrada_que_no_se_entiende_no_se_lleva_las_demas() {
        let dir = temp("mezcla");
        let (path, old, new) = (dir.join(TRUST_FILE), dir.join("viejo"), dir.join("nuevo"));
        let file = parse(FULL).unwrap();
        // Una huella suelta u otro campo de una versión futura no aprueban.
        let mut other = serde_json::to_value(&file).unwrap();
        other["algoNuevo"] = serde_json::json!(true);
        for unknown in [serde_json::json!(7), other] {
            let mut repos = serde_json::Map::new();
            repos.insert(repo_key(&old), unknown.clone());
            std::fs::write(&path, serde_json::json!({ "repos": repos }).to_string()).unwrap();
            assert!(!trusted_in(&path, &old, &file));
            trust_in(&path, &new, &file).unwrap();
            assert!(trusted_in(&path, &new, &file));
            let kept: TrustFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(kept.repos.get(&repo_key(&old)), Some(&unknown));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn el_archivo_del_worktree_manda_y_sin_el_vale_el_del_repo() {
        let (repo, worktree) = (temp("repo"), temp("wt"));
        let project = Project { repo: repo.clone(), worktree: worktree.clone() };
        assert!(load(&project).unwrap_err().contains(CONFIG_FILE));
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), r#"{"kind": "terminal", "run": "a"}"#).unwrap();
        assert_eq!(load(&project).unwrap().kind, Kind::Terminal);
        std::fs::create_dir_all(worktree.join(".atic")).unwrap();
        std::fs::write(worktree.join(CONFIG_FILE), r#"{"kind": "web", "run": "a"}"#).unwrap();
        assert_eq!(load(&project).unwrap().kind, Kind::Web);
        let _ = std::fs::remove_dir_all(repo);
        let _ = std::fs::remove_dir_all(worktree);
    }
}
