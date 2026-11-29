//! El entorno de cada worktree: que el hijo pueda correr pruebas chicas sin
//! recompilar el mundo ni llenar el disco.
//!
//! El proyecto lo pide con `.atic/worktree.json` en la raíz del repo: `setup`
//! (comandos que corren en el worktree nuevo, con tiempo máximo), `link`/`copy`
//! (rutas ignoradas por git que se enlazan o copian desde el checkout
//! principal) y `env` (variables para el agente hijo, con `${WORKTREE}` y
//! `${REPO}`). Sin el archivo, solo se autodetecta Rust (`CARGO_TARGET_DIR`
//! compartido por repo); para lo demás solo se sugiere crear el archivo.
//!
//! `plan_env` lee y valida; `prepare` hace el trabajo (enlaces, copias y
//! comandos). Si algo falla o se pasa del tiempo, el hijo igual arranca: el
//! fallo queda en el log (`tracing`) y en su encargo. Nada sale del repo ni
//! del worktree (`worktrees::ensure_inside`).

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::worktrees;

/// El archivo opcional por proyecto, en la raíz del repo.
pub const CONFIG_FILE: &str = ".atic/worktree.json";
/// Tiempo máximo de cada comando de `setup` si el proyecto no dice otro (10 min).
pub const DEFAULT_SETUP_TIMEOUT_S: u64 = 600;
/// Lo más que mide un archivo para copiarlo cuando el symlink falla (1 MiB):
/// los directorios nunca se copian en ese caso.
pub const MAX_FALLBACK_COPY_BYTES: u64 = 1_048_576;
/// Cuántos caracteres de la salida de un comando van al resumen (va entera al log).
pub const MAX_TAIL_CHARS: usize = 2000;
/// Con más de estos worktrees activos de un mismo padre se avisa de RAM/disco.
pub const BUSY_WORKTREES: usize = 6;

/// Un comando de `setup`: o el texto directo (`"pnpm install"`) o con su
/// carpeta y su tiempo máximo (`{"run": "...", "cwd": ".", "timeout_s": 600}`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
enum SetupItem {
    Short(String),
    Full(SetupEntry),
}

/// Un comando de `setup` con sus ajustes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupEntry {
    run: String,
    #[serde(default = "default_cwd")]
    cwd: String,
    #[serde(default = "default_timeout")]
    timeout_s: u64,
}

fn default_cwd() -> String {
    ".".to_string()
}

fn default_timeout() -> u64 {
    DEFAULT_SETUP_TIMEOUT_S
}

/// El `.atic/worktree.json` tal cual: todo opcional, lo desconocido se
/// rechaza para pillar typos al tiro.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorktreeJson {
    #[serde(default)]
    setup: Vec<SetupItem>,
    #[serde(default)]
    link: Vec<String>,
    #[serde(default)]
    copy: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
}

/// Un comando de `setup` ya resuelto: sin shell (se parte en programa y
/// argumentos), con su carpeta dentro del worktree y su tiempo máximo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupCmd {
    /// El texto tal cual, para el log y los avisos.
    pub run: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

/// Un enlace o copia: de dónde (en el repo) a dónde (en el worktree), con el
/// nombre relativo para los avisos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPair {
    pub entry: String,
    pub from: PathBuf,
    pub to: PathBuf,
}

/// El entorno ya validado y resuelto, listo para `prepare`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvPlan {
    pub repo: PathBuf,
    pub worktree: PathBuf,
    pub setup: Vec<SetupCmd>,
    pub links: Vec<LinkPair>,
    pub copies: Vec<LinkPair>,
    /// Variables para el hijo, con `${WORKTREE}` y `${REPO}` ya cambiados.
    pub extra_env: Vec<(String, String)>,
    /// Avisos para el padre (sugerencias, autodetección…).
    pub notes: Vec<String>,
}

/// Lo que salió de preparar el worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvReport {
    /// Las variables del plan, para guardarlas en el hijo.
    pub extra_env: Vec<(String, String)>,
    /// ¿Corrieron bien todos los comandos de `setup` (o no había ninguno)?
    pub setup_ok: bool,
    /// Resumen para el padre (y el log).
    pub notes: Vec<String>,
    /// Vacío si todo bien; si no, «El preparado falló: …» para el encargo.
    pub child_note: String,
}

