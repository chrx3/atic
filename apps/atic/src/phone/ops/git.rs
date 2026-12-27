//! Los cambios del proyecto de un agente: diferencias, preparar, descartar, commit y push (`git.*`).
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.
//!
//! El celular nunca manda una carpeta: el repo se elige por un id que sale de las carpetas del
//! agente, y una ruta solo vale si git la lista como cambiada en ese momento. Así `..`, las
//! rutas absolutas y los patrones (`*`) no llegan a ninguna parte. Todo bloquea: corre en
//! `spawn_blocking`.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use atic_core::MutexExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::super::chat_paths::{self, Env};
use super::{parse, Needs, OpError, OpResult, OpSpec};
use crate::code::commit_guard;
use crate::code::git::{self, Section};
use crate::code::git_actions::scrub;

/// Lo que atiende este módulo. Una operación entra aquí recién cuando funciona: con estar
/// en la lista ya se anuncia al celular.
pub const OPS: &[OpSpec] = &[
    ("git.status", Needs::Nothing),
    ("git.diff", Needs::Nothing),
    ("git.stage", Needs::Prompt),
    ("git.unstage", Needs::Prompt),
    ("git.discard", Needs::Prompt),
    ("git.commit", Needs::Prompt),
    ("git.push", Needs::Prompt),
    ("git.pull", Needs::Prompt),
    ("git.log", Needs::Nothing),
];

/// Lo que solo lee o toca el índice.
const QUICK: Duration = Duration::from_secs(60);
/// Commit (con sus hooks), push y pull. Sin terminal nadie contesta una pregunta: se corta.
const SLOW: Duration = Duration::from_secs(150);
/// Un pedazo de diferencia, en bytes: cabe en la respuesta aun escapado como JSON.
const PAGE: usize = 200_000;
const PAGE_MAX: usize = 400_000;
/// Cuántos archivos van en un estado; con más, se dice (`truncated` y `total`).
const MAX_FILES: usize = 8000;
const LOG_DEFAULT: usize = 30;
const LOG_MAX: usize = 500;

pub async fn run(device: &str, op: &str, input: Value) -> OpResult {
    let agent = input.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
    if agent.is_empty() {
        return Err(OpError::bad_request());
    }
    let (device, op) = (device.to_string(), op.to_string());
    tokio::task::spawn_blocking(move || handle(&Env::current(), &device, &op, input, &folders_of(&agent)))
        .await
        .unwrap_or_else(|_| Err(OpError::failed(crate::i18n::t("pill.phone.op.git.failed"))))
}

/// Las carpetas cuyos repos ve el celular para ese agente: la suya y, si está dentro de su
/// proyecto, las demás del proyecto (como el panel Cambios).
fn folders_of(agent_id: &str) -> Vec<PathBuf> {
    let Some(root) = super::super::agent_root(agent_id) else {
        return Vec::new();
    };
    let project = super::super::AGENTS
        .lock_or_recover()
        .as_ref()
        .and_then(|cards| cards.iter().find(|card| card.id == agent_id))
        .and_then(|card| card.project_id.as_deref()?.parse::<u64>().ok())
        .or_else(|| super::super::SAVED.lock_or_recover().get(agent_id).map(|saved| saved.workspace));
    let folders = project.and_then(|id| crate::kit::workspaces::Workspaces::load().get(id).map(|w| w.folders.clone())).unwrap_or_default();
    with_project(root, folders)
}

/// Un agente que trabaja fuera de las carpetas del proyecto (un worktree) ve solo lo suyo.
fn with_project(root: PathBuf, folders: Vec<PathBuf>) -> Vec<PathBuf> {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let own = real(&root);
    if !folders.iter().any(|folder| own.starts_with(real(folder))) {
        return vec![root];
    }
    std::iter::once(root).chain(folders).collect()
}

struct RepoRef {
    id: String,
    root: PathBuf,
}

/// Los repos de esas carpetas, cada uno una vez y en orden.
fn repos(folders: &[PathBuf]) -> Vec<RepoRef> {
    let mut found: Vec<RepoRef> = Vec::new();
    for folder in folders {
        let Some(top) = line(folder, &["rev-parse", "--show-toplevel"]) else {
            continue;
        };
        let Ok(root) = crate::code::worktrees::canonical(Path::new(&top)) else {
            continue;
        };
        if !found.iter().any(|repo| repo.root == root) {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            root.hash(&mut hasher);
            found.push(RepoRef { id: format!("r{:016x}", hasher.finish()), root });
        }
    }
    found
}

#[derive(Deserialize)]
struct RepoInput {
    repo: String,
}

fn handle(env: &Env, device: &str, op: &str, input: Value, folders: &[PathBuf]) -> OpResult {
    if folders.is_empty() {
        return Err(OpError::not_found(crate::i18n::t("pill.phone.code.noFolder")));
    }
    let repos = repos(folders);
    if op == "git.status" {
        return Ok(status(env, device, &repos));
    }
    let wanted: RepoInput = parse(input.clone())?;
    let repo = repos.iter().find(|r| r.id == wanted.repo).ok_or_else(|| OpError::not_found(crate::i18n::t("pill.phone.op.git.noRepo")))?;
    match op {
        "git.diff" => diff(env, repo, parse(input)?),
        "git.log" => log(repo, parse(input)?),
        _ => {
            // Una escritura a la vez por repo (dos celulares, un reintento).
            let lock = write_lock(&repo.root);
            let _held = lock.lock_or_recover();
            match op {
                "git.stage" => stage(env, repo, parse(input)?).map(|_| status(env, device, &repos)),
                "git.unstage" => unstage(repo, parse(input)?).map(|_| status(env, device, &repos)),
                "git.discard" => discard(env, device, repo, parse(input)?).map(|_| status(env, device, &repos)),
                "git.commit" => {
                    let (hash, subject) = commit(env, repo, parse(input)?)?;
                    Ok(json!({ "hash": hash, "subject": subject, "status": status(env, device, &repos) }))
                }
                "git.push" => {
                    let message = push(repo)?;
                    Ok(json!({ "message": message, "status": status(env, device, &repos) }))
                }
                "git.pull" => {
                    let message = pull(repo)?;
                    Ok(json!({ "message": message, "status": status(env, device, &repos) }))
                }
                _ => Err(OpError::bad_request()),
            }
        }
    }
}

fn write_lock(root: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);
    LOCKS.lock_or_recover().entry(root.to_path_buf()).or_default().clone()
}

// --- Correr git ---------------------------------------------------------------------------

struct Out {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Out {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// Lo que dijo git (y sus hooks), limpio de credenciales y con lo último si es muy largo.
    fn said(&self) -> String {
        let both = [&self.stderr, &self.stdout].map(|raw| String::from_utf8_lossy(raw).trim().to_string());
        let text = scrub(both.iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join("\n").as_str());
        let skip = text.chars().count().saturating_sub(4000);
        text.chars().skip(skip).collect()
    }

