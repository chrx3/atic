//! Las comprobaciones de un proyecto (`.atic/checks.json`): leerlas, aprobarlas y correrlas.
//!
//! Sin GPUI: todo aquí bloquea (git, disco, procesos) y va en un hilo aparte. Lo usan la
//! compuerta de los subagentes y la herramienta `atic_check` (`gate.rs`). Sirve para cualquier
//! proyecto: un check es un comando, y lo que se sabe de cada lenguaje es solo una
//! sugerencia para crear el archivo.
//!
//! Los comandos vienen del repo, que puede ser ajeno: **ninguno corre sin que la persona lo
//! haya aprobado** en la interfaz (`trust`), y lo aprobado se guarda entero y se compara por
//! igualdad: si cambia algo, se vuelve a pedir. Ni un agente ni una herramienta MCP la llaman.
//! Aprobar es dejar que esos comandos corran sobre el código que escriban los agentes, como
//! haría cualquier CI.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{worktree_env, worktrees};

/// El archivo de cada proyecto, en la raíz del repo.
pub const CHECKS_FILE: &str = ".atic/checks.json";
/// Lo que aprobó la persona, por repo, en los datos de Atic (nunca en el repo). Lo comparten
/// la instalada y la de desarrollo.
const TRUST_FILE: &str = "checks-trust.json";
const TRUST_LOCK_FILE: &str = "checks-trust.lock";
/// El turno de compilar entre los dos Atic.
const HEAVY_LOCK_FILE: &str = "checks-heavy.lock";
/// En el `env` de un check, la carpeta de caché del repo, compartida por sus worktrees.
const CACHE_VAR: &str = "${CACHE}";
/// Con menos libre que esto no parte un check pesado.
const MIN_FREE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// Lo mismo para compilar una app que mirar (`app_view`), que suele ser más liviano.
const APP_FREE_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const MAX_NAME: usize = 80;
const MAX_TEXT: usize = 500;
const MAX_LIST: usize = 30;
/// Tiempo máximo de un check que no dice otro (15 min) y el tope que puede pedir (2 h).
pub const DEFAULT_TIMEOUT_S: u64 = 900;
pub const MAX_TIMEOUT_S: u64 = 7200;
const MAX_CHECKS: usize = 30;
/// Cuánto de la salida de un check que falla va al agente, y lo más entre todos.
const TAIL_CHARS: usize = 4000;
const TAIL_TOTAL_CHARS: usize = 8000;
/// Una salida más grande que esto corta el check: es un bucle que llena el disco.
const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;
/// Cuántos logs se guardan.
const KEEP_LOGS: usize = 60;

// --- El archivo --------------------------------------------------------------------------

/// Las claves de arriba que no conocemos se ignoran (otras piezas de Atic pueden sumar las
/// suyas); las de cada check, no: un error de tipeo ahí cambiaría lo que corre.
#[derive(Deserialize)]
struct ChecksJson {
    #[serde(default)]
    checks: Vec<CheckJson>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckJson {
    name: String,
    run: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    timeout_s: Option<u64>,
    #[serde(default)]
    heavy: bool,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// Un check ya validado. El comando va sin shell: programa y argumentos. Es también lo que se
/// guarda al aprobarlo: se compara entero.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    /// El texto tal cual, para mostrarlo y aprobarlo.
    pub run: String,
    pub program: String,
    pub args: Vec<String>,
    /// La carpeta relativa a la raíz (vacía es la raíz).
    pub dir: String,
    pub timeout_s: u64,
    /// Compila o gasta mucha máquina: una sola a la vez en todo Atic.
    pub heavy: bool,
    /// Globs: solo corre si el cambio toca alguno (vacío: siempre).
    pub paths: Vec<String>,
    /// Variables propias del check; `${CACHE}` es la caché del repo.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl Check {
    /// Como se muestra para aprobarlo: todo lo que se compara, menos lo que vale por
    /// defecto. Los nombres son los del archivo.
    pub fn label(&self) -> String {
        let mut label = format!("{}: {}", self.name, self.run);
        if !self.dir.is_empty() {
            label.push_str(&format!(" · cwd {}", self.dir));
        }
        for (name, value) in &self.env {
            label.push_str(&format!(" · env {name}={value}"));
        }
        if !self.paths.is_empty() {
            label.push_str(&format!(" · paths {}", self.paths.join(", ")));
        }
        if self.timeout_s != DEFAULT_TIMEOUT_S {
            label.push_str(&format!(" · timeout_s {}", self.timeout_s));
        }
        if self.heavy {
            label.push_str(" · heavy");
        }
        label
    }
}

/// Un texto del repo que se va a mostrar para aprobar: corto y sin caracteres que escondan o
/// den vuelta lo que se lee.
fn plain(text: &str, max: usize) -> Result<(), String> {
    if text.chars().count() > max {
        return Err(format!("es demasiado largo (máximo {max} caracteres)"));
    }
    if text.chars().any(|c| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')) {
        return Err("trae caracteres invisibles o de control".to_string());
    }
    Ok(())
}

/// Valida el texto de un `.atic/checks.json`.
pub fn parse(text: &str) -> Result<Vec<Check>, String> {
    let file: ChecksJson = serde_json::from_str(text).map_err(|error| format!("«{CHECKS_FILE}» no vale: {error}"))?;
    if file.checks.len() > MAX_CHECKS {
        return Err(format!("«{CHECKS_FILE}» trae más de {MAX_CHECKS} checks"));
    }
    let mut checks: Vec<Check> = Vec::new();
    for (n, entry) in file.checks.into_iter().enumerate() {
        let name = entry.name.trim().to_string();
        let at = |problem: String| format!("«{CHECKS_FILE}» `checks[{n}]`: {problem}");
        if name.is_empty() {
            return Err(at("falta `name`".to_string()));
        }
        if checks.iter().any(|check| check.name == name) {
            return Err(at(format!("el nombre «{name}» está repetido")));
        }
        plain(&name, MAX_NAME).map_err(|error| at(format!("`name` {error}")))?;
        plain(entry.run.trim(), MAX_TEXT).map_err(|error| at(format!("`run` {error}")))?;
        plain(entry.cwd.trim(), MAX_TEXT).map_err(|error| at(format!("`cwd` {error}")))?;
        if entry.paths.len() > MAX_LIST || entry.env.len() > MAX_LIST {
            return Err(at(format!("`paths` y `env` admiten hasta {MAX_LIST} entradas")));
        }
        for (variable, value) in &entry.env {
            plain(variable, MAX_NAME).and_then(|()| plain(value, MAX_TEXT)).map_err(|error| at(format!("`env` {error}")))?;
            worktree_env::check_env_name(variable).and_then(|()| worktree_env::check_env_value(value)).map_err(|error| at(format!("`env`: {error}")))?;
        }
        let (program, args) = worktree_env::split_argv(&entry.run).map_err(|error| at(format!("`run` {error}")))?;
        let dir = relative(&entry.cwd).map_err(|error| at(format!("`cwd` {error}")))?;
        let mut paths = Vec::new();
        for pattern in &entry.paths {
            plain(pattern, MAX_TEXT).map_err(|error| at(format!("`paths` {error}")))?;
            let clean = relative(pattern).map_err(|error| at(format!("`paths` {error}")))?;
            if clean.is_empty() {
                return Err(at("`paths` trae una ruta vacía".to_string()));
            }
            // La barra final dice que es una carpeta: se conserva para el glob.
            paths.push(if pattern.trim().ends_with('/') { format!("{clean}/") } else { clean });
        }
        checks.push(Check {
            name,
            run: entry.run.trim().to_string(),
            program,
            args,
            dir,
            timeout_s: entry.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S).clamp(1, MAX_TIMEOUT_S),
            heavy: entry.heavy,
            paths,
            env: entry.env,
        });
    }
    Ok(checks)
}