/// Si el repo es de confianza para correr su `setup`. Hoy siempre sí: es el
/// gancho para cuando toque distinguir un proyecto descargado de uno propio.
/// Se llama antes de ejecutar nada.
pub fn setup_is_trusted(_repo: &Path) -> bool {
    true
}

/// Dónde compila Rust el hijo: un directorio compartido por repositorio bajo
/// los datos de Atic (`<datos>/targets/<repo>-<hash>`), no uno por hijo (la
/// compilación pesada se hace una sola vez desde la integración; los hijos
/// solo corren pruebas chicas).
pub fn shared_target_dir(repo: &Path) -> Option<PathBuf> {
    let datos = crate::paths::atic_data_dir()?;
    let nombre = repo
        .file_name()
        .map(|nombre| nombre.to_string_lossy().into_owned())
        .filter(|nombre| !nombre.is_empty())
        .unwrap_or_else(|| "repo".to_string());
    Some(datos.join("targets").join(format!("{}-{}", worktrees::slug(&nombre), hash_corto(&repo.to_string_lossy()))))
}

/// Ocho hex del hash de un texto: para distinguir carpetas sin alargarlas.
fn hash_corto(texto: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut suma = std::collections::hash_map::DefaultHasher::new();
    texto.hash(&mut suma);
    format!("{:08x}", suma.finish() & 0xffff_ffff)
}

/// Cambia `${WORKTREE}` y `${REPO}` por las carpetas del hijo y del repo.
pub fn substitute(value: &str, repo: &Path, worktree: &Path) -> String {
    value.replace("${WORKTREE}", &worktree.display().to_string()).replace("${REPO}", &repo.display().to_string())
}

/// Lee y valida el `.atic/worktree.json` del repo (si existe) y suma la
/// autodetección. El archivo explícito siempre manda sobre la autodetección.
pub fn plan_env(repo: &Path, worktree: &Path) -> Result<EnvPlan, String> {
    let mut plan = EnvPlan { repo: repo.to_path_buf(), worktree: worktree.to_path_buf(), ..Default::default() };
    let path = repo.join(CONFIG_FILE);
    if path.is_file() {
        plan_from_file(&path, repo, worktree, &mut plan)?;
    } else {
        suggest_setup(repo, &mut plan);
    }
    autodetect_cargo(repo, &mut plan);
    Ok(plan)
}

/// Lo del archivo, validado y resuelto contra el repo y el worktree.
fn plan_from_file(path: &Path, repo: &Path, worktree: &Path, plan: &mut EnvPlan) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("no pude leer «{}»: {error}", path.display()))?;
    let conf: WorktreeJson = serde_json::from_str(&text).map_err(|error| format!("«{CONFIG_FILE}» no vale: {error}"))?;
    for (n, item) in conf.setup.iter().enumerate() {
        let (run, cwd_text, timeout_s) = match item {
            SetupItem::Short(run) => (run.clone(), ".".to_string(), DEFAULT_SETUP_TIMEOUT_S),
            SetupItem::Full(entry) => (entry.run.clone(), entry.cwd.clone(), entry.timeout_s),
        };
        if run.trim().is_empty() {
            return Err(format!("«{CONFIG_FILE}» trae un `setup[{n}]` vacío: escribe el comando o quítalo"));
        }
        let (program, args) =
            split_argv(&run).map_err(|error| format!("«{CONFIG_FILE}» trae un `setup[{n}]` que no entiendo: {error}"))?;
        let cwd = check_inside(&cwd_text, worktree, "el `cwd` del `setup`")
            .map_err(|error| format!("«{CONFIG_FILE}» `setup[{n}]`: {error}"))?;
        plan.setup.push(SetupCmd { run: run.trim().to_string(), program, args, cwd, timeout: Duration::from_secs(timeout_s.max(1)) });
    }
    for (n, entry) in conf.link.iter().enumerate() {
        let from =
            check_inside(entry, repo, "`link`").map_err(|error| format!("«{CONFIG_FILE}» `link[{n}]`: {error}"))?;
        let to =
            check_inside(entry, worktree, "`link`").map_err(|error| format!("«{CONFIG_FILE}» `link[{n}]`: {error}"))?;
        plan.links.push(LinkPair { entry: entry.trim().to_string(), from, to });
    }
    for (n, entry) in conf.copy.iter().enumerate() {
        let from =
            check_inside(entry, repo, "`copy`").map_err(|error| format!("«{CONFIG_FILE}» `copy[{n}]`: {error}"))?;
        let to =
            check_inside(entry, worktree, "`copy`").map_err(|error| format!("«{CONFIG_FILE}» `copy[{n}]`: {error}"))?;
        plan.copies.push(LinkPair { entry: entry.trim().to_string(), from, to });
    }
    let mut names: Vec<&String> = conf.env.keys().collect();
    names.sort();
    for name in names {
        check_env_name(name).map_err(|error| format!("«{CONFIG_FILE}» `env`: {error}"))?;
        check_env_value(&conf.env[name]).map_err(|error| format!("«{CONFIG_FILE}» `env`: {error}"))?;
        plan.extra_env.push((name.to_string(), substitute(&conf.env[name], repo, worktree)));
    }
    Ok(())
}