    fn require(self) -> Result<Out, OpError> {
        if self.ok() {
            Ok(self)
        } else {
            Err(OpError::failed(self.said()))
        }
    }
}

/// `git -C <root>` sin ventana, sin terminal y sin heredar el repo de quien abrió la pill.
fn command(root: &Path) -> Command {
    let mut command = git::git(root);
    command.args(["-c", "core.quotepath=false"]);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"] {
        command.env_remove(name);
    }
    command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true").env("GCM_INTERACTIVE", "never");
    // Una ventana pidiendo la clave quedaría abierta en el PC sin nadie que conteste; lo
    // guardado (llavero, agente de ssh) se sigue usando.
    command.env("GIT_ASKPASS", "").env("SSH_ASKPASS_REQUIRE", "never");
    command
}

fn exec(mut command: Command, input: Option<Vec<u8>>, limit: Duration) -> Result<Out, OpError> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // En su propio grupo: al cortar se cortan también sus hooks y su ssh.
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| OpError::failed(error.to_string()))?;
    if let (Some(mut pipe), Some(bytes)) = (child.stdin.take(), input) {
        std::thread::spawn(move || pipe.write_all(&bytes));
    }
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
            Ok(None) => {
                stop(&mut child);
                return Err(OpError::new("timeout", crate::i18n::t("pill.phone.op.git.timeout")));
            }
            Err(error) => return Err(OpError::failed(error.to_string())),
        }
    };
    // Algo que quedó de fondo (un ssh compartido) puede no soltar la salida: no se espera.
    let grace = Instant::now() + Duration::from_secs(2);
    let collect = |(bytes, reader): (Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>)| {
        while !reader.is_finished() && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::mem::take(&mut *bytes.lock_or_recover())
    };
    Ok(Out { code: status.code(), stdout: collect(stdout), stderr: collect(stderr) })
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> (Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>) {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let into = bytes.clone();
    let reader = std::thread::spawn(move || {
        let Some(mut pipe) = pipe else { return };
        let mut chunk = [0u8; 8192];
        while let Ok(n @ 1..) = pipe.read(&mut chunk) {
            into.lock_or_recover().extend_from_slice(&chunk[..n]);
        }
    });
    (bytes, reader)
}