/// Una ruta relativa que no sale de su base, con `/` y sin `.` (vacía si es la raíz).
fn relative(text: &str) -> Result<String, String> {
    let text = text.trim().replace('\\', "/");
    if text.starts_with('/') || text.get(1..2) == Some(":") {
        return Err(format!("trae una ruta absoluta («{text}»): usa rutas relativas"));
    }
    let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    if parts.contains(&"..") {
        return Err(format!("trae «..» («{text}»): no puede salir del repo"));
    }
    Ok(parts.join("/"))
}

// --- De dónde sale la lista --------------------------------------------------------------

/// Con qué se comprueba una carpeta.
pub struct Source<'a> {
    /// Donde corre (la raíz del worktree o del checkout).
    pub root: &'a Path,
    /// El commit del que partió un subagente: su lista es la de ahí, no la de su rama.
    pub base: Option<&'a str>,
    /// El checkout de la persona, por si la lista todavía no está commiteada.
    pub checkout: &'a Path,
}

/// La lista que vale para `source`; `None` si el proyecto no declara ninguna. Con `base`, la
/// de ese commit (lo que el subagente haga con el archivo no cuenta) y, si ahí no está, la del
/// checkout de la persona.
pub fn definition(source: &Source) -> Result<Option<Vec<Check>>, String> {
    if let Some(base) = source.base {
        let spec = format!("{base}:{CHECKS_FILE}");
        // `--no-replace-objects`: un `git replace` del subagente no cambia lo que se lee.
        if let Ok(bytes) = worktrees::salida(source.root, &["--no-replace-objects", "cat-file", "blob", &spec]) {
            return parse(&String::from_utf8_lossy(&bytes)).map(Some);
        }
        if worktrees::salida(source.root, &["--no-replace-objects", "cat-file", "-e", base]).is_err() {
            return Err(format!("no encuentro el commit base {base}"));
        }
    }
    let path = source.checkout.join(CHECKS_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|error| format!("no pude leer «{}»: {error}", path.display()))?;
    parse(&text).map(Some)
}

/// Lo que cambió respecto de `base`: lo commiteado, lo que no y lo nuevo. Con `/`.
pub fn changed_files(root: &Path, base: &str) -> Result<Vec<String>, String> {
    let mut files: Vec<String> = Vec::new();
    let runs: [&[&str]; 3] = [
        &["diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--"],
        &["diff", "--name-only", "--no-renames", "-z", base, "--"],
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ];
    for args in runs {
        let bytes = worktrees::salida(root, args).map_err(|error| error.to_string())?;
        for name in String::from_utf8_lossy(&bytes).split('\0').filter(|name| !name.is_empty()) {
            if !files.iter().any(|known| known == name) {
                files.push(name.to_string());
            }
        }
    }
    Ok(files)
}