/// Sin archivo: para `package.json` (y otros) no se hace nada automático, solo
/// se sugiere crear el archivo en el mensaje al padre.
fn suggest_setup(repo: &Path, plan: &mut EnvPlan) {
    const MARCAS: &[(&str, &str)] = &[("package.json", "Node"), ("pyproject.toml", "Python"), ("go.mod", "Go")];
    for (marca, eco) in MARCAS {
        if repo.join(marca).is_file() {
            plan.notes.push(format!(
                "este repo parece de {eco} y no trae `{CONFIG_FILE}`: si el hijo necesita dependencias o un `.env`, crea uno con `link`/`copy`/`setup` (ver «Entorno de cada worktree» en docs/DELEGACION_SUBAGENTES.md)"
            ));
            return;
        }
    }
}

/// Solo Rust se autodetecta: `CARGO_TARGET_DIR` compartido por repo. Lo
/// explícito en el archivo siempre gana.
fn autodetect_cargo(repo: &Path, plan: &mut EnvPlan) {
    if plan.extra_env.iter().any(|(name, _)| name.eq_ignore_ascii_case("CARGO_TARGET_DIR")) {
        return;
    }
    if !repo.join("Cargo.toml").is_file() {
        return;
    }
    let Some(dir) = shared_target_dir(repo) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    plan.notes.push(format!(
        "repo Rust: el hijo compila en `CARGO_TARGET_DIR` compartido («{}», un directorio por repo)",
        dir.display()
    ));
    plan.extra_env.push(("CARGO_TARGET_DIR".to_string(), dir.display().to_string()));
}

/// La ruta relativa, sin salirse de `base`: ni absoluta, ni con `..`, ni
/// escapando por enlaces. Lo demás lo garantiza `ensure_inside`.
fn check_inside(entry: &str, base: &Path, que: &str) -> Result<PathBuf, String> {
    let rel = Path::new(entry.trim());
    if entry.trim().is_empty() {
        return Err(format!("{que} trae una ruta vacía: quítala o escribe la ruta relativa"));
    }
    if rel.is_absolute() {
        return Err(format!("{que} trae una ruta absoluta («{}»): usa rutas relativas", entry.trim()));
    }
    if rel.components().any(|parte| matches!(parte, Component::ParentDir)) {
        return Err(format!("{que} trae «..» («{}»): la ruta no puede salir del repo ni del worktree", entry.trim()));
    }
    worktrees::ensure_inside(base, &base.join(rel)).map_err(|error| error.to_string())
}

/// `Command::env` se asusta (panic) con `=` o NUL en el nombre o NUL en el
/// valor: se rechazan con un error claro antes.
fn check_env_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("trae una variable sin nombre: quítala o nómbrala".to_string());
    }
    if name.contains('=') || name.contains('\0') {
        return Err(format!("el nombre «{name}» no vale como variable de entorno"));
    }
    Ok(())
}

fn check_env_value(value: &str) -> Result<(), String> {
    if value.contains('\0') {
        return Err("un valor trae un NUL: quítalo".to_string());
    }
    Ok(())
}