/// Primero por las buenas, para que git quite su `index.lock`.
fn stop(child: &mut Child) {
    #[cfg(target_os = "macos")]
    {
        let group = -(child.id() as libc::pid_t);
        // SAFETY: `kill` solo manda una señal; el grupo es el del hijo que todavía no se recoge.
        unsafe { libc::kill(group, libc::SIGTERM) };
        let patience = Instant::now() + Duration::from_secs(3);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < patience {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: igual que arriba; si ya no queda nadie en el grupo, no hace nada.
        unsafe { libc::kill(group, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn git_out(root: &Path, args: &[&str]) -> Result<Out, OpError> {
    let mut command = command(root);
    command.args(args);
    exec(command, None, QUICK)
}

/// La salida de un git que tiene que terminar bien.
fn read(root: &Path, args: &[&str]) -> Result<Vec<u8>, OpError> {
    Ok(git_out(root, args)?.require()?.stdout)
}

/// La primera línea de un git que termina bien y dice algo.
fn line(root: &Path, args: &[&str]) -> Option<String> {
    let text = String::from_utf8_lossy(&read(root, args).ok()?).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn has_head(root: &Path) -> bool {
    line(root, &["rev-parse", "-q", "--verify", "HEAD"]).is_some()
}

/// Un git sobre estas rutas, tomadas al pie de la letra y por la entrada estándar (sin tope de
/// largo de la línea de comandos).
fn on_paths(root: &Path, args: &[&str], paths: &[String]) -> Result<(), OpError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut command = command(root);
    command.arg("--literal-pathspecs").args(args).args(["--pathspec-from-file=-", "--pathspec-file-nul"]);
    let input = paths.iter().flat_map(|path| path.bytes().chain(std::iter::once(0))).collect();
    exec(command, Some(input), QUICK)?.require().map(|_| ())
}

// --- El estado ----------------------------------------------------------------------------

/// Un archivo cambiado: su ruta desde la raíz del repo y las dos columnas de git.
struct Entry {
    path: String,
    from: Option<String>,
    x: u8,
    y: u8,
}

impl Entry {
    fn section(&self) -> Section {
        git::section_of(self.x as char, self.y as char)
    }

    /// Todavía no está en ningún commit.
    fn is_new(&self) -> bool {
        self.x == b'?' || self.x == b'A' || self.y == b'A'
    }

    /// Sensible: se lista, pero su contenido no sale. Un renombre cuenta por los dos nombres.
    fn blocked(&self, env: &Env, root: &Path) -> bool {
        std::iter::once(&self.path).chain(&self.from).any(|rel| {
            let full = root.join(rel);
            chat_paths::is_sensitive(env, &full) || std::fs::canonicalize(&full).is_ok_and(|real| chat_paths::is_sensitive(env, &real))
        })
    }
}

fn entries(root: &Path) -> Result<Vec<Entry>, OpError> {
    Ok(parse_entries(&read(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?))
}

/// `XY ruta\0`; un renombre o copia trae la ruta vieja en la entrada siguiente.
fn parse_entries(raw: &[u8]) -> Vec<Entry> {
    let mut records = raw.split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(record) = records.next() {
        if record.len() < 4 {
            continue;
        }
        let (x, y) = (record[0], record[1]);
        let moved = matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C');
        let from = if moved { records.next().map(|old| String::from_utf8_lossy(old).into_owned()) } else { None };
        out.push(Entry { path: String::from_utf8_lossy(&record[3..]).into_owned(), from, x, y });
    }
    out
}

#[derive(Serialize)]
struct FileState {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    status: String,
    section: &'static str,
    partial: bool,
    added: usize,
    removed: usize,
    blocked: bool,
}

#[derive(Serialize)]
struct RepoState {
    id: String,
    name: String,
    branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    upstream: Option<String>,
    ahead: usize,
    behind: usize,
    files: Vec<FileState>,
    total: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
    /// git falló: la lista vacía no significa que esté limpio.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Cómo estaba cada archivo cuando se le mostró a ese celular: descartar exige que siga igual.
#[derive(Clone, PartialEq, Eq)]
struct Mark {
    x: u8,
    y: u8,
    len: Option<u64>,
    modified: Option<SystemTime>,
}

fn mark(root: &Path, entry: &Entry) -> Mark {
    let meta = std::fs::symlink_metadata(root.join(&entry.path)).ok();
    Mark { x: entry.x, y: entry.y, len: meta.as_ref().map(|m| m.len()), modified: meta.and_then(|m| m.modified().ok()) }
}

/// (celular, repo) → ruta → cómo estaba.
type Seen = HashMap<(String, String), HashMap<String, Mark>>;
static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);

fn status(env: &Env, device: &str, repos: &[RepoRef]) -> Value {
    let mut left = MAX_FILES;
    loop {
        // El tope es por respuesta: lo que ocupa un repo ya no queda para el siguiente.
        let mut free = left;
        let states: Vec<RepoState> = repos.iter().map(|repo| repo_state(env, device, repo, &mut free)).collect();
        let value = json!({ "repos": states });
        // Con rutas muy largas, menos archivos: la respuesta tiene que caber.
        if left <= 100 || value.to_string().len() < atic_sync::MAX_CODE_RESULT / 2 {
            return value;
        }
        left /= 2;
    }
}

fn repo_state(env: &Env, device: &str, repo: &RepoRef, left: &mut usize) -> RepoState {
    let root = &repo.root;
    let branch = line(root, &["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_else(|| "HEAD".into());
    let upstream = line(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
    let (ahead, behind) = git::upstream_counts(root).unwrap_or_default();
    let (mut found, error) = match entries(root) {
        Ok(found) => (found, None),
        Err(error) => (Vec::new(), Some(error.message)),
    };
    // Si hay que cortar, lo último en irse son los conflictos y lo preparado.
    found.sort_by_key(|e| match e.section() {
        Section::Conflict => 0,
        Section::Staged => 1,
        Section::Work => 2,
        Section::Untracked => 3,
    });
    let total = found.len();
    let truncated = total > *left;
    found.truncate(*left);
    *left -= found.len();
    SEEN.lock_or_recover().insert((device.to_string(), repo.id.clone()), found.iter().map(|e| (e.path.clone(), mark(root, e))).collect());
    let numstat = |args: &[&str]| read(root, args).map(|raw| git::parse_numstat(&raw)).ok();
    let counts = numstat(&["diff", "--numstat", "-z", "HEAD"]).or_else(|| numstat(&["diff", "--numstat", "-z", "--cached"])).unwrap_or_default();
    let files = found
        .into_iter()
        .map(|entry| {
            let blocked = entry.blocked(env, root);
            let (added, removed) = counts.get(&entry.path).copied().unwrap_or_else(|| {
                // Un enlace no se sigue ni para contar.
                let full = root.join(&entry.path);
                let plain = std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_file());
                (if entry.is_new() && plain && !blocked { git::count_lines(&full) } else { 0 }, 0)
            });
            let section = entry.section();
            let changed = |c: u8| !matches!(c, b' ' | b'?');
            FileState {
                status: git::letter_of(entry.x, entry.y).to_string(),
                section: match section {
                    Section::Staged => "staged",
                    Section::Work => "work",
                    Section::Untracked => "untracked",
                    Section::Conflict => "conflict",
                },
                partial: section != Section::Conflict && changed(entry.x) && changed(entry.y),
                path: entry.path,
                from: entry.from,
                added,
                removed,
                blocked,
            }
        })
        .collect();
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
    RepoState { id: repo.id.clone(), name, branch, upstream, ahead, behind, files, total, truncated, error }
}

// --- La diferencia ------------------------------------------------------------------------

#[derive(Deserialize)]
struct DiffInput {
    path: String,
    #[serde(default)]
    staged: bool,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

/// La carpeta que contiene `rel` sigue dentro del repo (un enlace puede llevar afuera).
fn inside(root: &Path, rel: &str) -> bool {
    let path = Path::new(rel);
    if rel.is_empty() || rel.contains('\0') || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return false;
    }
    let full = root.join(path);
    // Lo borrado puede no tener ya su carpeta: manda la primera que exista.
    let Some(parent) = full.ancestors().skip(1).find(|p| p.exists()) else {
        return false;
    };
    match (std::fs::canonicalize(parent), std::fs::canonicalize(root)) {
        (Ok(parent), Ok(root)) => parent.starts_with(root),
        _ => false,
    }
}

fn diff(env: &Env, repo: &RepoRef, input: DiffInput) -> OpResult {
    let root = &repo.root;
    let found = entries(root)?;
    let entry = found
        .iter()
        .find(|e| e.path == input.path && inside(root, &e.path))
        .ok_or_else(|| OpError::not_found(crate::i18n::t("pill.phone.op.git.unknownPath")))?;
    if entry.blocked(env, root) {
        return Ok(json!({ "text": "", "next": null, "total": 0, "binary": false, "blocked": true }));
    }
    let text = if entry.x == b'?' {
        untracked_diff(root, entry, input.staged)?
    } else {
        let mut args = vec!["--literal-pathspecs", "diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", "--src-prefix=a/", "--dst-prefix=b/"];
        if input.staged {
            args.push("--cached");
        }
        args.extend(["--", entry.path.as_str()]);
        // Con el nombre viejo, git lo muestra como renombre y no como archivo entero nuevo.
        let moved = if input.staged { entry.x } else { entry.y };
        if let (Some(from), b'R' | b'C') = (&entry.from, moved) {
            args.push(from);
        }
        String::from_utf8_lossy(&read(root, &args)?).into_owned()
    };
    let binary = text.lines().any(|l| l.starts_with("Binary files ") || l == "GIT binary patch");
    let (page, next) = paginate(&text, input.offset, input.limit.unwrap_or(PAGE).min(PAGE_MAX));
    Ok(json!({ "text": page, "next": next, "total": text.len(), "binary": binary, "blocked": false }))
}

/// Un archivo sin seguimiento, como todo agregado. De un enlace sale a dónde apunta, no lo
/// apuntado; una carpeta (un repo anidado) no tiene diferencia.
fn untracked_diff(root: &Path, entry: &Entry, staged: bool) -> Result<String, OpError> {
    if staged || std::fs::symlink_metadata(root.join(&entry.path)).map_or(true, |m| m.is_dir()) {
        return Ok(String::new());
    }
    // `-` a secas sería la entrada estándar.
    let path = if entry.path == "-" { "./-" } else { entry.path.as_str() };
    let out = git_out(root, &["diff", "--no-index", "--no-color", "--no-ext-diff", "--no-textconv", "--", "/dev/null", path])?;
    match out.code {
        Some(0 | 1) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        _ => Err(OpError::failed(out.said())),
    }
}

/// El pedazo desde `offset` de a lo más `limit` bytes, cortado en borde de carácter, y dónde
/// sigue.
fn paginate(text: &str, offset: usize, limit: usize) -> (&str, Option<usize>) {
    let floor = |mut at: usize| {
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let start = floor(offset.min(text.len()));
    let mut end = floor(start.saturating_add(limit).min(text.len()));
    // Un límite más chico que un carácter igual avanza.
    if end <= start && start < text.len() {
        end = start + text[start..].chars().next().map_or(0, char::len_utf8);
    }
    (&text[start..end], (end < text.len()).then_some(end))
}

// --- Escribir -----------------------------------------------------------------------------

#[derive(Deserialize)]
struct PathsInput {
    paths: Vec<String>,
}

/// Las entradas que se pidieron, una por una: si alguna ya no está como cambiada, nada se hace.
fn chosen<'a>(root: &Path, found: &'a [Entry], paths: &[String]) -> Result<Vec<&'a Entry>, OpError> {
    if paths.is_empty() {
        return Err(OpError::bad_request());
    }
    let mut seen = HashSet::new();
    paths
        .iter()
        .filter(|path| seen.insert(path.as_str()))
        .map(|path| {
            found
                .iter()
                .find(|e| &e.path == path && inside(root, &e.path))
                .ok_or_else(|| OpError::new("conflict", crate::i18n::t("pill.phone.op.git.changed")))
        })
        .collect()
}

fn refuse(key: &'static str) -> OpError {
    OpError::not_allowed(crate::i18n::t(key))
}

/// Un archivo sensible que todavía no está en git no se agrega desde el celular: terminaría en
/// un commit y en el remoto sin que nadie lo viera.
fn stage(env: &Env, repo: &RepoRef, input: PathsInput) -> Result<(), OpError> {
    let root = &repo.root;
    let found = entries(root)?;
    let picked = chosen(root, &found, &input.paths)?;
    if picked.iter().any(|e| e.is_new() && e.blocked(env, root)) {
        return Err(refuse("pill.phone.op.git.blockedStage"));
    }
    add(root, &picked)
}

fn add(root: &Path, picked: &[&Entry]) -> Result<(), OpError> {
    let mut paths = Vec::new();
    // Lo que ya está preparado entero no se vuelve a agregar (de un borrado, git ni lo halla).
    for entry in picked.iter().filter(|e| e.y != b' ') {
        paths.push(entry.path.clone());
        if entry.y == b'R' {
            paths.extend(entry.from.clone());
        }
    }
    on_paths(root, &["add", "-A"], &paths)
}

fn unstage(repo: &RepoRef, input: PathsInput) -> Result<(), OpError> {
    let root = &repo.root;
    let found = entries(root)?;
    let picked = chosen(root, &found, &input.paths)?;
    if picked.iter().any(|e| e.section() == Section::Conflict) {
        return Err(refuse("pill.phone.op.git.resolveOnPc"));
    }
    let mut paths = Vec::new();
    for entry in picked.iter().filter(|e| !matches!(e.x, b' ' | b'?')) {
        paths.push(entry.path.clone());
        if entry.x == b'R' {
            paths.extend(entry.from.clone());
        }
    }
    // Sin ningún commit no hay a qué volver: se saca del índice y queda en la carpeta.
    if has_head(root) {
        on_paths(root, &["restore", "--staged"], &paths)
    } else {
        on_paths(root, &["rm", "--cached", "-q", "-f"], &paths)
    }
}

/// Descartar lo sin preparar (lo preparado queda, como en el panel). Antes de tocar nada se
/// guarda cada archivo como objeto suelto de git y su id queda en el log: `git cat-file -p <id>`
/// lo recupera mientras git no limpie (dos semanas).
fn discard(env: &Env, device: &str, repo: &RepoRef, input: PathsInput) -> Result<(), OpError> {
    let root = &repo.root;
    let found = entries(root)?;
    let picked = chosen(root, &found, &input.paths)?;
    let shown = SEEN.lock_or_recover().get(&(device.to_string(), repo.id.clone())).cloned().unwrap_or_default();
    for entry in &picked {
        if shown.get(&entry.path) != Some(&mark(root, entry)) {
            return Err(OpError::new("conflict", crate::i18n::t("pill.phone.op.git.changed")));
        }
        if entry.blocked(env, root) {
            return Err(refuse("pill.phone.op.git.blockedDiscard"));
        }
        if entry.section() == Section::Staged {
            return Err(refuse("pill.phone.op.git.unstageFirst"));
        }
        let folder = std::fs::symlink_metadata(root.join(&entry.path)).is_ok_and(|m| m.is_dir());
        // Un conflicto, un repo dentro de otro o un renombre a medias se ven en el PC.
        if entry.section() == Section::Conflict || folder || matches!(entry.y, b'A' | b'R' | b'C') {
            return Err(refuse("pill.phone.op.git.resolveOnPc"));
        }
    }
    for entry in &picked {
        if let Some(id) = keep_copy(root, &entry.path)? {
            tracing::info!(repo = %root.display(), path = %entry.path, objeto = %id, "celular: copia antes de descartar (git cat-file -p)");
        }
    }
    let (new, tracked): (Vec<&Entry>, Vec<&Entry>) = picked.into_iter().partition(|e| e.x == b'?');
    on_paths(root, &["restore"], &tracked.iter().map(|e| e.path.clone()).collect::<Vec<_>>())?;
    for entry in new {
        std::fs::remove_file(root.join(&entry.path)).map_err(|error| OpError::failed(error.to_string()))?;
    }
    Ok(())
}

/// Guarda lo que hay en `rel` como objeto de git, sin pasar por filtros. `None`: ya no está.
fn keep_copy(root: &Path, rel: &str) -> Result<Option<String>, OpError> {
    let full = root.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&full) else {
        return Ok(None);
    };
    let mut command = command(root);
    command.args(["hash-object", "-w"]);
    let input = if meta.is_symlink() {
        let target = std::fs::read_link(&full).map_err(|error| OpError::failed(error.to_string()))?;
        command.arg("--stdin");
        Some(target.to_string_lossy().into_owned().into_bytes())
    } else {
        command.args(["--no-filters", "--"]).arg(rel);
        None
    };
    let out = exec(command, input, QUICK)?.require()?;
    Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

#[derive(Deserialize)]
struct CommitInput {
    message: String,
    #[serde(default)]
    all: bool,
}

/// Con `all` se prepara lo mismo que entraría en un commit automático (`commit_guard`: sin
/// compilaciones, `.env` ni archivos enormes nuevos) y sin lo sensible que no esté en git.
fn commit(env: &Env, repo: &RepoRef, input: CommitInput) -> Result<(String, String), OpError> {
    let root = &repo.root;
    let message = input.message.trim();
    if message.is_empty() {
        return Err(OpError::new("bad_request", crate::i18n::t("pill.phone.op.git.emptyMessage")));
    }
    if input.all {
        let found = entries(root)?;
        // Agregar un conflicto lo daría por resuelto, con sus marcas adentro.
        if found.iter().any(|e| e.section() == Section::Conflict) {
            return Err(refuse("pill.phone.op.git.resolveOnPc"));
        }
        let (_, stopped) = commit_guard::nuevos(root).map_err(|error| OpError::failed(error.to_string()))?;
        let stopped: HashSet<String> = stopped.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let picked: Vec<&Entry> = found
            .iter()
            .filter(|e| !(e.is_new() && (stopped.contains(&e.path) || e.blocked(env, root))))
            // Un repo dentro de otro entraría como un puntero suelto.
            .filter(|e| !(e.x == b'?' && e.path.ends_with('/')))
            .collect();
        add(root, &picked)?;
    }
    let merging = line(root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
    if !merging && git_out(root, &["diff", "--cached", "--quiet"])?.ok() {
        return Err(OpError::failed(crate::i18n::t("pill.phone.op.git.nothingToCommit")));
    }
    let mut command = command(root);
    // Con sus hooks y su firma, como en el PC; el mensaje va por la entrada estándar.
    command.args(["commit", "-F", "-"]);
    exec(command, Some(message.as_bytes().to_vec()), SLOW)?.require()?;
    let hash = line(root, &["rev-parse", "HEAD"]).unwrap_or_default();
    let subject = line(root, &["log", "-1", "--format=%s"]).unwrap_or_default();
    Ok((hash, subject))
}

/// Un push o pull: puede tardar, y por ssh no debe quedarse preguntando.
fn network(root: &Path, args: &[&str]) -> Result<String, OpError> {
    let mut command = command(root);
    command.args(args);
    let own_ssh = std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() || line(root, &["config", "core.sshCommand"]).is_some();
    if !own_ssh {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    let said = exec(command, None, SLOW)?.require()?.said();
    Ok(if said.is_empty() { crate::i18n::t("pill.phone.op.git.done").to_string() } else { said })
}

fn current_branch(root: &Path) -> Result<String, OpError> {
    line(root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok_or_else(|| OpError::failed(crate::i18n::t("pill.phone.op.git.detached")))
}

/// Nunca forzado: ni con la opción ni por lo configurado en el remoto.
fn push(repo: &RepoRef) -> Result<String, OpError> {
    let root = &repo.root;
    let branch = current_branch(root)?;
    let upstream = line(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
    let remotes: Vec<String> = String::from_utf8_lossy(&read(root, &["remote"])?).lines().map(str::to_string).collect();
    let fallback = match remotes.as_slice() {
        [only] => Some(only.clone()),
        _ => remotes.iter().find(|r| *r == "origin").cloned(),
    };
    let configured = line(root, &["config", &format!("branch.{branch}.pushRemote")])
        .or_else(|| line(root, &["config", "remote.pushDefault"]))
        .or_else(|| upstream.as_ref().and_then(|_| line(root, &["config", &format!("branch.{branch}.remote")])));
    let remote = configured.or(fallback).ok_or_else(|| OpError::failed(crate::i18n::t("pill.phone.op.git.noRemote")))?;
    let forced = line(root, &["config", "--get-all", &format!("remote.{remote}.push")]).is_some_and(|specs| specs.lines().any(|s| s.starts_with('+')))
        || line(root, &["config", "--bool", &format!("remote.{remote}.mirror")]).as_deref() == Some("true");
    if forced {
        return Err(refuse("pill.phone.op.git.forcedRemote"));
    }
    if upstream.is_some() {
        network(root, &["push"])
    } else {
        network(root, &["push", "-u", &remote, &branch])
    }
}

/// Solo avanzar, como el panel: una fusión o un rebase se hacen en el PC.
fn pull(repo: &RepoRef) -> Result<String, OpError> {
    current_branch(&repo.root)?;
    network(&repo.root, &["pull", "--no-rebase", "--ff-only"])
}

#[derive(Deserialize)]
struct LogInput {
    #[serde(default)]
    limit: Option<usize>,
}

fn log(repo: &RepoRef, input: LogInput) -> OpResult {
    let root = &repo.root;
    if !has_head(root) {
        return Ok(json!({ "commits": [] }));
    }
    let limit = input.limit.unwrap_or(LOG_DEFAULT).clamp(1, LOG_MAX).to_string();
    let raw = read(root, &["log", "-n", &limit, "-z", "--no-show-signature", "--format=%H%x1f%an%x1f%at%x1f%s"])?;
    // Subido: está en alguna rama de un remoto.
    let local = read(root, &["rev-list", "HEAD", "--not", "--remotes"])?;
    let local: HashSet<&str> = std::str::from_utf8(&local).unwrap_or_default().lines().collect();
    let commits: Vec<Value> = String::from_utf8_lossy(&raw)
        .split('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(4, '\u{1f}');
            let (hash, author, at, subject) = (fields.next()?.trim(), fields.next()?, fields.next()?, fields.next()?);
            let subject: String = subject.chars().take(500).collect();
            Some(json!({ "hash": hash, "subject": subject, "author": author, "atMs": at.parse::<i64>().ok()? * 1000, "pushed": !local.contains(hash) }))
        })
        .collect();
    Ok(json!({ "commits": commits }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un proyecto de mentira: su repo, su «carpeta del usuario» y lo que ve el celular.
    struct Fixture {
        base: PathBuf,
        root: PathBuf,
        env: Env,
        device: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = command(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Sin lo que traiga la configuración del equipo (firma, hooks, autocrlf).
    fn configure(repo: &Path) {
        for (key, value) in [("user.name", "Ana"), ("user.email", "ana@ejemplo.cl"), ("commit.gpgsign", "false"), ("core.hooksPath", ".git/hooks"), ("core.autocrlf", "false"), ("push.default", "simple"), ("pull.rebase", "false")] {
            run_git(repo, &["config", key, value]);
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn fixture(what: &str) -> Fixture {
        let base = std::env::temp_dir().join(format!("atic-cel-git-{}-{what}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("repo")).unwrap();
        let base = std::fs::canonicalize(base).unwrap();
        let root = base.join("repo");
        run_git(&root, &["init", "-q", "-b", "main"]);
        configure(&root);
        let env = Env { home: Some(base.join("home")), atic_data: Some(base.join("datos")) };
        Fixture { root, env, device: format!("celular-{what}"), base }
    }

    impl Fixture {
        /// Con un primer commit.
        fn seeded(what: &str) -> Fixture {
            let f = fixture(what);
            write(&f.root.join("base.txt"), "uno\ndos\ntres\n");
            run_git(&f.root, &["add", "-A"]);
            run_git(&f.root, &["commit", "-q", "-m", "inicio"]);
            f
        }

        fn call(&self, op: &str, mut input: Value) -> OpResult {
            if op != "git.status" {
                input["repo"] = json!(repos(std::slice::from_ref(&self.root))[0].id);
            }
            handle(&self.env, &self.device, op, input, std::slice::from_ref(&self.root))
        }

        fn status(&self) -> Value {
            self.call("git.status", json!({})).unwrap()["repos"][0].clone()
        }

        fn diff(&self, path: &str, staged: bool) -> Value {
            self.call("git.diff", json!({ "path": path, "staged": staged })).unwrap()
        }

        fn code(&self, op: &str, input: Value) -> String {
            self.call(op, input).expect_err(op).code
        }
    }

    fn file<'a>(state: &'a Value, path: &str) -> &'a Value {
        state["files"].as_array().unwrap().iter().find(|f| f["path"] == path).unwrap_or_else(|| panic!("falta {path:?} en {state}"))
    }

    fn paths(state: &Value) -> Vec<String> {
        state["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn los_nombres_raros_pasan_enteros_por_el_estado_la_diferencia_y_el_commit() {
        let f = Fixture::seeded("raros");
        let mut names = vec!["con espacios.txt", "árbol/ñandú «ü».rs", "-guion.txt", "-"];
        // Windows no acepta saltos, tabuladores ni comodines en un nombre.
        if cfg!(unix) {
            names.extend(["salto\nde línea.txt", "tab\t\"comillas\".txt", "*.txt", ":(glob)**"]);
        }
        for name in &names {
            write(&f.root.join(name), "hola\n");
        }
        let state = f.status();
        let mut listed = paths(&state);
        listed.sort();
        let mut wanted: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        wanted.sort();
        assert_eq!(listed, wanted);
        for name in &names {
            assert_eq!(file(&state, name)["section"], "untracked");
            assert_eq!(file(&state, name)["added"], 1);
            let diff = f.diff(name, false);
            assert!(diff["text"].as_str().unwrap().contains("+hola"), "{name:?}: {diff}");
            assert_eq!(diff["binary"], false);
        }
        // Se preparan uno por uno, al pie de la letra: un `*.txt` no arrastra a los demás.
        let one = if cfg!(unix) { "*.txt" } else { "-guion.txt" };
        let state = f.call("git.stage", json!({ "paths": [one] })).unwrap()["repos"][0].clone();
        let staged: Vec<&Value> = state["files"].as_array().unwrap().iter().filter(|x| x["section"] == "staged").collect();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0]["path"], one);
        let done = f.call("git.commit", json!({ "message": "todo junto", "all": true })).unwrap();
        assert_eq!(done["subject"], "todo junto");
        assert_eq!(done["hash"].as_str().unwrap().len(), 40);
        assert!(paths(&done["status"]["repos"][0]).is_empty());
    }

    #[test]
    fn preparar_sacar_y_la_diferencia_de_cada_lado() {
        let f = Fixture::seeded("preparar");
        write(&f.root.join("base.txt"), "uno\nDOS\ntres\n");
        f.status();
        f.call("git.stage", json!({ "paths": ["base.txt"] })).unwrap();
        write(&f.root.join("base.txt"), "uno\nDOS\ntres\ncuatro\n");
        let state = f.status();
        let entry = file(&state, "base.txt");
        assert_eq!((entry["section"].as_str(), entry["partial"].as_bool()), (Some("work"), Some(true)));
        assert!(f.diff("base.txt", true)["text"].as_str().unwrap().contains("+DOS"));
        let work = f.diff("base.txt", false);
        let text = work["text"].as_str().unwrap();
        assert!(text.contains("+cuatro") && !text.contains("+DOS"), "{text}");
        assert!(!text.contains('\u{1b}'), "sin color");
        let state = f.call("git.unstage", json!({ "paths": ["base.txt"] })).unwrap()["repos"][0].clone();
        assert_eq!(file(&state, "base.txt")["partial"], false);
        assert_eq!(state["branch"], "main");
        assert!(state.get("upstream").is_none());
        // Un renombre preparado trae de dónde viene y se saca entero.
        run_git(&f.root, &["restore", "base.txt"]);
        run_git(&f.root, &["mv", "base.txt", "nuevo nombre.txt"]);
        let state = f.status();
        assert_eq!(file(&state, "nuevo nombre.txt")["from"], "base.txt");
        assert_eq!(file(&state, "nuevo nombre.txt")["status"], "R");
        assert!(f.diff("nuevo nombre.txt", true)["text"].as_str().unwrap().contains("rename from base.txt"));
        let state = f.call("git.unstage", json!({ "paths": ["nuevo nombre.txt"] })).unwrap()["repos"][0].clone();
        let mut listed = paths(&state);
        listed.sort();
        assert_eq!(listed, ["base.txt", "nuevo nombre.txt"]);
    }

    #[test]
    fn un_repo_sin_commits_tambien_prepara_y_saca() {
        let f = fixture("vacio");
        write(&f.root.join("a.txt"), "a\n");
        let state = f.status();
        assert_eq!(state["branch"], "main");
        assert_eq!(f.call("git.log", json!({})).unwrap()["commits"], json!([]));
        let state = f.call("git.stage", json!({ "paths": ["a.txt"] })).unwrap()["repos"][0].clone();
        assert_eq!(file(&state, "a.txt")["section"], "staged");
        assert_eq!(file(&state, "a.txt")["added"], 1);
        let state = f.call("git.unstage", json!({ "paths": ["a.txt"] })).unwrap()["repos"][0].clone();
        assert_eq!(file(&state, "a.txt")["section"], "untracked");
    }

    #[test]
    fn una_ruta_inventada_no_llega_a_ninguna_parte() {
        let f = Fixture::seeded("maliciosas");
        write(&f.base.join("afuera.txt"), "secreto de afuera\n");
        write(&f.root.join("sub/a.txt"), "a\n");
        write(&f.root.join("base.txt"), "cambiado\n");
        f.status();
        let outside = f.base.join("afuera.txt").to_string_lossy().into_owned();
        for path in ["../afuera.txt", "sub/../../afuera.txt", outside.as_str(), "*", ".", "sub", ":(top)base.txt", ".git/config", "", "no-existe", "a\0b"] {
            assert_eq!(f.code("git.diff", json!({ "path": path, "staged": false })), "not_found", "{path:?}");
            for op in ["git.stage", "git.unstage", "git.discard"] {
                assert_eq!(f.code(op, json!({ "paths": [path] })), "conflict", "{op} {path:?}");
                // Una sola mala y no se hace nada.
                assert_eq!(f.code(op, json!({ "paths": ["base.txt", path] })), "conflict", "{op} {path:?}");
            }
        }
        assert!(f.base.join("afuera.txt").exists());
        assert_eq!(file(&f.status(), "base.txt")["section"], "work");
        assert_eq!(f.code("git.stage", json!({ "paths": [] })), "bad_request");
        // El repo se elige por su id, no por una carpeta.
        for repo in [f.root.to_string_lossy().into_owned(), "r0".into()] {
            let input = json!({ "repo": repo, "path": "base.txt" });
            let error = handle(&f.env, &f.device, "git.diff", input, std::slice::from_ref(&f.root)).unwrap_err();
            assert_eq!(error.code, "not_found");
        }
        assert_eq!(handle(&f.env, &f.device, "git.status", json!({}), &[]).unwrap_err().code, "not_found");
        // Una carpeta que no es un repo no trae nada.
        std::fs::create_dir_all(f.base.join("suelta")).unwrap();
        assert_eq!(handle(&f.env, &f.device, "git.status", json!({}), &[f.base.join("suelta")]).unwrap()["repos"], json!([]));
    }

    #[test]
    fn lo_sensible_se_lista_pero_no_se_ve_ni_se_agrega_ni_se_bota() {
        let f = Fixture::seeded("sensible");
        write(&f.root.join("credenciales.json"), "x\n");
        write(&f.root.join("config/server.pem"), "LLAVE-VIEJA\n");
        run_git(&f.root, &["add", "config/server.pem"]);
        run_git(&f.root, &["commit", "-q", "-m", "pem"]);
        write(&f.root.join("config/server.pem"), "LLAVE-NUEVA\n");
        write(&f.root.join(".env"), "TOKEN=1\n");
        write(&f.root.join("app/secrets.yaml"), "clave: 2\n");
        let state = f.status();
        for path in ["config/server.pem", ".env", "app/secrets.yaml"] {
            assert_eq!(file(&state, path)["blocked"], true, "{path}");
            let diff = f.diff(path, false);
            assert_eq!(diff, json!({ "text": "", "next": null, "total": 0, "binary": false, "blocked": true }), "{path}");
            assert_eq!(f.code("git.discard", json!({ "paths": [path] })), "not_allowed", "{path}");
        }
        assert_eq!(file(&state, "credenciales.json")["blocked"], false, "el nombre en español no está en la lista");
        for path in [".env", "app/secrets.yaml"] {
            assert_eq!(f.code("git.stage", json!({ "paths": [path] })), "not_allowed", "{path}");
        }
        // «Todo» tampoco los mete, ni lo que se regenera.
        write(&f.root.join("node_modules/x/index.js"), "x\n");
        write(&f.root.join(".env.local"), "TOKEN=3\n");
        let done = f.call("git.commit", json!({ "message": "sin secretos", "all": true })).unwrap();
        let committed = run_git(&f.root, &["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(committed.lines().collect::<Vec<_>>(), ["config/server.pem", "credenciales.json"], "lo seguido sí; lo nuevo sensible no");
        let left = paths(&done["status"]["repos"][0]);
        assert!([".env", ".env.local", "app/secrets.yaml", "node_modules/x/index.js"].iter().all(|p| left.iter().any(|l| l == p)), "{left:?}");
        // Renombrar un .env no lo vuelve visible.
        run_git(&f.root, &["add", "-f", ".env"]);
        run_git(&f.root, &["commit", "-q", "-m", "env en el PC"]);
        run_git(&f.root, &["mv", ".env", "inocente.txt"]);
        let state = f.status();
        assert_eq!(file(&state, "inocente.txt")["blocked"], true);
        assert_eq!(f.diff("inocente.txt", true)["text"], "");
    }

    #[cfg(unix)]
    #[test]
    fn un_enlace_no_lleva_a_leer_afuera() {
        let f = Fixture::seeded("enlace");
        write(&f.base.join("home/.ssh/id_ed25519"), "LLAVE-PRIVADA\n");
        write(&f.base.join("otro/dato.txt"), "DATO-DE-AFUERA\n");
        std::os::unix::fs::symlink(f.base.join("home/.ssh/id_ed25519"), f.root.join("foto.png")).unwrap();
        std::os::unix::fs::symlink(f.base.join("otro/dato.txt"), f.root.join("dato.txt")).unwrap();
        std::os::unix::fs::symlink(f.base.join("otro"), f.root.join("carpeta")).unwrap();
        let state = f.status();
        assert_eq!(file(&state, "foto.png")["blocked"], true);
        assert_eq!(file(&state, "dato.txt")["added"], 0);
        // De un enlace sale a dónde apunta, nunca lo que hay allá.
        let diff = f.diff("dato.txt", false);
        let text = diff["text"].as_str().unwrap();
        assert!(text.contains("otro/dato.txt") && !text.contains("DATO-DE-AFUERA"), "{text}");
        assert_eq!(f.diff("foto.png", false)["text"], "");
        // Una carpeta enlazada no abre lo de adentro.
        assert_eq!(f.code("git.diff", json!({ "path": "carpeta/dato.txt", "staged": false })), "not_found");
        // Descartar un enlace quita el enlace, no lo enlazado.
        f.call("git.discard", json!({ "paths": ["dato.txt"] })).unwrap();
        assert!(!f.root.join("dato.txt").exists() && f.base.join("otro/dato.txt").exists());
    }

    #[test]
    fn descartar_exige_que_siga_como_se_vio_y_deja_una_copia() {
        let f = Fixture::seeded("descartar");
        write(&f.root.join("base.txt"), "preparado\n");
        run_git(&f.root, &["add", "base.txt"]);
        write(&f.root.join("base.txt"), "sin preparar\n");
        write(&f.root.join("nuevo ñ.txt"), "recién escrito\n");
        // Sin haber mirado el estado, no se bota nada.
        assert_eq!(f.code("git.discard", json!({ "paths": ["base.txt"] })), "conflict");
        f.status();
        // Cambió después de mirarlo.
        write(&f.root.join("base.txt"), "sin preparar, y el agente siguió\n");
        assert_eq!(f.code("git.discard", json!({ "paths": ["base.txt", "nuevo ñ.txt"] })), "conflict");
        assert!(f.root.join("nuevo ñ.txt").exists());
        // Otro celular no hereda lo que vio este.
        let other = handle(&f.env, "otro", "git.discard", json!({ "repo": repos(&[f.root.clone()])[0].id, "paths": ["nuevo ñ.txt"] }), &[f.root.clone()]);
        assert_eq!(other.unwrap_err().code, "conflict");
        f.status();
        let lost = run_git(&f.root, &["hash-object", "base.txt"]);
        let new = run_git(&f.root, &["hash-object", "nuevo ñ.txt"]);
        let state = f.call("git.discard", json!({ "paths": ["base.txt", "nuevo ñ.txt"] })).unwrap()["repos"][0].clone();
        // Lo preparado queda; lo demás vuelve atrás y la copia se puede leer.
        assert_eq!(std::fs::read_to_string(f.root.join("base.txt")).unwrap(), "preparado\n");
        assert_eq!(file(&state, "base.txt")["section"], "staged");
        assert!(!f.root.join("nuevo ñ.txt").exists());
        assert_eq!(run_git(&f.root, &["cat-file", "-p", &lost]), "sin preparar, y el agente siguió");
        assert_eq!(run_git(&f.root, &["cat-file", "-p", &new]), "recién escrito");
        assert_eq!(f.code("git.discard", json!({ "paths": ["base.txt"] })), "not_allowed", "lo preparado primero se saca");
        // Un borrado se recupera.
        run_git(&f.root, &["commit", "-q", "-m", "dos"]);
        std::fs::remove_file(f.root.join("base.txt")).unwrap();
        f.status();
        f.call("git.discard", json!({ "paths": ["base.txt"] })).unwrap();
        assert!(f.root.join("base.txt").exists());
    }

    #[test]
    fn un_conflicto_no_se_resuelve_desde_el_celular() {
        let f = Fixture::seeded("conflicto");
        run_git(&f.root, &["switch", "-q", "-c", "otra"]);
        write(&f.root.join("base.txt"), "de la otra\n");
        run_git(&f.root, &["commit", "-q", "-am", "otra"]);
        run_git(&f.root, &["switch", "-q", "main"]);
        write(&f.root.join("base.txt"), "de main\n");
        run_git(&f.root, &["commit", "-q", "-am", "main"]);
        assert!(!command(&f.root).args(["merge", "-q", "otra"]).output().unwrap().status.success());
        let state = f.status();
        assert_eq!(file(&state, "base.txt")["section"], "conflict");
        assert!(f.diff("base.txt", false)["text"].as_str().unwrap().contains("de la otra"));
        assert_eq!(f.code("git.unstage", json!({ "paths": ["base.txt"] })), "not_allowed");
        assert_eq!(f.code("git.discard", json!({ "paths": ["base.txt"] })), "not_allowed");
        assert_eq!(f.code("git.commit", json!({ "message": "a la fuerza", "all": true })), "not_allowed");
        assert_eq!(f.code("git.commit", json!({ "message": "a la fuerza" })), "failed");
        // Resuelto y preparado (a propósito), la fusión se puede cerrar.
        write(&f.root.join("base.txt"), "resuelto\n");
        f.call("git.stage", json!({ "paths": ["base.txt"] })).unwrap();
        f.call("git.commit", json!({ "message": "fusión" })).unwrap();
        assert_eq!(run_git(&f.root, &["rev-list", "--parents", "-n", "1", "HEAD"]).split(' ').count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn el_commit_respeta_los_hooks_y_dice_lo_que_respondieron() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::seeded("hooks");
        assert_eq!(f.code("git.commit", json!({ "message": "   " })), "bad_request");
        assert_eq!(f.code("git.commit", json!({ "message": "nada" })), "failed");
        let hook = f.root.join(".git/hooks/pre-commit");
        write(&hook, "#!/bin/sh\necho 'el hook dice que no: https://ana:CLAVE@git.cl/r.git' >&2\nexit 1\n");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        write(&f.root.join("base.txt"), "x\n");
        let error = f.call("git.commit", json!({ "message": "con hook", "all": true })).unwrap_err();
        assert_eq!(error.code, "failed");
        assert!(error.message.contains("el hook dice que no") && !error.message.contains("CLAVE"), "{}", error.message);
        assert_eq!(run_git(&f.root, &["log", "-1", "--format=%s"]), "inicio");
    }

    #[test]
    fn push_sin_upstream_pull_y_lo_que_esta_subido() {
        let f = Fixture::seeded("remoto");
        assert_eq!(f.code("git.push", json!({})), "failed", "sin remoto");
        let bare = f.base.join("origen.git");
        std::fs::create_dir_all(&bare).unwrap();
        run_git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        // Con el «\\?\» que pone Windows, git toma la ruta por un servidor.
        let for_git = |path: &Path| path.to_str().unwrap().trim_start_matches(r"\\?\").to_string();
        run_git(&f.root, &["remote", "add", "origin", &for_git(&bare)]);
        let pushed = f.call("git.push", json!({})).unwrap();
        assert!(!pushed["message"].as_str().unwrap().is_empty());
        assert_eq!(pushed["status"]["repos"][0]["upstream"], "origin/main");
        write(&f.root.join("local.txt"), "1\n");
        f.call("git.commit", json!({ "message": "solo local, con «comillas»", "all": true })).unwrap();
        let log = f.call("git.log", json!({ "limit": 10 })).unwrap();
        let commits = log["commits"].as_array().unwrap();
        assert_eq!((commits[0]["subject"].as_str(), commits[0]["pushed"].as_bool()), (Some("solo local, con «comillas»"), Some(false)));
        assert_eq!((commits[1]["subject"].as_str(), commits[1]["pushed"].as_bool()), (Some("inicio"), Some(true)));
        assert_eq!(commits[0]["author"], "Ana");
        assert!(commits[0]["atMs"].as_i64().unwrap() > 1_000_000_000_000);
        assert_eq!(f.status()["ahead"], 1);
        f.call("git.push", json!({})).unwrap();
        // Otro equipo sube algo: se trae avanzando.
        let clone = f.base.join("clon");
        run_git(&f.base, &["clone", "-q", &for_git(&bare), &for_git(&clone)]);
        configure(&clone);
        write(&clone.join("de-alla.txt"), "2\n");
        run_git(&clone, &["add", "-A"]);
        run_git(&clone, &["commit", "-q", "-m", "de allá"]);
        run_git(&clone, &["push", "-q"]);
        f.call("git.pull", json!({})).unwrap();
        assert!(f.root.join("de-alla.txt").exists());
        // Divergidos: ni el pull fusiona ni el push fuerza.
        write(&clone.join("de-alla.txt"), "3\n");
        run_git(&clone, &["commit", "-q", "-am", "allá otra vez"]);
        run_git(&clone, &["push", "-q"]);
        write(&f.root.join("local.txt"), "4\n");
        f.call("git.commit", json!({ "message": "aquí otra vez", "all": true })).unwrap();
        assert_eq!(f.code("git.push", json!({})), "failed");
        assert_eq!(f.code("git.pull", json!({})), "failed");
        assert_eq!(run_git(&bare, &["log", "-1", "--format=%s", "main"]), "allá otra vez");
        // Ni aunque el remoto esté configurado para forzar.
        run_git(&f.root, &["config", "remote.origin.push", "+refs/heads/main:refs/heads/main"]);
        assert_eq!(f.code("git.push", json!({})), "not_allowed");
        assert_eq!(run_git(&bare, &["log", "-1", "--format=%s", "main"]), "allá otra vez");
    }

    #[test]
    fn un_error_del_remoto_no_muestra_la_clave() {
        let f = Fixture::seeded("clave");
        run_git(&f.root, &["remote", "add", "origin", "https://ana:SUPERCLAVE@127.0.0.1:1/r.git"]);
        let error = f.call("git.push", json!({})).unwrap_err();
        assert_eq!(error.code, "failed");
        assert!(!error.message.contains("SUPERCLAVE"), "{}", error.message);
        run_git(&f.root, &["switch", "-q", "--detach"]);
        assert_eq!(f.code("git.push", json!({})), "failed");
        assert_eq!(f.status()["branch"], "HEAD");
    }

    #[cfg(unix)]
    #[test]
    fn lo_que_no_termina_se_corta_con_su_plazo() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 20 & sleep 20"]);
        let started = Instant::now();
        let error = exec(command, None, Duration::from_millis(200)).err().unwrap();
        assert_eq!(error.code, "timeout");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn una_diferencia_larga_se_pide_por_pedazos_sin_partir_letras() {
        assert_eq!(paginate("ñandú", 0, 100), ("ñandú", None));
        assert_eq!(paginate("ñandú", 0, 1), ("ñ", Some(2)));
        assert_eq!(paginate("ñandú", 2, 3), ("and", Some(5)));
        assert_eq!(paginate("ñandú", 99, 3), ("", None));
        let f = Fixture::seeded("paginas");
        let long = "línea con ñ\n".repeat(200);
        write(&f.root.join("largo.txt"), &long);
        f.status();
        let (mut text, mut offset, mut pages) = (String::new(), 0u64, 0);
        loop {
            let page = f.call("git.diff", json!({ "path": "largo.txt", "offset": offset, "limit": 301 })).unwrap();
            text.push_str(page["text"].as_str().unwrap());
            pages += 1;
            let Some(next) = page["next"].as_u64() else {
                assert_eq!(page["total"].as_u64().unwrap() as usize, text.len());
                break;
            };
            offset = next;
        }
        assert!(pages > 5);
        assert_eq!(text.matches("+línea con ñ").count(), 200);
        std::fs::write(f.root.join("foto.bin"), [0u8, 1, 2, 0, 3]).unwrap();
        assert_eq!(f.diff("foto.bin", false)["binary"], true);
    }

    #[test]
    fn un_worktree_ve_lo_suyo_y_el_proyecto_todas_sus_carpetas() {
        let f = fixture("carpetas");
        let other = f.base.join("otro");
        std::fs::create_dir_all(&other).unwrap();
        let folders = vec![f.root.clone(), other.clone()];
        assert_eq!(with_project(f.root.clone(), folders.clone()), [f.root.clone(), f.root.clone(), other.clone()]);
        std::fs::create_dir_all(f.base.join("worktree")).unwrap();
        assert_eq!(with_project(f.base.join("worktree"), folders), [f.base.join("worktree")]);
        // Cada repo una vez.
        assert_eq!(repos(&[f.root.clone(), f.root.clone(), other]).len(), 1);
    }
}