/// La raíz del checkout que contiene `dir`, si es un repo git.
pub fn toplevel(dir: &Path) -> Option<PathBuf> {
    let bytes = worktrees::salida(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Con qué nombre se guarda la aprobación: la carpeta `.git` común del repo (la misma para el
/// checkout y todos sus worktrees) o, fuera de git, la carpeta.
pub fn repo_key(dir: &Path) -> String {
    let real = |path: &Path| worktrees::canonical(path).unwrap_or_else(|_| path.to_path_buf());
    let common = worktrees::salida(dir, &["rev-parse", "--git-common-dir"]).ok().and_then(|bytes| {
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        (!text.is_empty()).then(|| dir.join(text))
    });
    real(common.as_deref().unwrap_or(dir)).display().to_string()
}

// --- Rutas y globs -----------------------------------------------------------------------

/// Un tramo de ruta contra un patrón con `*` y `?`.
fn segment_matches(pattern: &str, name: &str) -> bool {
    let (pattern, name): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut p, mut n, mut star, mut mark) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) && pattern[p] != '*' {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(at) = star {
            p = at + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => path.split_first().is_some_and(|(name, more)| segment_matches(first, name) && segments_match(rest, more)),
    }
}

/// ¿`path` (relativa a la raíz) calza con el patrón? `**` son carpetas cualesquiera; un patrón
/// sin `/` vale a cualquier profundidad, y una carpeta (`src` o `src/`) vale por todo lo de
/// adentro.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let folder = pattern.trim_end_matches('/');
    let wild = folder.contains(['*', '?']);
    if !wild && (path == folder && !pattern.ends_with('/') || path.starts_with(&format!("{folder}/"))) {
        return true;
    }
    if pattern.ends_with('/') && !wild {
        return false;
    }
    let mut parts: Vec<&str> = folder.split('/').collect();
    if !folder.contains('/') {
        parts.insert(0, "**");
    }
    if pattern.ends_with('/') {
        parts.push("**");
    }
    segments_match(&parts, &path.split('/').collect::<Vec<_>>())
}

/// ¿Corre este check con estos cambios? Sin `paths`, o sin saber qué cambió, sí.
pub fn applies(check: &Check, changed: Option<&[String]>) -> bool {
    match changed {
        Some(files) if !check.paths.is_empty() => files.iter().any(|file| check.paths.iter().any(|pattern| glob_matches(pattern, file))),
        _ => true,
    }
}

/// Los que hay que correr. `only` elige por nombre (y corre aunque `paths` no calce).
pub fn select<'a>(checks: &'a [Check], only: &[String], changed: Option<&[String]>) -> Result<Vec<&'a Check>, String> {
    if only.is_empty() {
        return Ok(checks.iter().filter(|check| applies(check, changed)).collect());
    }
    if let Some(unknown) = only.iter().find(|name| !checks.iter().any(|check| check.name == **name)) {
        let names: Vec<&str> = checks.iter().map(|check| check.name.as_str()).collect();
        return Err(format!("no hay un check «{unknown}»; están: {}", names.join(", ")));
    }
    Ok(checks.iter().filter(|check| only.contains(&check.name)).collect())
}

// --- Aprobación --------------------------------------------------------------------------

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    repos: BTreeMap<String, Vec<Check>>,
}

fn data_dir() -> Option<PathBuf> {
    crate::paths::atic_data_dir()
}

/// Lo aprobado en `dir`, o nada si el archivo falta o no se entiende (ahí no se escribe).
fn trusted_in(dir: &Path, repo: &str, checks: &[Check]) -> bool {
    std::fs::read(dir.join(TRUST_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<TrustFile>(&bytes).ok())
        .is_some_and(|file| file.repos.get(repo).is_some_and(|known| known == checks))
}

/// Suma una aprobación con un candado entre procesos y de una vez. Un archivo dañado se aparta
/// antes de partir de cero; si no se puede leer o apartar, no se escribe encima.
fn trust_in(dir: &Path, approval: &Approval) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join(TRUST_LOCK_FILE))?;
    lock.lock()?;
    let path = dir.join(TRUST_FILE);
    let mut file = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<TrustFile>(&bytes) {
            Ok(file) => file,
            Err(error) => {
                let copy = atic_core::keep_broken(&path).ok_or_else(|| std::io::Error::other(format!("está dañado y no se pudo copiar: {error}")))?;
                tracing::warn!(%error, copia = %copy.display(), "atic code: las aprobaciones de checks estaban dañadas");
                TrustFile::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => TrustFile::default(),
        Err(error) => return Err(error),
    };
    file.repos.insert(approval.repo.clone(), approval.checks.clone());
    // El candado se suelta al cerrar su archivo, después de escribir.
    atic_core::write_atomic_str(&path, &serde_json::to_string_pretty(&file)?)
}

pub fn is_trusted(repo: &str, checks: &[Check]) -> bool {
    data_dir().is_some_and(|dir| trusted_in(&dir, repo, checks))
}

/// Guarda que la persona aprobó esta lista para este repo. Solo lo llama la interfaz. Es
/// disco: fuera del hilo de la interfaz.
pub fn trust(approval: &Approval) {
    let saved = data_dir().ok_or_else(|| std::io::Error::other("sin carpeta de datos")).and_then(|dir| trust_in(&dir, approval));
    match saved {
        Ok(()) => pending().retain(|asked| asked != approval),
        Err(error) => tracing::warn!(%error, "atic code: no se pudo guardar la aprobación de los checks"),
    }
}

/// Una lista que espera la aprobación de la persona: lo que se le muestra y se aprueba.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub repo: String,
    pub checks: Vec<Check>,
}

impl Approval {
    /// Lo que se muestra, sacado de lo mismo que se aprueba.
    pub fn commands(&self) -> Vec<String> {
        self.checks.iter().map(Check::label).collect()
    }
}