/// Parte `run` en programa y argumentos, sin shell (sin pipes ni
/// redirecciones): espacios separan, comillas simples o dobles agrupan.
fn split_argv(run: &str) -> Result<(String, Vec<String>), String> {
    let mut parts = Vec::new();
    let mut actual = String::new();
    let mut comilla: Option<char> = None;
    let mut algo = false;
    for letra in run.chars() {
        match comilla {
            Some(cierre) => {
                if letra == cierre {
                    comilla = None;
                } else {
                    actual.push(letra);
                }
                algo = true;
            }
            None => {
                if letra == '\'' || letra == '"' {
                    comilla = Some(letra);
                    algo = true;
                } else if letra.is_whitespace() {
                    if algo {
                        parts.push(std::mem::take(&mut actual));
                        algo = false;
                    }
                } else {
                    actual.push(letra);
                    algo = true;
                }
            }
        }
    }
    if comilla.is_some() {
        return Err("tiene comillas sin cerrar".to_string());
    }
    if algo {
        parts.push(actual);
    }
    if parts.is_empty() {
        return Err("está vacío".to_string());
    }
    let program = parts.remove(0);
    Ok((program, parts))
}

/// Hace los enlaces, copias y comandos del plan. Nunca falla hacia fuera: lo
/// que no sale queda en el reporte y el hijo igual arranca.
pub fn prepare(worktree: &Path, plan: &EnvPlan) -> EnvReport {
    let mut report = EnvReport { extra_env: plan.extra_env.clone(), setup_ok: true, ..Default::default() };
    let mut problemas: Vec<String> = Vec::new();
    for pair in &plan.links {
        match make_link(pair) {
            Ok(note) => report.notes.push(note),
            Err(error) => {
                problemas.push(error.clone());
                report.notes.push(error);
            }
        }
    }
    for pair in &plan.copies {
        match make_copy(pair) {
            Ok(note) => report.notes.push(note),
            Err(error) => {
                problemas.push(error.clone());
                report.notes.push(error);
            }
        }
    }
    if !plan.setup.is_empty() {
        if !setup_is_trusted(&plan.repo) {
            let note = "el repo no es de confianza todavía: no corro su `setup`".to_string();
            report.setup_ok = false;
            problemas.push(note.clone());
            report.notes.push(note);
        } else {
            for cmd in &plan.setup {
                tracing::info!("atic code: setup del worktree «{}»: `{}` en «{}»", worktree.display(), cmd.run, cmd.cwd.display());
                match run_timeout(&cmd.program, &cmd.args, &cmd.cwd, &plan.extra_env, cmd.timeout) {
                    Ok(_) => report.notes.push(format!("setup `{}` listo", cmd.run)),
                    Err(error) => {
                        let msg = format!("setup `{}`: {}", cmd.run, error);
                        tracing::warn!("atic code: setup del worktree «{}» falló: {msg}", worktree.display());
                        report.setup_ok = false;
                        problemas.push(msg.clone());
                        report.notes.push(msg);
                    }
                }
            }
        }
    }
    if !problemas.is_empty() {
        let mut resumen = problemas.join("; ");
        if resumen.chars().count() > 500 {
            resumen = resumen.chars().take(500).collect::<String>() + "…";
        }
        report.child_note = format!("El preparado falló: {resumen}");
    }
    report
}

/// Enlaza `from` (repo) en `to` (worktree). Sin symlink si el destino ya
/// existe; si el symlink falla (típico: Windows sin permiso), los archivos
/// chicos se copian y los directorios nunca.
fn make_link(pair: &LinkPair) -> Result<String, String> {
    if std::fs::symlink_metadata(&pair.from).is_err() {
        return Ok(format!("`{}` no está en el repo: se salta el enlace", pair.entry));
    }
    if std::fs::symlink_metadata(&pair.to).is_ok() {
        return Ok(format!("`{}` ya existe en el worktree: se deja como está", pair.entry));
    }
    if let Some(padre) = pair.to.parent() {
        if !padre.as_os_str().is_empty() {
            std::fs::create_dir_all(padre).map_err(|error| format!("no pude crear «{}»: {error}", padre.display()))?;
        }
    }
    match symlink(&pair.from, &pair.to) {
        Ok(()) => Ok(format!("enlazado `{}` desde el checkout principal", pair.entry)),
        Err(error) => {
            if pair.from.is_file() && pair.from.metadata().map(|info| info.len()).unwrap_or(u64::MAX) <= MAX_FALLBACK_COPY_BYTES
            {
                std::fs::copy(&pair.from, &pair.to)
                    .map_err(|copia| format!("`{}`: ni enlazar ({error}) ni copiar ({copia})", pair.entry))?;
                return Ok(format!("`{}` copiado (sin symlink: {error})", pair.entry));
            }
            Err(format!("no pude enlazar `{}`: {error}", pair.entry))
        }
    }
}