/// Las que alguien pidió correr y no se pudo, para aprobarlas desde Ajustes.
static PENDING: Mutex<Vec<Approval>> = Mutex::new(Vec::new());

pub fn pending() -> std::sync::MutexGuard<'static, Vec<Approval>> {
    PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn ask(approval: &Approval) {
    let mut asked = pending();
    asked.retain(|known| known.repo != approval.repo);
    asked.push(approval.clone());
}

/// La caché de un repo (`${CACHE}`): la misma para su checkout y todos sus worktrees.
pub fn cache_dir(repo: &str) -> Option<PathBuf> {
    let path = Path::new(repo);
    let folder = if path.file_name().is_some_and(|name| name == ".git") { path.parent().unwrap_or(path) } else { path };
    let name: String = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
    Some(data_dir()?.join("checks").join("cache").join(format!("{name}-{:016x}", worktree_env::fnv1a64(repo.as_bytes()))))
}

// --- El resultado ------------------------------------------------------------------------

/// Por qué no se comprobó.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "why", content = "detail", rename_all = "snake_case")]
pub enum Why {
    /// La persona todavía no aprueba estos comandos.
    NotApproved,
    /// El proyecto no declara checks.
    NoChecks,
    /// Ningún check aplica a lo que cambió.
    NoneApplies,
    /// El archivo no vale, o git o el disco fallaron.
    Error(String),
    /// Queda muy poco disco para compilar (lo libre, en GB).
    LowDisk(String),
    /// La compuerta está apagada en Ajustes.
    GateOff,
    TurnFailed,
    TurnStopped,
    /// Se cerró la conversación.
    Closed,
    /// La persona detuvo las comprobaciones.
    Stopped,
    /// Quien delegó cortó al subagente.
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Failed,
    Unchecked(Why),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub status: Status,
    pub secs: u64,
    #[serde(default)]
    pub code: Option<i32>,
}

/// Lo que salió de comprobar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    #[serde(flatten)]
    pub verdict: Verdict,
    #[serde(default)]
    pub results: Vec<CheckResult>,
    /// La salida completa.
    #[serde(default)]
    pub log: Option<PathBuf>,
    /// El cambio toca `.atic/checks.json`: se corrió la lista de la base.
    #[serde(default)]
    pub definition_changed: bool,
    /// Los checks tocaron archivos del worktree y se dejaron como estaban.
    #[serde(default)]
    pub restored: usize,
    /// Qué hay que aprobar (`Why::NotApproved`).
    #[serde(default)]
    pub approval: Option<Approval>,
    /// Lo que Atic sugiere declarar (`Why::NoChecks`).
    #[serde(default)]
    pub suggestion: Vec<String>,
    /// El final de la salida de lo que falló, para el agente. No se guarda: está en el log.
    #[serde(skip)]
    pub tail: String,
    /// Algo más que contar (el turno de arreglo falló).
    #[serde(default)]
    pub note: String,
}

impl Report {
    /// Suma algo más que contar.
    pub fn add_note(&mut self, text: &str) {
        if !text.is_empty() {
            if !self.note.is_empty() {
                self.note.push_str(". ");
            }
            self.note.push_str(text);
        }
    }

    pub fn unchecked(why: Why) -> Self {
        Self {
            verdict: Verdict::Unchecked(why),
            results: Vec::new(),
            log: None,
            definition_changed: false,
            restored: 0,
            approval: None,
            suggestion: Vec::new(),
            tail: String::new(),
            note: String::new(),
        }
    }
}

// --- La cola de lo pesado ----------------------------------------------------------------

/// Una sola compilación pesada a la vez en todo Atic, por orden de llegada.
pub(crate) struct Queue {
    state: Mutex<QueueState>,
    turn: Condvar,
}

struct QueueState {
    next: u64,
    waiting: VecDeque<u64>,
    busy: bool,
}

/// El turno: se suelta al soltarlo.
pub(crate) struct Permit<'a>(&'a Queue);

static HEAVY: Queue = Queue::new();

/// El turno de compilar en todo Atic: el de este proceso y, con un candado de archivo que el
/// sistema suelta si el proceso muere, el de la otra copia de Atic. Se suelta al soltarlo.
pub(crate) struct HeavyPermit {
    _file: Option<std::fs::File>,
    _turn: Permit<'static>,
}

/// Espera el turno de compilar; `None` si se canceló esperando. `waiting` avisa una vez que
/// hay que esperar. Lo usa quien compile algo pesado (bloquea: fuera del hilo de la interfaz).
pub(crate) fn acquire_heavy(cancel: &Cancel, waiting: impl FnOnce()) -> Option<HeavyPermit> {
    let mut waiting = Some(waiting);
    let turn = HEAVY.acquire(cancel, || {
        if let Some(waiting) = waiting.take() {
            waiting();
        }
    })?;
    let file = lock_file(data_dir().map(|dir| dir.join(HEAVY_LOCK_FILE)).as_deref(), cancel, || {
        if let Some(waiting) = waiting.take() {
            waiting();
        }
    })?;
    Some(HeavyPermit { _file: file, _turn: turn })
}

/// El candado de archivo. `None` si se canceló esperando; `Some(None)` si no hay cómo tomarlo
/// (entonces vale solo la cola de este proceso).
fn lock_file(path: Option<&Path>, cancel: &Cancel, mut waiting: impl FnMut()) -> Option<Option<std::fs::File>> {
    let Some(path) = path else {
        return Some(None);
    };
    let opened = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path));
    let file = match opened {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(%error, "atic code: sin candado para la cola de compilaciones");
            return Some(None);
        }
    };
    loop {
        match file.try_lock() {
            Ok(()) => return Some(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => {
                tracing::warn!(%error, "atic code: sin candado para la cola de compilaciones");
                return Some(None);
            }
        }
        if cancel.cancelled() {
            return None;
        }
        waiting();
        std::thread::sleep(Duration::from_millis(200));
    }
}

impl Queue {
    pub(crate) const fn new() -> Self {
        Self { state: Mutex::new(QueueState { next: 0, waiting: VecDeque::new(), busy: false }), turn: Condvar::new() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Espera su turno; `None` si se canceló esperando. `waiting` avisa que hay que esperar.
    pub(crate) fn acquire(&self, cancel: &Cancel, waiting: impl FnOnce()) -> Option<Permit<'_>> {
        let mut state = self.state();
        let ticket = state.next;
        state.next += 1;
        state.waiting.push_back(ticket);
        let mut waiting = Some(waiting);
        loop {
            if cancel.cancelled() {
                state.waiting.retain(|other| *other != ticket);
                self.turn.notify_all();
                return None;
            }
            if !state.busy && state.waiting.front() == Some(&ticket) {
                state.waiting.pop_front();
                state.busy = true;
                return Some(Permit(self));
            }
            if let Some(waiting) = waiting.take() {
                waiting();
            }
            state = self.turn.wait_timeout(state, Duration::from_millis(100)).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.state().busy = false;
        self.0.turn.notify_all();
    }
}

/// Para cortar una comprobación desde otro hilo.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

// --- Los procesos ------------------------------------------------------------------------

/// El árbol de un check: en Unix, su grupo de procesos; en Windows, un Job Object. Matar solo
/// al hijo directo dejaba vivo al que de verdad trabaja (el de `npm`, `cargo`, `gradlew`…).
#[cfg(unix)]
mod tree {
    use std::process::{Child, Command};
    use std::sync::Mutex;

    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    const SIGTERM: i32 = 15;
    const SIGKILL: i32 = 9;

    /// Los grupos que corren ahora, para matarlos si Atic se cierra.
    static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

    fn running() -> std::sync::MutexGuard<'static, Vec<i32>> {
        RUNNING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn signal(group: i32, signal: i32) {
        if group > 1 {
            // SAFETY: `kill` con un pid negativo manda la señal al grupo; no toca memoria.
            unsafe { kill(-group, signal) };
        }
    }

    pub fn prepare(command: &mut Command) {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    pub struct Tree(i32);

    impl Tree {
        pub fn new(child: &Child) -> Self {
            let group = child.id() as i32;
            running().push(group);
            Self(group)
        }

        pub fn ask_to_stop(&self) {
            signal(self.0, SIGTERM);
        }

        pub fn kill(&self) {
            signal(self.0, SIGKILL);
        }
    }

    impl Drop for Tree {
        /// También lo que dejó corriendo un check que terminó bien (un servidor de pruebas).
        fn drop(&mut self) {
            self.kill();
            running().retain(|group| *group != self.0);
        }
    }

    pub fn kill_all() {
        for group in running().iter() {
            signal(*group, SIGKILL);
        }
    }
}

#[cfg(windows)]
mod tree {
    use std::process::{Child, Command};

    pub fn prepare(command: &mut Command) {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    /// El mismo Job Object de los agentes: también muere el árbol si Atic se cae.
    pub struct Tree(Option<super::super::acp::Tree>);

    impl Tree {
        pub fn new(child: &Child) -> Self {
            Self(super::super::acp::Tree::new(child))
        }

        pub fn ask_to_stop(&self) {
            self.kill();
        }

        pub fn kill(&self) {
            if let Some(job) = &self.0 {
                job.kill();
            }
        }
    }

    pub fn kill_all() {}
}

/// Atic se cierra: que no quede ningún check corriendo suelto.
pub fn kill_all() {
    tree::kill_all();
}

/// Corta el árbol entero: primero pide que termine y, si sigue, lo mata.
fn stop(tree: &tree::Tree, child: &mut Child) {
    tree.ask_to_stop();
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_secs(2) && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    tree.kill();
    let _ = child.kill();
    let _ = child.wait();
}

/// El programa a lanzar. Con carpeta (`./scripts/x`), relativo a la del check; en Windows,
/// además, busca `npm.cmd`, `gradlew.bat`…, que `Command` no encuentra solo.
fn resolve_program(program: &str, cwd: &Path) -> PathBuf {
    let with_folder = program.contains('/') || program.contains('\\');
    let path = if with_folder { cwd.join(program) } else { PathBuf::from(program) };
    #[cfg(windows)]
    if path.extension().is_none() {
        let folders: Vec<PathBuf> = match with_folder {
            true => vec![PathBuf::new()],
            false => std::env::var_os("PATH").map(|value| std::env::split_paths(&value).collect()).unwrap_or_default(),
        };
        for folder in folders {
            for extension in ["exe", "cmd", "bat"] {
                let found = folder.join(&path).with_extension(extension);
                if found.is_file() {
                    return found;
                }
            }
        }
    }
    path
}

/// El texto sin colores de terminal.
fn strip_ansi(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            clean.push(c);
            continue;
        }
        if chars.next_if_eq(&'[').is_some() {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    clean
}

/// El final de lo que el log ganó desde `from`.
fn tail_of(log: &Path, from: u64, max_chars: usize) -> String {
    let Ok(mut file) = std::fs::File::open(log) else {
        return String::new();
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let start = from.max(length.saturating_sub(max_chars as u64 * 4));
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = strip_ansi(String::from_utf8_lossy(&bytes).trim());
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max_chars)).collect()
}

fn log_length(log: &Path) -> u64 {
    std::fs::metadata(log).map(|meta| meta.len()).unwrap_or(0)
}

fn note(log: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{line}");
    }
}

/// Lo que se avisa mientras corre.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Espera su turno de compilar.
    Queued(String),
    Running(String),
}

/// Corre un check y deja su salida al final del log.
fn run_one(check: &Check, root: &Path, env: &[(String, String)], cache: Option<&Path>, log: &Path, cancel: &Cancel) -> (Status, Option<i32>) {
    note(log, &format!("\n== {}: {} ==", check.name, check.run));
    let cwd = match check.dir.as_str() {
        "" => root.to_path_buf(),
        dir => root.join(dir),
    };
    if !cwd.is_dir() {
        note(log, &format!("la carpeta «{}» no existe", check.dir));
        return (Status::Failed, None);
    }
    let output = || std::fs::OpenOptions::new().create(true).append(true).open(log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let mut command = Command::new(resolve_program(&check.program, &cwd));
    command.args(&check.args).current_dir(&cwd).stdin(Stdio::null()).stdout(output()).stderr(output());
    // Sin modo de vigilancia ni preguntas, y sin colores; lo del proyecto manda.
    command.env("CI", "1").env("NO_COLOR", "1").env("CARGO_TERM_COLOR", "never");
    command.envs(env.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    for (name, value) in &check.env {
        let value = match cache {
            Some(cache) if value.contains(CACHE_VAR) => value.replace(CACHE_VAR, &cache.display().to_string()),
            _ => value.clone(),
        };
        command.env(name, value);
    }
    // Lo de la conversación (`ATIC_SESSION`, el token y `ATIC_HUB_JSON` del hub…) no llega a
    // los checks, venga de donde venga.
    let session = std::env::vars_os().map(|(name, _)| name).chain(env.iter().map(|(name, _)| name.into()));
    for name in session.filter(|name| name.to_string_lossy().starts_with("ATIC_")) {
        command.env_remove(name);
    }
    tree::prepare(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            note(log, &format!("no pude lanzar «{}»: {error}", check.program));
            return (Status::Failed, None);
        }
    };
    let tree = tree::Tree::new(&child);
    let started = Instant::now();
    let limit = Duration::from_secs(check.timeout_s);
    let before = log_length(log);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let result = if status.success() { Status::Passed } else { Status::Failed };
                return (result, status.code());
            }
            Ok(None) => {}
            Err(error) => {
                stop(&tree, &mut child);
                note(log, &format!("error al esperar el proceso: {error}"));
                return (Status::Failed, None);
            }
        }
        if cancel.cancelled() {
            stop(&tree, &mut child);
            note(log, "cancelado");
            return (Status::Cancelled, None);
        }
        if started.elapsed() >= limit {
            stop(&tree, &mut child);
            note(log, &format!("se pasó del tiempo (más de {} s)", check.timeout_s));
            return (Status::TimedOut, None);
        }
        if log_length(log).saturating_sub(before) > MAX_LOG_BYTES {
            stop(&tree, &mut child);
            note(log, "salida demasiado grande: lo corté");
            return (Status::Failed, None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Dónde y con qué corren los checks.
pub struct Place<'a> {
    pub root: &'a Path,
    /// El entorno de su worktree.
    pub env: &'a [(String, String)],
    /// La caché del repo (`${CACHE}`).
    pub cache: Option<&'a Path>,
    pub log: &'a Path,
    /// Lo libre que pide un check pesado.
    pub min_free: u64,
}

/// Cómo salió la tanda.
#[derive(Default)]
pub struct Run {
    pub results: Vec<CheckResult>,
    /// El final de la salida de lo que falló.
    pub tail: String,
    /// Lo libre que había cuando no alcanzó para un check pesado (los que faltan no corren).
    pub low_disk: Option<u64>,
}

/// Lo libre en el disco más justo de los que se van a escribir, si es menos que `min`.
fn short_of_disk(folders: &[Option<&Path>], min: u64) -> Option<u64> {
    let free = folders
        .iter()
        .flatten()
        .filter_map(|folder| folder.ancestors().find(|folder| folder.is_dir()).and_then(crate::system::disk_space))
        // Lo que se puede escribir ya: lo purgable macOS no siempre lo suelta a tiempo.
        .map(|room| room.available)
        .min()?;
    (free < min).then_some(free)
}

/// Lo libre (en GB, para mostrarlo) si no alcanza para compilar en `folder` una app que mirar.
pub(crate) fn short_for_app(folder: &Path) -> Option<String> {
    short_of_disk(&[Some(folder)], APP_FREE_BYTES).map(gigabytes)
}

/// ¿Está tomado el turno de compilar de este proceso?
#[cfg(test)]
pub(crate) fn heavy_busy() -> bool {
    HEAVY.state().busy
}

/// Corre en serie, todos aunque alguno falle (así el agente ve todo de una vez). Los pesados
/// esperan su turno y no parten sin disco; ahí se corta la tanda, porque lo que sigue puede
/// depender de lo que no se compiló.
pub fn run(checks: &[&Check], place: &Place, cancel: &Cancel, progress: &dyn Fn(Progress)) -> Run {
    let mut run = Run::default();
    let log = place.log;
    for check in checks {
        if cancel.cancelled() {
            break;
        }
        let _permit = match check.heavy {
            true => match acquire_heavy(cancel, || progress(Progress::Queued(check.name.clone()))) {
                Some(permit) => Some(permit),
                None => break,
            },
            false => None,
        };
        if check.heavy {
            if let Some(free) = short_of_disk(&[Some(place.root), place.cache], place.min_free) {
                note(log, &format!("\n== {}: no corre, queda poco disco ==", check.name));
                run.low_disk = Some(free);
                break;
            }
        }
        if check.env.values().any(|value| value.contains(CACHE_VAR)) {
            if let Some(cache) = place.cache {
                let _ = std::fs::create_dir_all(cache);
            }
        }
        progress(Progress::Running(check.name.clone()));
        let from = log_length(log);
        let started = Instant::now();
        let (status, code) = run_one(check, place.root, place.env, place.cache, log, cancel);
        run.results.push(CheckResult { name: check.name.clone(), status, secs: started.elapsed().as_secs(), code });
        let room = TAIL_TOTAL_CHARS.saturating_sub(run.tail.chars().count()).min(TAIL_CHARS);
        if matches!(status, Status::Failed | Status::TimedOut) && room > 0 {
            run.tail.push_str(&format!("--- {} ---\n{}\n", check.name, tail_of(log, from, room)));
        }
    }
    run
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// Un log nuevo para `key`; de paso borra los más viejos.
fn new_log(key: &str) -> Option<PathBuf> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = data_dir()?.join("checks");
    std::fs::create_dir_all(&dir).ok()?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&dir).ok()?.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|e| e == "log")).collect();
    old.sort();
    for path in old.iter().take(old.len().saturating_sub(KEEP_LOGS)) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir_all(path.with_extension("restos"));
    }
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let key: String = key.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    Some(dir.join(format!("{millis:013}-{}-{key}.log", SEQ.fetch_add(1, Ordering::Relaxed))))
}