#[cfg(unix)]
fn symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}

#[cfg(windows)]
fn symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() { std::os::windows::fs::symlink_dir(from, to) } else { std::os::windows::fs::symlink_file(from, to) }
}

/// Copia `from` (repo) en `to` (worktree): archivos o carpetas enteras. Sin
/// pisar lo que ya existe; si el origen no está, se salta con aviso.
fn make_copy(pair: &LinkPair) -> Result<String, String> {
    if std::fs::symlink_metadata(&pair.from).is_err() {
        return Ok(format!("`{}` no está en el repo: se salta la copia", pair.entry));
    }
    if std::fs::symlink_metadata(&pair.to).is_ok() {
        return Ok(format!("`{}` ya existe en el worktree: se deja como está", pair.entry));
    }
    if let Some(padre) = pair.to.parent() {
        if !padre.as_os_str().is_empty() {
            std::fs::create_dir_all(padre).map_err(|error| format!("no pude crear «{}»: {error}", padre.display()))?;
        }
    }
    if pair.from.is_dir() {
        let cuantos = copy_dir(&pair.from, &pair.to).map_err(|error| format!("no pude copiar `{}`: {error}", pair.entry))?;
        let archivos = if cuantos == 1 { "1 archivo".to_string() } else { format!("{cuantos} archivos") };
        Ok(format!("copiada la carpeta `{}` ({archivos})", pair.entry))
    } else {
        std::fs::copy(&pair.from, &pair.to).map_err(|error| format!("no pude copiar `{}`: {error}", pair.entry))?;
        Ok(format!("copiado `{}`", pair.entry))
    }
}

/// Copia una carpeta entera (con sus subcarpetas): devuelve cuántos archivos copió.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<u64> {
    std::fs::create_dir_all(to)?;
    let mut cuantos = 0;
    for entrada in std::fs::read_dir(from)? {
        let entrada = entrada?;
        let (origen, destino) = (entrada.path(), to.join(entrada.file_name()));
        if entrada.file_type()?.is_dir() {
            cuantos += copy_dir(&origen, &destino)?;
        } else {
            std::fs::copy(&origen, &destino)?;
            cuantos += 1;
        }
    }
    Ok(cuantos)
}