// --- Lo que dejan los checks en el worktree ----------------------------------------------

/// Las rutas con cambios sin commitear o nuevas (no las ignoradas), con `??` si son nuevas.
fn dirty(root: &Path) -> Result<Vec<(String, String)>, String> {
    let args = ["-c", "status.renames=false", "status", "--porcelain=v1", "-z", "--untracked-files=all"];
    let bytes = worktrees::salida(root, &args).map_err(|error| error.to_string())?;
    Ok(String::from_utf8_lossy(&bytes)
        .split('\0')
        .filter_map(|entry| Some((entry.get(..2)?.to_string(), entry.get(3..)?.to_string())))
        .collect())
}

/// Deja como estaba lo que los checks ensuciaron (un snapshot, un lockfile, una carpeta de
/// cobertura): si no, el commit del turno siguiente se lo llevaba a la rama. Solo lo que antes
/// estaba limpio, y nada se pierde: el diff queda en el log y lo nuevo, junto a él.
fn restore(root: &Path, before: &HashSet<String>, log: &Path) -> usize {
    let Ok(after) = dirty(root) else {
        return 0;
    };
    let mut restored = 0;
    let keep = log.with_extension("restos");
    for (status, path) in after.into_iter().filter(|(_, path)| !before.contains(path)) {
        let done = if status == "??" {
            let target = keep.join(&path);
            target.parent().is_some_and(|parent| std::fs::create_dir_all(parent).is_ok()) && {
                let source = root.join(&path);
                std::fs::rename(&source, &target).is_ok() || std::fs::copy(&source, &target).is_ok() && std::fs::remove_file(&source).is_ok()
            }
        } else {
            if let Ok(diff) = worktrees::salida(root, &["diff", "--binary", "HEAD", "--", &path]) {
                note(log, &String::from_utf8_lossy(&diff));
            }
            worktrees::salida(root, &["restore", "--source=HEAD", "--staged", "--worktree", "--", &path]).is_ok()
        };
        if done {
            note(log, &format!("los checks tocaron «{path}»: lo dejé como estaba"));
            restored += 1;
        }
    }
    restored
}

// --- Comprobar ---------------------------------------------------------------------------

/// Qué comprobar.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// La carpeta del subagente o de la conversación.
    pub dir: PathBuf,
    /// El checkout de la persona (vacío: la raíz de `dir`).
    pub checkout: Option<PathBuf>,
    /// El commit base de un subagente aislado.
    pub base: Option<String>,
    /// El entorno de su worktree.
    pub env: Vec<(String, String)>,
    /// Solo estos checks, por nombre.
    pub only: Vec<String>,
    /// Devolver a como estaba lo que los checks ensucien: solo en un worktree de Atic.
    pub restore: bool,
    /// Para el nombre del log.
    pub key: String,
}

/// Lee la lista, revisa que esté aprobada y la corre.
pub fn evaluate(request: &Request, cancel: &Cancel, progress: &dyn Fn(Progress)) -> Report {
    if !request.dir.is_dir() {
        return Report::unchecked(Why::Error("su carpeta ya no existe".to_string()));
    }
    let root = toplevel(&request.dir).unwrap_or_else(|| request.dir.clone());
    let checkout = request.checkout.clone().unwrap_or_else(|| root.clone());
    let base = request.base.as_deref();
    let changed = match base {
        Some(base) => match changed_files(&root, base) {
            Ok(files) => Some(files),
            Err(error) => return Report::unchecked(Why::Error(error)),
        },
        None => None,
    };
    let definition_changed = changed.as_ref().is_some_and(|files| files.iter().any(|file| file.eq_ignore_ascii_case(CHECKS_FILE)));
    let checks = match definition(&Source { root: &root, base, checkout: &checkout }) {
        Ok(Some(checks)) if !checks.is_empty() => checks,
        Ok(_) => {
            let mut report = Report::unchecked(Why::NoChecks);
            report.suggestion = suggest(&checkout).into_iter().map(|check| check.run).collect();
            report.definition_changed = definition_changed;
            return report;
        }
        Err(error) => {
            let mut report = Report::unchecked(Why::Error(error));
            report.definition_changed = definition_changed;
            return report;
        }
    };
    let repo = repo_key(&root);
    if !is_trusted(&repo, &checks) {
        let approval = Approval { repo, checks };
        ask(&approval);
        let mut report = Report::unchecked(Why::NotApproved);
        report.approval = Some(approval);
        report.definition_changed = definition_changed;
        return report;
    }
    let selected = match select(&checks, &request.only, changed.as_deref()) {
        Ok(selected) => selected,
        Err(error) => return Report::unchecked(Why::Error(error)),
    };
    if selected.is_empty() {
        let mut report = Report::unchecked(Why::NoneApplies);
        report.definition_changed = definition_changed;
        return report;
    }
    let Some(log) = new_log(&request.key) else {
        return Report::unchecked(Why::Error("no pude crear el log".to_string()));
    };
    let before = match request.restore.then(|| dirty(&root)) {
        Some(Ok(entries)) => Some(entries.into_iter().map(|(_, path)| path).collect::<HashSet<_>>()),
        _ => None,
    };
    let cache = cache_dir(&repo);
    let place = Place { root: &root, env: &request.env, cache: cache.as_deref(), log: &log, min_free: MIN_FREE_BYTES };
    let Run { results, tail, low_disk } = run(&selected, &place, cancel, progress);
    let restored = before.map_or(0, |before| restore(&root, &before, &log));
    let verdict = if cancel.cancelled() {
        Verdict::Unchecked(Why::Stopped)
    } else if results.iter().any(|result| result.status != Status::Passed) {
        Verdict::Failed
    } else if let Some(free) = low_disk {
        Verdict::Unchecked(Why::LowDisk(gigabytes(free)))
    } else {
        Verdict::Passed
    };
    let mut report = Report { verdict, results, log: Some(log), definition_changed, restored, tail, ..Report::unchecked(Why::Stopped) };
    if let (Verdict::Failed, Some(free)) = (&report.verdict, low_disk) {
        report.add_note(&format!("Lo que faltaba no corrió: quedan {} GB libres", gigabytes(free)));
    }
    report
}