/// Corre el programa sin shell, con la salida a un log temporal (para no
/// bloquear el tubo con salidas largas), y lo corta si se pasa del tiempo.
/// Devuelve la cola de la salida; si falla, el motivo con esa cola.
fn run_timeout(program: &str, args: &[String], cwd: &Path, env: &[(String, String)], timeout: Duration) -> Result<String, String> {
    static LOG_N: AtomicU64 = AtomicU64::new(0);
    let log_path =
        std::env::temp_dir().join(format!("atic-setup-{}-{}.log", std::process::id(), LOG_N.fetch_add(1, Ordering::Relaxed)));
    let log = std::fs::File::create(&log_path).map_err(|error| format!("no pude crear el log temporal: {error}"))?;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .envs(env.iter().map(|(name, value)| (name.as_str(), value.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log.try_clone().map_err(|error| format!("no pude abrir el log temporal: {error}"))?))
        .stderr(std::process::Stdio::from(log));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut hijo = cmd.spawn().map_err(|error| format!("no pude lanzar «{program}»: {error}"))?;
    let inicio = Instant::now();
    loop {
        match hijo.try_wait().map_err(|error| format!("«{program}» dio un error raro: {error}"))? {
            Some(estado) => {
                let cola = read_tail(&log_path, MAX_TAIL_CHARS);
                let _ = std::fs::remove_file(&log_path);
                if estado.success() {
                    return Ok(cola);
                }
                return Err(con_cola(format!("terminó con {estado}"), &cola));
            }
            None => {
                if inicio.elapsed() >= timeout {
                    let _ = hijo.kill();
                    let _ = hijo.wait();
                    let cola = read_tail(&log_path, MAX_TAIL_CHARS);
                    let _ = std::fs::remove_file(&log_path);
                    return Err(con_cola(format!("se pasó del tiempo (más de {} s)", timeout.as_secs()), &cola));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// La cola de un log (o vacía si no se puede leer): lo último para el reporte.
fn read_tail(path: &Path, max_chars: usize) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let texto = String::from_utf8_lossy(&bytes).trim().to_string();
    if texto.chars().count() <= max_chars {
        return texto;
    }
    texto.chars().skip(texto.chars().count() - max_chars).collect()
}

/// El motivo con la cola de la salida, si trae algo.
fn con_cola(motivo: String, cola: &str) -> String {
    if cola.trim().is_empty() { motivo } else { format!("{motivo}; salida: {cola}") }
}

/// Aviso de recursos para el resultado de `atic_delegate`: con más de
/// `BUSY_WORKTREES` worktrees activos del mismo padre, RAM y disco. Sobre el
/// tope no se permite (`MAX_SUBAGENT_LIMIT`, que ya limita en otro lado).
pub fn resource_note(active: usize) -> Option<String> {
    if active <= BUSY_WORKTREES {
        return None;
    }
    Some(format!(
        "tienes {active} subagentes con worktree a la vez (el tope es {}): cada uno usa disco y RAM; evita compilar la app completa en ellos y haz la compilación pesada una sola vez desde la rama de integración",
        super::config::MAX_SUBAGENT_LIMIT
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SIGUIENTE: AtomicU64 = AtomicU64::new(0);

    /// Una carpeta temporal única (repo y worktree los arma cada test).
    fn temporal(nombre: &str) -> PathBuf {
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("atic-wtenv-{nombre}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Un repo y un worktree vacíos ya creados.
    fn base(nombre: &str) -> (PathBuf, PathBuf) {
        let root = temporal(nombre);
        let (repo, wt) = (root.join("repo"), root.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        (repo, wt)
    }

    fn archivo_valido() -> &'static str {
        r#"{
          "setup": ["pnpm install --frozen-lockfile", {"run": "cargo test -p core", "cwd": ".", "timeout_s": 0}],
          "link": ["node_modules", ".env"],
          "copy": [".env.local"],
          "env": {"SALIDA": "${WORKTREE}/dist", "RAIZ": "${REPO}"}
        }"#
    }

    #[test]
    fn el_archivo_valido_se_lee_y_se_resuelve() {
        let (repo, wt) = base("valido");
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), archivo_valido()).unwrap();
        let plan = plan_env(&repo, &wt).expect("el archivo válido vale");
        assert_eq!(plan.setup.len(), 2);
        assert_eq!(plan.setup[0].program, "pnpm");
        assert_eq!(plan.setup[0].args, vec!["install".to_string(), "--frozen-lockfile".to_string()]);
        assert_eq!(plan.setup[0].run, "pnpm install --frozen-lockfile");
        assert_eq!(plan.setup[0].timeout, Duration::from_secs(DEFAULT_SETUP_TIMEOUT_S));
        assert_eq!(plan.setup[1].program, "cargo");
        // `timeout_s: 0` vale 1 s, no cero (si no, cortaría al tiro).
        assert_eq!(plan.setup[1].timeout, Duration::from_secs(1));
        assert_eq!(plan.setup[0].cwd, std::fs::canonicalize(&wt).unwrap());
        assert_eq!(plan.links.len(), 2);
        assert_eq!(plan.links[0].entry, "node_modules");
        assert_eq!(plan.links[0].to.file_name().unwrap(), "node_modules");
        assert_eq!(plan.copies.len(), 1);
        assert_eq!(plan.copies[0].entry, ".env.local");
        assert_eq!(
            plan.extra_env,
            vec![
                ("RAIZ".to_string(), repo.display().to_string()),
                ("SALIDA".to_string(), format!("{}/dist", wt.display())),
            ]
        );
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn el_archivo_invalido_da_error_claro() {
        let (repo, wt) = base("invalido");
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        // Ni siquiera JSON.
        std::fs::write(repo.join(CONFIG_FILE), "{esto no es json").unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains(CONFIG_FILE));
        // Un tipo que no corresponde.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": [42]}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains(CONFIG_FILE));
        // Un campo desconocido (typo) se rechaza.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setpu": []}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains(CONFIG_FILE));
        // Un comando sin `run` no vale.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": [{"cwd": "."}]}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains(CONFIG_FILE));
        // Comillas sin cerrar tampoco.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": ["echo \"hola]}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains(CONFIG_FILE));
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn las_rutas_que_salen_se_rechazan() {
        let (repo, wt) = base("salida");
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        for (campo, entrada) in
            [("link", "../fuera"), ("link", "/absoluta"), ("copy", "a/../../b"), ("link", "")]
        {
            std::fs::write(repo.join(CONFIG_FILE), format!(r#"{{"{campo}": ["{entrada}"]}}"#)).unwrap();
            let error = plan_env(&repo, &wt).unwrap_err();
            assert!(error.contains(CONFIG_FILE), "{campo}/{entrada}: {error}");
        }
        // El `cwd` del setup tampoco puede salir.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": [{"run": "make", "cwd": ".."}]}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains(".."));
        // Ni el comando vacío.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": ["   "]}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains("vacío"));
        // Ni nombres de variable que harían panic en `Command::env`.
        std::fs::write(repo.join(CONFIG_FILE), r#"{"env": {"A=B": "x"}}"#).unwrap();
        assert!(plan_env(&repo, &wt).unwrap_err().contains("A=B"));
        std::fs::write(repo.join(CONFIG_FILE), r#"{"env": {"": "x"}}"#).unwrap();
        assert!(plan_env(&repo, &wt).is_err());
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn el_link_que_ya_existe_se_deja() {
        let (repo, wt) = base("existe");
        std::fs::create_dir_all(repo.join("node_modules")).unwrap();
        std::fs::write(repo.join("node_modules").join("a.js"), "del repo").unwrap();
        // El worktree ya trae algo con ese nombre: no se pisa.
        std::fs::create_dir_all(wt.join("node_modules")).unwrap();
        std::fs::write(wt.join("node_modules").join("a.js"), "del hijo").unwrap();
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), r#"{"link": ["node_modules"]}"#).unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        let report = prepare(&wt, &plan);
        assert!(report.setup_ok);
        assert!(report.child_note.is_empty());
        assert!(report.notes.iter().any(|note| note.contains("ya existe")), "{:?}", report.notes);
        assert_eq!(std::fs::read_to_string(wt.join("node_modules").join("a.js")).unwrap(), "del hijo");
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn el_link_y_la_copia_hacen_su_trabajo() {
        let (repo, wt) = base("copia");
        std::fs::write(repo.join(".env"), "SECRETO=1\n").unwrap();
        std::fs::create_dir_all(repo.join("datos")).unwrap();
        std::fs::write(repo.join("datos").join("a.txt"), "a").unwrap();
        std::fs::write(repo.join("datos").join("b.txt"), "b").unwrap();
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), r#"{"link": [".env", "falta"], "copy": ["datos", "falta-tambien"]}"#).unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        let report = prepare(&wt, &plan);
        assert!(report.setup_ok, "{report:?}");
        assert!(report.child_note.is_empty());
        // El enlace lleva al contenido del repo (o es su copia si no hubo symlink).
        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), "SECRETO=1\n");
        assert_eq!(std::fs::read_to_string(wt.join("datos").join("a.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(wt.join("datos").join("b.txt")).unwrap(), "b");
        // Lo que no está en el repo se salta con aviso, sin fallar.
        assert!(report.notes.iter().any(|note| note.contains("falta") && note.contains("se salta")), "{:?}", report.notes);
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn la_autodeteccion_de_cargo_es_compartida() {
        let (repo, wt) = base("cargo");
        std::fs::write(repo.join("Cargo.toml"), "[package]\n").unwrap();
        let plan = plan_env(&repo, &wt).expect("sin archivo igual hay plan");
        assert_eq!(plan.setup.len(), 0);
        let dir = plan
            .extra_env
            .iter()
            .find(|(name, _)| name == "CARGO_TARGET_DIR")
            .map(|(_, value)| value.clone())
            .expect("autodetecta Cargo");
        let datos = crate::paths::atic_data_dir().expect("datos en tests");
        assert!(PathBuf::from(&dir).starts_with(datos.join("targets")), "{dir}");
        assert!(PathBuf::from(&dir).is_dir(), "se crea la carpeta compartida");
        // Determinista: el mismo repo da el mismo directorio.
        let otra = shared_target_dir(&repo).expect("dir");
        assert_eq!(PathBuf::from(&dir), otra);
        // Lo explícito manda: no se duplica.
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), r#"{"env": {"CARGO_TARGET_DIR": "/tmp/mio"}}"#).unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        assert_eq!(plan.extra_env, vec![("CARGO_TARGET_DIR".to_string(), "/tmp/mio".to_string())]);
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn sin_cargo_ni_archivo_solo_se_sugiere() {
        let (repo, wt) = base("sugerir");
        std::fs::write(repo.join("package.json"), "{}\n").unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        assert!(plan.extra_env.is_empty(), "nada automático: {:?}", plan.extra_env);
        assert!(plan.notes.iter().any(|note| note.contains(CONFIG_FILE)), "{:?}", plan.notes);
        // Sin marcas conocidas, ni siquiera eso.
        std::fs::remove_file(repo.join("package.json")).unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn el_setup_que_falla_no_bloquea() {
        let (repo, wt) = base("falla");
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": ["este-programa-no-existe-atic --version"]}"#).unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        let report = prepare(&wt, &plan);
        assert!(!report.setup_ok);
        assert!(report.child_note.contains("preparado falló"), "{}", report.child_note);
        assert!(report.child_note.contains("este-programa-no-existe-atic"), "{}", report.child_note);
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[cfg(unix)]
    #[test]
    fn el_setup_que_tarda_se_corta() {
        let (repo, wt) = base("lento");
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(CONFIG_FILE), r#"{"setup": [{"run": "sleep 30", "timeout_s": 1}]}"#).unwrap();
        let plan = plan_env(&repo, &wt).expect("vale");
        assert_eq!(plan.setup[0].timeout, Duration::from_secs(1));
        let report = prepare(&wt, &plan);
        assert!(!report.setup_ok, "{report:?}");
        assert!(report.child_note.contains("se pasó del tiempo"), "{}", report.child_note);
        let _ = std::fs::remove_dir_all(root_de(&repo));
    }

    #[test]
    fn el_aviso_de_recursos_solo_con_muchos() {
        assert_eq!(resource_note(0), None);
        assert_eq!(resource_note(BUSY_WORKTREES), None);
        let aviso = resource_note(BUSY_WORKTREES + 1).expect("con más de 6 se avisa");
        assert!(aviso.contains("7"), "{aviso}");
        assert!(aviso.contains(&super::super::config::MAX_SUBAGENT_LIMIT.to_string()), "{aviso}");
        assert!(resource_note(super::super::config::MAX_SUBAGENT_LIMIT).is_some());
    }

    #[test]
    fn el_sustituir_cambia_worktree_y_repo() {
        let repo = PathBuf::from("/r");
        let wt = PathBuf::from("/d/wt");
        assert_eq!(substitute("${WORKTREE}/x:${REPO}/y", &repo, &wt), "/d/wt/x:/r/y");
        assert_eq!(substitute("sin nada", &repo, &wt), "sin nada");
    }

    #[test]
    fn hoy_todo_repo_es_de_confianza() {
        assert!(setup_is_trusted(Path::new("/cualquier/repo")));
    }

    #[test]
    fn el_partir_respeta_comillas() {
        assert_eq!(split_argv("pnpm install --frozen-lockfile").unwrap(), ("pnpm".to_string(), vec!["install".to_string(), "--frozen-lockfile".to_string()]));
        assert_eq!(
            split_argv(r#"prog "un arg" 'otro arg'"#).unwrap(),
            ("prog".to_string(), vec!["un arg".to_string(), "otro arg".to_string()])
        );
        assert!(split_argv("   ").is_err());
        assert!(split_argv("\"sin cerrar").is_err());
    }

    /// La raíz del temporal (`base` devuelve repo y worktree; esto es su padre).
    fn root_de(repo: &Path) -> PathBuf {
        repo.parent().map(Path::to_path_buf).unwrap_or_else(|| repo.to_path_buf())
    }
}