// --- La sugerencia -----------------------------------------------------------------------

/// Un check que Atic propone al ver el proyecto. Solo sirve para escribir el archivo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Suggested {
    pub name: String,
    pub run: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub heavy: bool,
}

pub fn suggest(root: &Path) -> Vec<Suggested> {
    let mut found: Vec<Suggested> = Vec::new();
    let mut add = |name: &str, run: String, heavy: bool| found.push(Suggested { name: name.to_string(), run, heavy });
    let has = |name: &str| root.join(name).is_file();
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap_or_default();
    if let Ok(package) = serde_json::from_str::<serde_json::Value>(&read("package.json")) {
        let manager = if has("pnpm-lock.yaml") {
            "pnpm"
        } else if has("yarn.lock") {
            "yarn"
        } else if has("bun.lock") || has("bun.lockb") {
            "bun"
        } else {
            "npm"
        };
        for script in ["lint", "typecheck", "type-check", "test", "build"] {
            let Some(body) = package.pointer(&format!("/scripts/{script}")).and_then(serde_json::Value::as_str) else {
                continue;
            };
            // El `test` que trae `npm init` no prueba nada.
            if !body.contains("no test specified") {
                add(script, format!("{manager} run {script}"), script == "build");
            }
        }
    }
    if has("Cargo.toml") {
        add("cargo-test", "cargo test".to_string(), true);
    }
    if has("go.mod") {
        add("go-test", "go test ./...".to_string(), true);
    }
    if has("pytest.ini") || has("conftest.py") || ["pyproject.toml", "tox.ini", "setup.cfg"].iter().any(|name| read(name).contains("pytest")) {
        add("pytest", "pytest".to_string(), false);
    }
    if has("gradlew") {
        add("gradle-test", "./gradlew test".to_string(), true);
    }
    if has("Package.swift") {
        add("swift-test", "swift test".to_string(), true);
    }
    let dotnet = std::fs::read_dir(root)
        .is_ok_and(|entries| entries.flatten().any(|entry| entry.path().extension().is_some_and(|e| e == "sln" || e == "csproj")));
    if dotnet {
        add("dotnet-test", "dotnet test".to_string(), true);
    }
    if found.is_empty() && read("Makefile").lines().any(|line| line.starts_with("test:")) {
        found.push(Suggested { name: "make-test".to_string(), run: "make test".to_string(), heavy: false });
    }
    found
}

/// Escribe el archivo con lo sugerido, sin pisar uno que ya esté.
pub fn write_suggestion(root: &Path) -> Result<PathBuf, String> {
    let checks = suggest(root);
    if checks.is_empty() {
        return Err("no reconozco cómo se prueba este proyecto".to_string());
    }
    let path = root.join(CHECKS_FILE);
    let text = serde_json::to_string_pretty(&serde_json::json!({ "checks": checks })).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|error| format!("«{}»: {error}", path.display()))?;
    writeln!(file, "{text}").map_err(|error| error.to_string())?;
    Ok(path)
}

#[cfg(test)]
#[path = "checks_tests.rs"]
mod tests;
