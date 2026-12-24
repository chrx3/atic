//! El worktree de cada subagente: que cada hijo de Atic Code trabaje en su
//! propia rama y su propia carpeta, sin pisar a los demás.
//!
//! Es decisión y git, sin GPUI: `create_child` (`delegate.rs`) la llama antes
//! de abrir al hijo (en segundo plano: crear un worktree puede tardar) y al
//! terminar (`finish_child`, con su commit de seguridad) y al cerrar
//! (`cleanup_child`, conservador). La fusión de las ramas es de otra fase:
//! aquí solo se guarda cómo integrar.
//!
//! Los worktrees viven fuera del repo, bajo los datos de Atic:
//! `<datos>/worktrees/<repo>-<hash>/<hijo>/`. En pruebas `atic_data_dir`
//! apunta a un temporal: nunca se tocan los datos reales del usuario.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use super::commit_guard::{self, Motivo};
use super::worktree_siblings;
use super::worktrees;

/// Un candado por repo para lo que quita, recrea o fusiona sus worktrees: todo eso corre en
/// segundo plano, y dos operaciones a la vez se pisarían (un cierre mientras se integra). No es
/// reentrante y puede esperar lo que dure una fusión: nunca lo tomes en el hilo de la interfaz.
pub fn repo_lock(repo: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    let key = worktrees::canonical(repo).unwrap_or_else(|_| repo.to_path_buf());
    LOCKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(key).or_default().clone()
}

/// Aislamiento pedido con `isolation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// Su propio worktree y su propia rama.
    Worktree,
    /// La carpeta del padre, sin aislar.
    Shared,
}

impl Isolation {
    /// `worktree` o `shared`, en cualquier caja; lo demás no vale.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "worktree" => Some(Isolation::Worktree),
            "shared" => Some(Isolation::Shared),
            _ => None,
        }
    }
}

/// Integración pedida con `integrate`. La fusión es de otra fase: aquí solo se
/// guarda lo pedido para que esa fase sepa qué hacer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Integrate {
    #[default]
    Manual,
    Auto,
}

impl Integrate {
    /// `manual` o `auto`, en cualquier caja; lo demás no vale.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "manual" => Some(Integrate::Manual),
            "auto" => Some(Integrate::Auto),
            _ => None,
        }
    }
}

/// El worktree y la rama de un hijo aislado, como se guarda en su `Delegation`
/// (y en su `tag` para sobrevivir a que se reinicie la pill).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildWorktree {
    /// La raíz del repo del padre (el worktree principal).
    pub repo_root: PathBuf,
    /// Dónde trabaja el hijo: bajo la carpeta administrada.
    pub path: PathBuf,
    /// Su rama (`atic/<padre>/<hijo>-<tema>`).
    pub branch: String,
    /// El commit del padre del que partió (su base para el estado y la fusión).
    pub base_commit: String,
    /// Las rutas que el padre declaró para él (`owns`).
    #[serde(default)]
    pub owns: Vec<String>,
    /// Conservar el worktree al cerrar, sin tocarlo.
    #[serde(default)]
    pub keep: bool,
    /// Cómo integrar su rama cuando otra fase fusione.
    #[serde(default)]
    pub integrate: Integrate,
    /// Variables del entorno preparado (`.atic/worktree.json` o `CARGO_TARGET_DIR`
    /// autodetectado): viajan en el servidor MCP del hijo y, cuando se manden en
    /// `params["env"]`, en su proceso.
    #[serde(default)]
    pub env_extra: Vec<(String, String)>,
    /// Si el preparado falló o se pasó del tiempo: el resumen que lleva su encargo.
    #[serde(default)]
    pub setup_note: String,
    /// Los comandos de `setup` que quedaron sin ejecutar por falta de
    /// aprobación: la tarjeta los muestra con su botón de aprobar.
    #[serde(default)]
    pub setup_skipped: Vec<String>,
}

/// Lo validado del cuerpo de `/v1/delegate` (y `/v1/spawn`) sobre el
/// aislamiento: `delegate.rs` lo saca del pedido antes de crear nada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolateOpts {
    pub isolation: Option<Isolation>,
    pub owns: Vec<String>,
    pub base: Option<String>,
    pub keep: bool,
    pub integrate: Integrate,
}

/// ¿Este rol aísla por defecto? Implementar (y `general` o sin rol) trabaja en
/// su worktree si la carpeta es un repo git; investigar, revisar, diseñar y
/// probar comparten la del padre en solo lectura. Lo explícito siempre manda
/// (lo decide `delegate.rs`).
pub fn edits_by_default(role: Option<&str>) -> bool {
    match role.map(str::trim).unwrap_or_default().to_lowercase().as_str() {
        "" | "general" => true,
        "implementation" | "implement" | "implementer" | "implementación" | "implementacion" => true,
        _ => false,
    }
}

/// La carpeta administrada: `<datos de Atic>/worktrees`. En pruebas es un
/// temporal (`atic_data_dir` lo garantiza): nunca los datos reales.
pub fn managed_root() -> Option<PathBuf> {
    crate::paths::atic_data_dir().map(|datos| datos.join("worktrees"))
}

/// Dónde vive el worktree del hijo: `<repo>-<hash>/<hijo>/` bajo la carpeta
/// administrada. El hash corto distingue dos repos con el mismo nombre.
pub fn worktree_dir(repo_root: &Path, child_key: &str) -> Option<PathBuf> {
    let managed = managed_root()?;
    let nombre = repo_root
        .file_name()
        .map(|nombre| nombre.to_string_lossy().into_owned())
        .filter(|nombre| !nombre.is_empty())
        .unwrap_or_else(|| "repo".to_string());
    Some(managed.join(format!("{}-{}", worktrees::slug(&nombre), hash_corto(&repo_root.to_string_lossy()))).join(child_key))
}

/// El archivo que dice de qué repo son los worktrees de su carpeta: del nombre no se puede volver a
/// la ruta, y sin él las ramas guardadas de un repo sin worktrees no se encontrarían.
const NOTA_REPO: &str = ".repo";

/// Anota junto al worktree a qué repo pertenece. Si no se puede, solo queda en el log.
pub(super) fn anotar_repo(worktree: &Path, repo: &Path) {
    let Some(nota) = worktree_siblings::repo_folder(worktree).map(|carpeta| carpeta.join(NOTA_REPO)) else {
        return;
    };
    let texto = repo.to_string_lossy();
    if std::fs::read_to_string(&nota).is_ok_and(|actual| actual == texto) {
        return;
    }
    if let Err(error) = std::fs::write(&nota, texto.as_bytes()) {
        tracing::warn!("atic code: no pude anotar el repo en «{}»: {error}", nota.display());
    }
}

/// El repo anotado en una carpeta administrada, si sigue en su lugar.
pub(super) fn repo_anotado(carpeta: &Path) -> Option<PathBuf> {
    let repo = PathBuf::from(std::fs::read_to_string(carpeta.join(NOTA_REPO)).ok()?);
    repo.is_dir().then_some(repo)
}

/// Ocho hex del hash de un texto: para distinguir carpetas sin alargarlas.
fn hash_corto(texto: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut suma = std::collections::hash_map::DefaultHasher::new();
    texto.hash(&mut suma);
    format!("{:08x}", suma.finish() & 0xffff_ffff)
}

/// Acorta `dir` si pasa de `limite` caracteres: cambia su última parte por el
/// hash corto de esa parte (y si sigue largo, también la del repo). Siempre
/// bajo la misma carpeta administrada. Pura, para probarla sin disco.
pub fn fit_path_len(dir: &Path, limite: usize) -> PathBuf {
    if dir.to_string_lossy().chars().count() <= limite {
        return dir.to_path_buf();
    }
    let Some(padre) = dir.parent() else {
        return PathBuf::from(hash_corto(&dir.to_string_lossy()));
    };
    let ultimo = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| hash_corto(&dir.to_string_lossy()));
    let corto = padre.join(hash_corto(&ultimo));
    if corto.to_string_lossy().chars().count() <= limite {
        return corto;
    }
    let Some(abuelo) = padre.parent() else {
        return corto;
    };
    let nombre_repo = padre.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    abuelo.join(format!("r-{}", hash_corto(&nombre_repo))).join(hash_corto(&ultimo))
}

/// La ruta resuelta, si cuelga de la carpeta administrada; si no, el motivo en
/// español. Todo lo que se crea o se borra pasa por aquí.
pub fn ensure_managed(path: &Path) -> Result<PathBuf, String> {
    let Some(base) = managed_root() else {
        return Err("no encontré la carpeta de datos de Atic".to_string());
    };
    worktrees::ensure_inside(&base, path).map_err(|error| error.to_string())
}

/// Los KB libres que dice `df -k` (su columna «Available»: la 4ª de la segunda
/// línea). Pura, para probarla sin disco.
pub fn parse_df_disponible_kb(salida: &str) -> Option<u64> {
    let mut lineas = salida.lines();
    lineas.next()?;
    let datos = lineas.next()?;
    let campos: Vec<&str> = datos.split_whitespace().collect();
    if campos.len() < 4 {
        return None;
    }
    campos[3].parse().ok()
}

/// KB libres en `carpeta` (macOS/Linux con `df -k`; en Windows sin comprobar).
/// Si `df` falla, `None`: nunca bloquea la creación del worktree.
pub fn espacio_libre_kb(carpeta: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        let _ = carpeta;
        None
    }
    #[cfg(not(windows))]
    {
        let salida = std::process::Command::new("df").arg("-k").arg(carpeta).output().ok()?;
        if !salida.status.success() {
            return None;
        }
        parse_df_disponible_kb(&String::from_utf8_lossy(&salida.stdout))
    }
}

/// Sin espacios ni `./` ni barras o globs de sobra, para comparar rutas.
fn canon_own(texto: &str) -> String {
    let mut ruta = texto.trim().replace('\\', "/");
    if let Some(sin_punto) = ruta.strip_prefix("./") {
        ruta = sin_punto.to_string();
    }
    while ruta.ends_with('/') || ruta.ends_with('*') {
        ruta.pop();
    }
    while ruta.ends_with('/') {
        ruta.pop();
    }
    ruta
}

/// ¿Un glob o ruta contiene a la otra o es contenida? Los `*` valen como «lo
/// que cuelgue de aquí» (se comparan los prefijos hasta el primer `*`). Es
/// heurístico y conservador: ante la duda avisa, nunca bloquea.
fn paths_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (canon_own(a), canon_own(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (con_glob_a, con_glob_b) = (a.contains('*'), b.contains('*'));
    let hasta_glob = |ruta: &str| ruta.split('*').next().unwrap_or("").trim_end_matches('/').to_string();
    let (a, b) = (hasta_glob(&a), hasta_glob(&b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    // Un glob (`git*.rs`) cubre todo lo que empieza con su prefijo, aunque no sea una carpeta.
    a == b
        || a.starts_with(&format!("{b}/"))
        || b.starts_with(&format!("{a}/"))
        || (con_glob_a && b.starts_with(&a))
        || (con_glob_b && a.starts_with(&b))
}

/// Avisos de `owns` solapados con los hermanos vivos del mismo padre: no se
/// bloquea, pero el padre coordina (o la fusión duele después).
pub fn overlap_notes(owns: &[String], siblings: &[(String, Vec<String>)]) -> Vec<String> {
    let mut notes = Vec::new();
    for (sibling, sibling_owns) in siblings {
        let mut clash: Vec<&str> = Vec::new();
        for own in owns {
            if sibling_owns.iter().any(|other| paths_overlap(own, other)) {
                clash.push(own.as_str());
            }
        }
        clash.sort_unstable();
        clash.dedup();
        if clash.is_empty() {
            continue;
        }
        let list = if clash.len() <= 3 {
            clash.join(", ")
        } else {
            format!("{}, {} y {} más", clash[0], clash[1], clash.len() - 2)
        };
        notes.push(format!("aviso: {sibling} también declara {list}: coordinen para no fusionar con conflictos"));
    }
    notes
}

/// Lo que se necesita para abrirle su worktree, ya validado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeRequest {
    /// Dónde trabaja el padre (se parte de su HEAD, no de sus cambios).
    pub parent_cwd: PathBuf,
    /// La clave del padre (para el nombre de la rama).
    pub parent_key: String,
    /// La clave ya reservada del hijo (su carpeta bajo la administrada).
    pub child_key: String,
    /// Las primeras palabras del encargo (para la rama).
    pub label: String,
    /// El nombre que le puso quien delega, para reconocer el trabajo después; vacío si no trajo.
    pub title: String,
    /// El título de la conversación que lo delegó; vacío si no se sabe.
    pub from: String,
    /// Rama o commit de partida; sin valor, el HEAD actual del padre.
    pub base: Option<String>,
    pub owns: Vec<String>,
    pub keep: bool,
    pub integrate: Integrate,
    /// Vino `isolation: "worktree"` explícito: sin repo es error, no repliegue.
    pub explicit_worktree: bool,
}

/// El worktree recién creado y los avisos para el padre.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeBuilt {
    pub child: ChildWorktree,
    /// La subcarpeta del repo donde pidió trabajar el padre (`cwd`), vacía si es la raíz.
    pub subdir: PathBuf,
    /// El padre tenía cambios sin commitear, hay submódulos…: va en el `note`.
    pub notes: Vec<String>,
}

/// Lo que salió de intentar aislar: el worktree, o seguir compartido (con su
/// aviso) porque la carpeta no es un repo git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildOutcome {
    Worktree(WorktreeBuilt),
    SharedFallback { note: String },
}

/// Crea el worktree del hijo (bloqueante: córrelo fuera del hilo de la
/// interfaz). Si falla, no queda nada a medias: o el worktree está entero o
/// se contesta el error. Sin repo git no se inventa nada.
pub fn build_blocking(req: &WorktreeRequest) -> Result<BuildOutcome, String> {
    let repo = match worktrees::repo_root(&req.parent_cwd) {
        Ok(repo) => repo,
        Err(error) if req.explicit_worktree => {
            return Err(format!("no pude aislar al hijo en su worktree: {error}"));
        }
        Err(error) => {
            return Ok(BuildOutcome::SharedFallback {
                note: format!("tu carpeta no está en un repositorio git ({error}): trabajas compartido en la de tu padre, sin escribir fuera de ella"),
            });
        }
    };
    // Repo desnudo (bare): no hay checkout que aislar.
    if worktrees::is_bare_repo(&repo) {
        if req.explicit_worktree {
            return Err("tu repo es un repositorio desnudo (bare, sin carpeta de trabajo): no puedo crearle un worktree. Usa `isolation: \"shared\"` o trabaja en un clon con checkout.".to_string());
        }
        return Ok(BuildOutcome::SharedFallback {
            note: "tu repo es un repositorio desnudo (bare, sin carpeta de trabajo): el hijo trabaja compartido en tu carpeta".to_string(),
        });
    }
    // Sin commits (HEAD sin nacer): no hay nada desde donde crear el worktree.
    if !worktrees::has_commits(&repo) {
        if req.explicit_worktree {
            return Err("tu repo todavía no tiene ningún commit: no puedo crear un worktree desde nada. Haz un primer commit y vuelve a intentarlo.".to_string());
        }
        return Ok(BuildOutcome::SharedFallback {
            note: "tu repo todavía no tiene ningún commit: no puedo crear un worktree desde nada; el hijo trabaja compartido en tu carpeta. Haz un primer commit y se aislará".to_string(),
        });
    }
    let base_ref = match req.base.clone() {
        Some(base) => base,
        None => worktrees::head_commit(&req.parent_cwd).map_err(|error| format!("no pude leer en qué commit está tu carpeta: {error}"))?,
    };
    // Antes de crear la rama: un `siblings` que no vale no deja nada a medias.
    let siblings = worktree_siblings::plan(&req.parent_cwd, &repo)?;
    let mut notes = Vec::new();
    // Lo sin commitear del padre no se hereda: se avisa para que lo sepa.
    if worktrees::is_dirty(&req.parent_cwd).unwrap_or(false) {
        let corto = worktrees::head_commit(&req.parent_cwd)
            .ok()
            .and_then(|hash| hash.get(..7).map(str::to_string))
            .unwrap_or_else(|| base_ref.clone());
        notes.push(format!("tu padre tenía cambios sin commitear: partes de {corto} sin verlos"));
    }
    let wanted = worktrees::branch_name(&req.parent_key, &req.child_key, &req.label);
    let branch = worktrees::unique_branch(&repo, &wanted);
    let Some(managed) = managed_root() else {
        return Err("no encontré la carpeta de datos de Atic".to_string());
    };
    std::fs::create_dir_all(&managed).map_err(|error| format!("no pude crear «{}»: {error}", managed.display()))?;
    // Poco disco: se avisa, pero el worktree se crea igual; si `df` falla no se bloquea.
    if let Some(libres_kb) = espacio_libre_kb(&managed) {
        const DOS_GB_KB: u64 = 2 * 1024 * 1024;
        if libres_kb < DOS_GB_KB {
            let gb = libres_kb as f64 / 1024.0 / 1024.0;
            notes.push(format!("queda poco disco: {gb:.1} GB libres; cada worktree duplica los archivos del proyecto"));
        }
    }
    let dir_largo = worktree_dir(&repo, &req.child_key).ok_or_else(|| "no encontré la carpeta de datos de Atic".to_string())?;
    // Rutas largas en Windows: se acorta con el hash y se avisa. En Unix el
    // tope no aplica, pero `fit_path_len` sigue siendo pura y probable.
    let tope = if cfg!(windows) { 200 } else { usize::MAX };
    let dir_corto = fit_path_len(&dir_largo, tope - siblings.as_ref().map_or(0, |plan| plan.extra_len()));
    if dir_corto != dir_largo {
        notes.push(format!("la ruta del worktree era muy larga y la acorté para Windows: trabaja en «{}»", dir_corto.display()));
    }
    // Con vecinos, el worktree va un nivel más adentro.
    let dir = match &siblings {
        Some(plan) => plan.place(&dir_corto)?,
        None => dir_corto,
    };
    let dir = ensure_managed(&dir)?;
    if let Some(plan) = &siblings {
        plan.mark(&dir, &branch)?;
    }
    let creado =
        worktrees::create_worktree(&repo, &base_ref, &dir, &branch).map_err(|error| format!("no pude crear su worktree en «{}»: {error}", dir.display()))?;
    anotar_repo(&creado.path, &repo);
    if let Some(text) = super::worktree_pending::describir(&req.title, &req.from) {
        if let Err(error) = worktrees::describe_branch(&repo, &branch, &text) {
            tracing::debug!(branch = %branch, %error, "atic code: no pude anotar el nombre del trabajo en su rama");
        }
    }
    if repo.join(".gitmodules").is_file() {
        notes.push("el repo tiene submódulos sin inicializar: si los necesitas, pide `git submodule update --init` (pasa por tus permisos)".to_string());
    }
    let env = match prepare_env(&repo, &creado.path) {
        Ok(env) => env,
        // Sin hijo que la use, la carpeta y la rama recién creadas quedarían de huérfanas.
        Err(error) => {
            discard_fresh(&repo, &creado.path, &branch);
            return Err(error);
        }
    };
    notes.extend(env.notes);
    Ok(BuildOutcome::Worktree(WorktreeBuilt {
        subdir: subdir_of(&req.parent_cwd, &repo),
        child: ChildWorktree {
            repo_root: repo,
            path: creado.path,
            branch,
            base_commit: creado.head,
            owns: req.owns.clone(),
            keep: req.keep,
            integrate: req.integrate,
            env_extra: env.env_extra,
            setup_note: env.setup_note,
            setup_skipped: env.setup_skipped,
        },
        notes,
    }))
}

/// Lo que dejó preparar el entorno de un worktree.
struct PreparedEnv {
    env_extra: Vec<(String, String)>,
    setup_note: String,
    setup_skipped: Vec<String>,
    notes: Vec<String>,
}

/// El entorno del worktree (fase 5): enlaces, copias, setup y variables. Si el
/// preparado falla o se pasa del tiempo, el hijo igual arranca y se le avisa
/// en el encargo; el fallo queda en el log. Solo es error un plan que no vale.
fn prepare_env(repo: &Path, path: &Path) -> Result<PreparedEnv, String> {
    // Los vecinos primero: el `setup` puede necesitarlos.
    let vecinos = worktree_siblings::link(repo, path);
    let plan = super::worktree_env::plan_env(repo, path)?;
    let mut report = super::worktree_env::prepare(path, &plan);
    report.child_note = vecinos.child_note(report.child_note);
    report.notes.splice(0..0, vecinos.notes);
    for note in &report.notes {
        if report.setup_ok {
            tracing::info!("atic code: entorno del worktree «{}»: {note}", path.display());
        } else {
            tracing::warn!("atic code: entorno del worktree «{}»: {note}", path.display());
        }
    }
    Ok(PreparedEnv { env_extra: report.extra_env, setup_note: report.child_note, setup_skipped: report.setup_skipped, notes: report.notes })
}

/// Quita un worktree y una rama que se acaban de crear y nadie usó. La rama no
/// tiene commits propios, así que borrarla a la fuerza no pierde nada (con
/// `-d` quedaría si partió de una base que no está en el checkout).
fn discard_fresh(repo: &Path, path: &Path, branch: &str) {
    if let Err(error) = worktrees::remove_worktree(repo, path, false) {
        tracing::warn!("atic code: no pude quitar el worktree a medias «{}»: {error}", path.display());
        return;
    }
    if let Err(error) = worktrees::delete_branch(repo, branch, true) {
        tracing::warn!("atic code: no pude borrar la rama a medias «{branch}»: {error}");
    }
}

/// Deja otra vez en disco el worktree de un hijo que se cerró, para darle otro
/// turno (bloqueante: córrelo fuera del hilo de la interfaz). Se rearma desde su
/// rama, o desde su base si la rama ya cayó, y se vuelve a preparar el entorno.
pub fn restore_blocking(work: &ChildWorktree) -> Result<Restored, String> {
    ensure_managed(&work.path)?;
    let mut from_base = false;
    {
        // Solo para git: el preparado de después puede tardar minutos.
        let lock = repo_lock(&work.repo_root);
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !work.path.is_dir() {
            from_base = worktrees::restore_worktree(&work.repo_root, &work.base_commit, &work.path, &work.branch)
                .map_err(|error| format!("no pude recrear su worktree en «{}»: {error}", work.path.display()))?;
        }
    }
    let mut work = work.clone();
    // El worktree ya está: si el entorno no se puede preparar, el hijo sigue sin él y se le dice.
    match prepare_env(&work.repo_root, &work.path) {
        Ok(env) => {
            work.env_extra = env.env_extra;
            work.setup_note = env.setup_note;
            work.setup_skipped = env.setup_skipped;
        }
        Err(error) => work.setup_note = format!("El preparado falló: {error}"),
    }
    Ok(Restored { work, from_base })
}

/// El worktree recreado, con su entorno al día.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    pub work: ChildWorktree,
    /// La rama ya no existía: se creó de nuevo desde la base.
    pub from_base: bool,
}

/// La carpeta `dir` relativa a la raíz `repo` (vacía si es la raíz o no está dentro).
pub fn subdir_of(dir: &Path, repo: &Path) -> PathBuf {
    let real = |path: &Path| super::worktrees::canonical(path).unwrap_or_else(|_| path.to_path_buf());
    real(dir).strip_prefix(real(repo)).map(Path::to_path_buf).unwrap_or_default()
}

/// Lo que se cuenta del worktree al terminar el hijo, para su mensaje.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeFinish {
    /// Se hizo commit automático al terminar (dejó cambios sin commitear).
    pub auto_committed: bool,
    pub auto_hash: Option<String>,
    /// Commits suyos por encima de la base.
    pub ahead: usize,
    /// Archivos que cambió respecto de la base.
    pub files: Vec<PathBuf>,
    pub files_total: usize,
    /// Lo que no entró al commit automático y sigue solo en su carpeta.
    pub left_out: Vec<commit_guard::Omitido>,
    /// El bloque para el mensaje que despierta al padre.
    pub summary: String,
}

/// Cuántos archivos se listan en el resumen (el resto va como contador).
const MAX_FILES: usize = 20;

/// El commit de seguridad y el estado del worktree al terminar el hijo, para
/// que nada se pierda y el padre sepa dónde quedó. Nunca falla hacia fuera:
/// si git no responde, el resumen lo dice.
pub fn finish_child(work: &ChildWorktree, label: &str) -> WorktreeFinish {
    let mut done =
        WorktreeFinish { auto_committed: false, auto_hash: None, ahead: 0, files: Vec::new(), files_total: 0, left_out: Vec::new(), summary: String::new() };
    let label = label.trim();
    let label = if label.is_empty() { "el hijo" } else { label };
    match commit_guard::commit_safe(&work.path, &format!("Cambios de {label} (commit automático)")) {
        Ok(guardado) => {
            done.auto_committed = guardado.hash.is_some();
            done.auto_hash = guardado.hash;
            done.left_out = guardado.fuera;
        }
        Err(error) => {
            done.summary = format!("No pude commitear su worktree «{}»: {}", work.path.display(), error);
            return done;
        }
    }
    match worktrees::status(&work.path, &work.base_commit) {
        Ok(status) => {
            done.ahead = status.ahead;
            done.files = status.changed.iter().map(|cambio| cambio.path.clone()).collect();
            done.files_total = done.files.len();
            done.summary = finish_summary(work, &done);
        }
        Err(error) => {
            done.summary = format!("No pude revisar su worktree «{}»: {}", work.path.display(), error);
        }
    }
    done
}

/// Lo que se hizo con el worktree al terminar un turno del hijo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnClose {
    pub done: WorktreeFinish,
    /// Falló sin dejar nada: se quitaron su worktree y su rama vacíos.
    pub removed: bool,
}

/// El commit de seguridad de un turno y, si falló antes de cambiar nada, la
/// limpieza de su worktree (su carpeta y su rama no sirven para nada).
/// Bloqueante: es git, córrelo fuera del hilo de la interfaz.
pub fn close_turn(work: &ChildWorktree, label: &str, failed: bool) -> TurnClose {
    let done = finish_child(work, label);
    let empty_failure = failed && done.ahead == 0 && done.files_total == 0 && !done.auto_committed;
    // Sin carpeta (lo cerraron antes de que llegara este turno) no hay qué quitar, y el
    // worktree se conserva anotado para poder recrearlo.
    let removed = empty_failure && work.path.is_dir() && matches!(cleanup_child(work), Cleanup::Removed { .. });
    TurnClose { done, removed }
}

/// Archivos con pinta de basura commiteada (`__pycache__/`, `*.pyc`,
/// `node_modules/`, `.DS_Store`, `target/`, `dist/`, `.env*`, `*.log`). No se
/// excluye nada del commit ni se deshace: solo se nombra para avisar al padre.
pub fn junk_files(archivos: &[PathBuf]) -> Vec<String> {
    let mut malos = Vec::new();
    for ruta in archivos {
        let texto = ruta.to_string_lossy().replace('\\', "/");
        let partes: Vec<&str> = texto.split('/').collect();
        let nombre = partes.last().copied().unwrap_or("");
        let en_medio = partes.iter().any(|p| *p == "__pycache__" || *p == "node_modules" || *p == "target" || *p == "dist");
        let es_env = nombre == ".env" || nombre.starts_with(".env.") || partes.iter().any(|p| *p == ".env" || p.starts_with(".env."));
        if en_medio || es_env || nombre == ".DS_Store" || texto.ends_with(".pyc") || texto.ends_with(".log") {
            malos.push(texto);
        }
    }
    malos.sort();
    malos.dedup();
    malos
}

/// Qué quedó fuera del commit automático y qué pasa con eso; vacío si entró todo.
fn left_out_note(left_out: &[commit_guard::Omitido]) -> String {
    if left_out.is_empty() {
        return String::new();
    }
    let mut partes: Vec<String> =
        left_out.iter().take(5).map(|o| format!("{} ({})", o.path.to_string_lossy().replace('\\', "/"), o.motivo.texto())).collect();
    if left_out.len() > 5 {
        partes.push(format!("{} más", left_out.len() - 5));
    }
    let retiene = left_out.iter().any(|o| matches!(o.motivo, Motivo::Enorme(_) | Motivo::Secreto { copia: false }));
    let destino = if retiene {
        "Sigue solo en su carpeta, que no se borrará sola mientras tenga claves propias o archivos enormes: si algo de eso debía ir en git, commitéalo tú."
    } else {
        "Sigue en su carpeta y se borra con ella."
    };
    format!(" Dejé fuera del commit: {}. {destino}", partes.join(", "))
}

/// El bloque del mensaje que despierta al padre: rama, carpeta, cuánto lleva y
/// si hubo commit automático.
fn finish_summary(work: &ChildWorktree, done: &WorktreeFinish) -> String {
    let base = work.base_commit.get(..7).unwrap_or(&work.base_commit);
    let lista: Vec<String> = done.files.iter().take(MAX_FILES).map(|ruta| ruta.to_string_lossy().replace('\\', "/")).collect();
    let lista = if lista.is_empty() {
        "ningún archivo".to_string()
    } else if done.files_total > MAX_FILES {
        format!("{} y {} más", lista.join(", "), done.files_total - MAX_FILES)
    } else {
        lista.join(", ")
    };
    let commits = if done.ahead == 1 { "1 commit".to_string() } else { format!("{} commits", done.ahead) };
    let archivos = if done.files_total == 1 { "1 archivo".to_string() } else { format!("{} archivos", done.files_total) };
    let cierre = match done.auto_hash.as_deref().filter(|hash| !hash.is_empty()) {
        Some(hash) => {
            let corto = hash.get(..7).unwrap_or(hash);
            format!("Hice un commit automático ({corto}) al terminar para no perder nada.")
        }
        None if done.auto_committed => "Hice un commit automático al terminar para no perder nada.".to_string(),
        None => "Dejó su trabajo commiteado en su rama.".to_string(),
    };
    let base_txt = format!(
        "Su worktree: «{}» (rama {}, base {}). Lleva {} por delante de la base y toca {}: {}. {}",
        work.path.display(),
        work.branch,
        base,
        commits,
        archivos,
        lista,
        cierre
    ) + &left_out_note(&done.left_out);
    let basura = junk_files(&done.files);
    if basura.is_empty() {
        return base_txt;
    }
    let muestra: Vec<String> = basura.iter().take(5).cloned().collect();
    let con_env = basura
        .iter()
        .any(|r| r.split('/').last().is_some_and(|n| n == ".env" || n.starts_with(".env.")));
    let consejo = if con_env {
        "Agrégalas a .gitignore si no deberían estar en git; si es .env*, puede contener secretos: no lo subas."
    } else {
        "Agrégalas a .gitignore si no deberían estar en git."
    };
    format!("{base_txt} Aviso: entre lo commiteado hay posible basura ({}). {consejo}", muestra.join(", "))
}

/// Lo que se decidió al cerrar al hijo: quitarlo o conservarlo (con su motivo).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleanup {
    /// Se quitó el worktree; `branch_deleted` dice si también cayó su rama
    /// (solo cae si quedó fusionada, con `git branch -d`).
    Removed { branch: String, branch_deleted: bool },
    Kept { reason: String },
}

/// Quita el worktree del hijo solo si no tiene trabajo sin fusionar: ni
/// cambios sin commitear ni una punta que no esté integrada (ancestro del
/// checkout actual o de otra rama local que no sea de hijos; ver
/// `worktrees::branch_merged`). Si hay trabajo, se conserva el worktree y
/// la rama y se avisa. Jamás `--force` automático, y nada fuera de la carpeta
/// administrada.
pub fn cleanup_child(work: &ChildWorktree) -> Cleanup {
    limpiar_managed(&Limpieza {
        repo: work.repo_root.clone(),
        path: work.path.clone(),
        branch: Some(work.branch.clone()),
        base: Some(work.base_commit.clone()),
        keep: work.keep,
    })
}

/// Lo necesario para decidir si un worktree administrado se puede quitar,
/// venga del cierre del hijo o de la purga de huérfanos al abrir la pill.
struct Limpieza {
    repo: PathBuf,
    path: PathBuf,
    branch: Option<String>,
    /// La base original del hijo; `None` si ya no se conoce (huérfano sin
    /// metadata): ahí solo vale quitar si su punta ya está integrada.
    base: Option<String>,
    keep: bool,
}

fn limpiar_managed(limpieza: &Limpieza) -> Cleanup {
    let Some(managed) = managed_root() else {
        return Cleanup::Kept { reason: "no encontré la carpeta de datos de Atic: no toco nada".to_string() };
    };
    if worktrees::ensure_inside(&managed, &limpieza.path).is_err() {
        return Cleanup::Kept { reason: "su worktree está fuera de la carpeta administrada: no lo borro".to_string() };
    }
    if limpieza.keep {
        return Cleanup::Kept { reason: "pediste conservar su worktree (`keep`)".to_string() };
    }
    let rama = match limpieza.branch.as_deref().map(str::trim).filter(|rama| !rama.is_empty()) {
        Some(rama) => rama,
        None => return Cleanup::Kept { reason: "su worktree no tiene rama asociada: lo conservo".to_string() },
    };
    let lock = repo_lock(&limpieza.repo);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Dos limpiezas seguidas (cerrarlo dos veces, o el cierre y la purga): la segunda llega
    // cuando la carpeta ya no está, y no es que se conserve.
    if !limpieza.path.exists() {
        worktree_siblings::released(&limpieza.path);
        return match worktrees::branch_merged(&limpieza.repo, rama) {
            Ok(true) => {
                let rama_fuera = !worktrees::branch_exists(&limpieza.repo, rama).unwrap_or(true);
                Cleanup::Removed { branch: rama.to_string(), branch_deleted: rama_fuera }
            }
            _ => Cleanup::Kept { reason: format!("su carpeta ya no está y su rama {rama} sigue sin fusionar") },
        };
    }
    // Sin base conocida no se cuenta por encima de ella: se lee contra el
    // checkout actual; lo sin fusionar se cuenta aparte para el aviso.
    let base = limpieza.base.as_deref().unwrap_or("HEAD");
    let status = match worktrees::status(&limpieza.path, base) {
        Ok(status) => status,
        Err(error) => {
            return Cleanup::Kept { reason: format!("no pude revisar su worktree ({error}): lo conservo") };
        }
    };
    // La rama esperada tiene que ser la que tiene abierta (si no, alguien la
    // movió a mano y no se sabe qué se borraría).
    if status.branch.as_deref() != Some(rama) {
        let donde = status.branch.as_deref().unwrap_or("ninguna (HEAD suelto)");
        return Cleanup::Kept {
            reason: format!("su worktree está en «{donde}» y no en su rama {rama}: lo conservo"),
        };
    }
    if status.dirty {
        let cambios = status.uncommitted.len();
        let cuantos = if cambios == 1 { "1 cambio".to_string() } else { format!("{cambios} cambios") };
        let muestra: Vec<String> = status.uncommitted.iter().take(3).map(|ruta| ruta.to_string_lossy().replace('\\', "/")).collect();
        let resto = if cambios > 3 { "…" } else { "" };
        return Cleanup::Kept { reason: format!("tiene {cuantos} sin commitear ({}{resto})", muestra.join(", ")) };
    }
    let secretos = super::worktree_pending::secretos_unicos(&limpieza.path, &limpieza.repo);
    if let Some(primero) = secretos.first() {
        return Cleanup::Kept { reason: format!("tiene un archivo con claves que no está en tu repo ({})", primero.display()) };
    }
    // Con la base original, sin commits propios ya vale; sin ella, solo si su
    // punta ya está integrada en otra rama.
    let fusionada = match limpieza.base.as_deref() {
        Some(_) => status.ahead == 0 || worktrees::branch_merged(&limpieza.repo, rama).unwrap_or(false),
        None => worktrees::branch_merged(&limpieza.repo, rama).unwrap_or(false),
    };
    if !fusionada {
        let por_delante = match limpieza.base.as_deref() {
            Some(_) => status.ahead,
            None => worktrees::unmerged_commits(&limpieza.repo, rama).unwrap_or(0),
        };
        let cuantos = if por_delante == 1 { "1 commit".to_string() } else { format!("{por_delante} commits") };
        return Cleanup::Kept {
            reason: format!(
                "su rama {rama} lleva {cuantos} sin fusionar en tu checkout ni en otra rama: consérvala o intégrala antes de borrar"
            ),
        };
    }
    let wt = worktrees::Worktree {
        path: limpieza.path.clone(),
        branch: Some(rama.to_string()),
        base: limpieza.base.clone().unwrap_or_default(),
        head: String::new(),
    };
    match worktrees::cleanup(&limpieza.repo, &wt, true) {
        Ok(()) => {
            let rama_fuera = !worktrees::branch_exists(&limpieza.repo, rama).unwrap_or(true);
            Cleanup::Removed { branch: rama.to_string(), branch_deleted: rama_fuera }
        }
        Err(error) => Cleanup::Kept { reason: format!("no pude quitar su worktree ({error}): lo conservo") },
    }
}

/// Dos rutas son la misma si resuelven igual (con enlaces); si no resuelven,
/// si son iguales tal cual.
fn misma_ruta(una: &Path, otra: &Path) -> bool {
    match (worktrees::canonical(una), worktrees::canonical(otra)) {
        (Ok(una), Ok(otra)) => una == otra,
        _ => una == otra,
    }
}

/// Lo que pide no tocarse aunque sea huérfano: las rutas con `keep` de hijos
/// conocidos, ya resueltas para comparar.
fn en_keep(path: &Path, keep_paths: &HashSet<PathBuf>) -> bool {
    keep_paths.iter().any(|mantenida| misma_ruta(path, mantenida))
}

/// Arma la limpieza de un huérfano (worktree administrado sin conversación
/// viva); `None` si no es algo de un hijo y no se toca: no es un worktree git
/// válido o registrado (p. ej. la carpeta `gpui-m3`), es el checkout
/// principal, no tiene rama de hijo o es la integración (esa la maneja otra
/// fase, no la purga).
fn orphan_limpieza(key: &str, path: &Path) -> Option<Limpieza> {
    // La integración vive junto a los hijos, con su propia clave: no es de
    // ningún hijo y la purga no la toca.
    if key.starts_with("integration-") {
        return None;
    }
    let repo = worktrees::repo_root(path).ok()?;
    let registrados = worktrees::list_worktrees(&repo).ok()?;
    let info = registrados.iter().find(|w| misma_ruta(&w.path, path))?;
    // Un checkout principal clonado bajo la administrada no se toca.
    if misma_ruta(&info.path, &repo) {
        return None;
    }
    let rama = info.branch.clone().or_else(|| worktrees::current_branch(path).ok().flatten())?;
    // Solo ramas de hijos; la integración y lo ajeno los maneja otra fase.
    if !rama.starts_with("atic/") || rama.starts_with("atic/integration/") {
        return None;
    }
    Some(Limpieza {
        repo: repo.clone(),
        path: path.to_path_buf(),
        branch: Some(rama.clone()),
        base: worktrees::merge_base_with_head(&repo, &rama),
        keep: false,
    })
}

/// Lo que salió de purgar huérfanos: claves limpiadas y las que quedan con su motivo.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrphanReport {
    pub cleaned: Vec<String>,
    pub kept: Vec<(String, String)>,
}

/// Borra los huérfanos que sea seguro quitar: sin cambios en archivos
/// seguidos, sin archivos sin seguimiento que no estén ignorados (los
/// ignorados, como builds, no cuentan) y con su punta ya integrada (la misma
/// regla del cierre). Bloqueante: es git y borrar GBs, córrelo fuera del hilo
/// de la interfaz. Respeta `keep_paths` y no toca lo que no sea un worktree
/// de un hijo.
pub fn cleanup_orphans(orphans: Vec<(String, PathBuf)>, keep_paths: &HashSet<PathBuf>) -> OrphanReport {
    let mut report = OrphanReport::default();
    for (key, path) in orphans {
        if en_keep(&path, keep_paths) {
            tracing::info!(child = %key, path = %path.display(), "atic code: worktree huérfano con `keep`: no se toca");
            report.kept.push((key, "pediste conservar su worktree (`keep`)".to_string()));
            continue;
        }
        let Some(limpieza) = orphan_limpieza(&key, &path) else {
            tracing::info!(child = %key, path = %path.display(), "atic code: carpeta bajo worktrees que no es un worktree de un hijo: no se toca");
            continue;
        };
        match limpiar_managed(&limpieza) {
            Cleanup::Removed { branch_deleted, .. } => {
                tracing::info!(child = %key, path = %path.display(), branch_deleted = branch_deleted, "atic code: worktree huérfano ya fusionado, borrado");
                report.cleaned.push(key);
            }
            Cleanup::Kept { reason } => {
                tracing::info!(child = %key, path = %path.display(), reason = %reason, "atic code: worktree huérfano con trabajo sin fusionar: se conserva");
                report.kept.push((key, reason));
            }
        }
    }
    report.cleaned.sort();
    report.kept.sort();
    report
}

/// Lo que ocupan los worktrees administrados y cuánto sigue sin fusionar:
/// para el panel «Subagentes». Se calcula en segundo plano, nunca al dibujar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManagedStats {
    /// Cuántos worktrees de hijos hay bajo la carpeta administrada.
    pub count: usize,
    /// Cuánto ocupan en disco, en bytes (sin seguir enlaces).
    pub bytes: u64,
    /// Cuántos tienen trabajo sin fusionar (cambios sin commitear o commits
    /// que no están en ninguna otra rama).
    pub unmerged: usize,
    /// La carpeta administrada, para abrirla desde el panel.
    pub root: Option<PathBuf>,
}

/// Recorre `dir` sumando el tamaño de sus archivos, sin seguir enlaces.
/// Bloqueante: córrelo fuera del hilo de la interfaz.
pub(super) fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut pila = vec![dir.to_path_buf()];
    while let Some(actual) = pila.pop() {
        let Ok(entradas) = std::fs::read_dir(&actual) else {
            continue;
        };
        for entrada in entradas.flatten() {
            let Ok(tipo) = entrada.file_type() else {
                continue;
            };
            if tipo.is_symlink() {
                continue;
            } else if tipo.is_dir() {
                pila.push(entrada.path());
            } else if tipo.is_file() {
                total += entrada.metadata().map(|meta| meta.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// ¿Este worktree administrado tiene trabajo sin fusionar? La misma regla que
/// `limpiar_managed` al cerrarlo: cambios sin commitear o una punta que no
/// está integrada en ninguna otra rama.
fn worktree_pending(key: &str, path: &Path) -> bool {
    let Some(limpieza) = orphan_limpieza(key, path) else {
        return false;
    };
    let Some(rama) = limpieza.branch.as_deref() else {
        return false;
    };
    let base = limpieza.base.as_deref().unwrap_or("HEAD");
    let Ok(status) = worktrees::status(path, base) else {
        return false;
    };
    if status.dirty {
        return true;
    }
    if worktrees::branch_merged(&limpieza.repo, rama).unwrap_or(false) {
        return false;
    }
    match limpieza.base.as_deref() {
        Some(_) => status.ahead > 0,
        None => worktrees::unmerged_commits(&limpieza.repo, rama).unwrap_or(0) > 0,
    }
}

/// Cuántos worktrees hay, cuánto ocupan y cuántos esperan fusión. Bloqueante
/// (disco y git): córrelo fuera del hilo de la interfaz.
pub fn managed_stats() -> ManagedStats {
    let Some(root) = managed_root() else {
        return ManagedStats::default();
    };
    let mut stats = ManagedStats { root: Some(root.clone()), ..Default::default() };
    let Ok(repos) = std::fs::read_dir(&root) else {
        return stats;
    };
    for repo in repos.flatten() {
        if repo.file_type().is_ok_and(|kind| !kind.is_dir()) {
            continue;
        }
        let Ok(children) = std::fs::read_dir(repo.path()) else {
            continue;
        };
        for child in children.flatten() {
            if child.file_type().is_ok_and(|kind| !kind.is_dir()) {
                continue;
            }
            let key = child.file_name().to_string_lossy().into_owned();
            let Some(path) = worktree_siblings::worktree_in(&child.path()) else {
                continue;
            };
            stats.count += 1;
            stats.bytes += dir_bytes(&path);
            if worktree_pending(&key, &path) {
                stats.unmerged += 1;
            }
        }
    }
    stats
}

/// Worktrees administrados cuyo hijo ya no está abierto: `(clave, ruta)`.
/// Solo detecta y ordena; no borra nada: los marca para el usuario.
pub fn prune_orphans(live: &HashSet<String>) -> Vec<(String, PathBuf)> {
    let Some(managed) = managed_root() else {
        return Vec::new();
    };
    let Ok(repos) = std::fs::read_dir(&managed) else {
        return Vec::new();
    };
    let mut orphans = Vec::new();
    for repo in repos.flatten() {
        if repo.file_type().is_ok_and(|kind| !kind.is_dir()) {
            continue;
        }
        let Ok(children) = std::fs::read_dir(repo.path()) else {
            continue;
        };
        for child in children.flatten() {
            if child.file_type().is_ok_and(|kind| !kind.is_dir()) {
                continue;
            }
            let key = child.file_name().to_string_lossy().into_owned();
            if !live.contains(&key) {
                if let Some(path) = worktree_siblings::worktree_in(&child.path()) {
                    orphans.push((key, path));
                }
            }
        }
    }
    orphans.sort();
    orphans
}

#[cfg(test)]
mod tests {
    #[test]
    fn la_subcarpeta_pedida_se_calcula_respecto_de_la_raiz_del_repo() {
        let base = std::env::temp_dir().join(format!("atic-subdir-{}", std::process::id()));
        let web = base.join("apps").join("web");
        std::fs::create_dir_all(&web).unwrap();
        assert_eq!(super::subdir_of(&web, &base), std::path::PathBuf::from("apps").join("web"));
        assert!(super::subdir_of(&base, &base).as_os_str().is_empty());
        // Fuera del repo: vacía, no inventa una ruta.
        assert!(super::subdir_of(&std::env::temp_dir(), &web).as_os_str().is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SIGUIENTE: AtomicU64 = AtomicU64::new(0);

    fn git_ok() -> bool {
        std::process::Command::new("git").arg("--version").output().is_ok_and(|salida| salida.status.success())
    }

    /// Corre git en `dir` y exige éxito (para armar el escenario del test).
    fn gg(dir: &Path, args: &[&str]) {
        let salida = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .output()
            .expect("git para el test");
        assert!(salida.status.success(), "git {args:?} falló: {}", String::from_utf8_lossy(&salida.stderr));
    }

    /// Un repo git temporal con un commit. Quien lo pide lo borra con
    /// `limpiar_repo`: nunca se toca un repo real ni los datos del usuario.
    fn repo_temporal() -> Option<PathBuf> {
        if !git_ok() {
            return None;
        }
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("atic-cw-repo-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok()?;
        gg(&dir, &["init"]);
        gg(&dir, &["config", "user.name", "Test"]);
        gg(&dir, &["config", "user.email", "test@localhost"]);
        std::fs::write(dir.join("base.txt"), "base\n").ok()?;
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "base"]);
        Some(dir)
    }

    /// Borra el repo del test y los worktrees que colgaban de él (con
    /// `--force`: son todos del test).
    fn limpiar_repo(dir: &Path) {
        let raiz = super::worktrees::canonical(dir).unwrap_or_else(|_| dir.to_path_buf());
        if let Ok(lista) = worktrees::list_worktrees(dir) {
            for info in lista {
                let ruta = super::worktrees::canonical(&info.path).unwrap_or(info.path.clone());
                if ruta != raiz {
                    let _ = worktrees::remove_worktree(dir, &info.path, true);
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn request(repo: &Path, hijo: &str) -> WorktreeRequest {
        WorktreeRequest {
            parent_cwd: repo.to_path_buf(),
            parent_key: "c1-runa".into(),
            child_key: format!("{hijo}-{}", SIGUIENTE.fetch_add(1, Ordering::Relaxed)),
            label: "revisar pagos".into(),
            title: String::new(),
            from: String::new(),
            base: None,
            owns: Vec::new(),
            keep: false,
            integrate: Integrate::Manual,
            explicit_worktree: true,
        }
    }

    /// El hijo creado con `build_blocking`, o se salta el test sin git.
    fn hijo(repo: &Path, hijo: &str) -> Option<(ChildWorktree, PathBuf)> {
        let built = match build_blocking(&request(repo, hijo)) {
            Ok(BuildOutcome::Worktree(built)) => built,
            Ok(BuildOutcome::SharedFallback { .. }) => panic!("el repo temporal sí es un repo git"),
            Err(error) => panic!("no se pudo crear el worktree del test: {error}"),
        };
        assert!(built.notes.is_empty(), "{:?}", built.notes);
        Some((built.child, repo.to_path_buf()))
    }

    #[test]
    fn el_aislamiento_por_defecto_es_segun_el_rol() {
        for role in [None, Some(""), Some("general"), Some("implementation"), Some("implementación"), Some(" GENERAL ")] {
            assert!(edits_by_default(role), "{role:?}");
        }
        for role in [Some("research"), Some("review"), Some("design"), Some("test"), Some("pruebas"), Some("otro")] {
            assert!(!edits_by_default(role), "{role:?}");
        }
    }

    #[test]
    fn los_valores_de_isolation_e_integrate() {
        assert_eq!(Isolation::parse("worktree"), Some(Isolation::Worktree));
        assert_eq!(Isolation::parse(" Shared "), Some(Isolation::Shared));
        assert_eq!(Isolation::parse("WORKTREE"), Some(Isolation::Worktree));
        assert_eq!(Isolation::parse("aislado"), None);
        assert_eq!(Isolation::parse(""), None);
        assert_eq!(Integrate::parse("manual"), Some(Integrate::Manual));
        assert_eq!(Integrate::parse(" Auto "), Some(Integrate::Auto));
        assert_eq!(Integrate::parse("siempre"), None);
        assert_eq!(Integrate::default(), Integrate::Manual);
    }

    #[test]
    fn el_solape_de_owns_va_por_contenido() {
        // Igual, contenida y al revés: solapan.
        assert!(paths_overlap("apps/x.rs", "apps/x.rs"));
        assert!(paths_overlap("apps/x.rs", "apps"));
        assert!(paths_overlap("apps", "apps/x.rs"));
        assert!(paths_overlap("apps/atic/src/code/git*.rs", "apps/atic/src/code/git.rs"));
        assert!(paths_overlap("apps/", "apps/x.rs"));
        assert!(paths_overlap("./apps/x.rs", "apps/x.rs"));
        // Hermanas o con prefijo a medias: no.
        assert!(!paths_overlap("apps/x.rs", "apps/y.rs"));
        assert!(!paths_overlap("apps", "apps-otros"));
        assert!(!paths_overlap("a", "ab"));
        // Vacías: nunca.
        assert!(!paths_overlap("", "apps"));
        assert!(!paths_overlap("apps", "  "));
    }

    #[test]
    fn el_aviso_nombra_al_hermano_y_sus_rutas() {
        let siblings = vec![("c7-r1".to_string(), vec!["apps/x.rs".to_string(), "docs/otra.md".to_string()])];
        let notes = overlap_notes(&["apps".to_string()], &siblings);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("c7-r1") && notes[0].contains("apps"), "{}", notes[0]);
        assert!(overlap_notes(&["otra/cosa".to_string()], &siblings).is_empty());
        assert!(overlap_notes(&[], &siblings).is_empty());
        // Más de tres rutas: se cuentan.
        let many: Vec<String> = (0..5).map(|n| format!("apps/f{n}.rs")).collect();
        let notes = overlap_notes(&many, &[("c9".to_string(), vec!["apps".to_string()])]);
        assert!(notes[0].contains("y 3 más"), "{}", notes[0]);
    }

    #[test]
    fn el_worktree_vive_bajo_los_datos() {
        let repo = PathBuf::from("/proyectos/atic");
        let managed = managed_root().expect("carpeta de datos en tests");
        let dir = worktree_dir(&repo, "c2-r1").expect("dir");
        assert!(dir.starts_with(&managed), "{}", dir.display());
        assert!(dir.ends_with(Path::new("c2-r1")), "{}", dir.display());
        assert!(dir.to_string_lossy().contains("atic-"), "{}", dir.display());
        // Determinista: el mismo repo da la misma carpeta.
        assert_eq!(worktree_dir(&repo, "c2-r1"), worktree_dir(&repo, "c2-r1"));
    }

    #[test]
    fn fuera_de_la_carpeta_administrada_no_se_toca() {
        assert!(ensure_managed(Path::new("/tmp")).is_err());
        let managed = managed_root().expect("carpeta de datos en tests");
        std::fs::create_dir_all(&managed).unwrap();
        assert!(ensure_managed(&managed.join("c2-r1")).is_ok());
    }

    #[test]
    fn sin_repo_no_se_inventa_nada() {
        let fresco = std::env::temp_dir().join(format!("atic-cw-norepo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fresco);
        std::fs::create_dir_all(&fresco).unwrap();
        let mut req = request(&fresco, "hijo");
        req.explicit_worktree = true;
        assert!(build_blocking(&req).is_err(), "explícito sin repo es error claro");
        req.explicit_worktree = false;
        match build_blocking(&req) {
            Ok(BuildOutcome::SharedFallback { note }) => assert!(note.contains("compartido"), "{note}"),
            otro => panic!("sin repo y sin explícito cae a compartido: {otro:?}"),
        }
        let _ = std::fs::remove_dir_all(&fresco);
    }

    #[test]
    fn crear_desde_el_head_sin_heredar_lo_sucio() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        // El padre deja un cambio sin commitear: el hijo no lo ve, pero se avisa.
        std::fs::write(repo.join("sucio.txt"), "sucio\n").unwrap();
        let mut req = request(&repo, "hijo");
        req.explicit_worktree = false;
        let built = match build_blocking(&req) {
            Ok(BuildOutcome::Worktree(built)) => built,
            otro => panic!("el repo temporal sí aísla: {otro:?}"),
        };
        assert!(built.notes.iter().any(|note| note.contains("sin commitear")), "{:?}", built.notes);
        assert!(built.child.branch.starts_with("atic/c1-runa/"), "{}", built.child.branch);
        assert_eq!(built.child.base_commit, worktrees::head_commit(&repo).unwrap());
        assert!(built.child.path.join("base.txt").is_file());
        assert!(!built.child.path.join("sucio.txt").exists(), "lo sucio del padre no se hereda");
        // Limpieza: el worktree es del test.
        let _ = worktrees::remove_worktree(&repo, &built.child.path, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn con_cwd_en_una_subcarpeta_el_worktree_es_del_repo_y_recuerda_la_subcarpeta() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        // Una subcarpeta versionada: el padre pidió trabajar ahí (`cwd`).
        let web = repo.join("apps").join("web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("index.html"), "<h1>web</h1>\n").unwrap();
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "web"]);
        let mut req = request(&repo, "hijo");
        req.parent_cwd = web.clone();
        req.explicit_worktree = false;
        let built = match build_blocking(&req) {
            Ok(BuildOutcome::Worktree(built)) => built,
            otro => panic!("una subcarpeta del repo también se aísla: {otro:?}"),
        };
        // Es el worktree de TODO el repo (no de la subcarpeta) y recuerda dónde arrancar.
        assert!(built.child.path.join("base.txt").is_file(), "el worktree es del repo entero");
        assert_eq!(built.subdir, PathBuf::from("apps").join("web"));
        assert!(built.child.path.join(&built.subdir).join("index.html").is_file(), "la subcarpeta existe dentro de su worktree");
        // El checkout del padre no se tocó.
        assert!(!worktrees::is_dirty(&repo).unwrap(), "el padre sigue limpio");
        // Sin subcarpeta pedida, arranca en la raíz.
        let raiz = match build_blocking(&request(&repo, "otro")) {
            Ok(BuildOutcome::Worktree(built)) => built,
            otro => panic!("{otro:?}"),
        };
        assert!(raiz.subdir.as_os_str().is_empty());
        let _ = worktrees::remove_worktree(&repo, &raiz.child.path, true);
        let _ = worktrees::remove_worktree(&repo, &built.child.path, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn una_base_que_no_existe_es_error() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let mut req = request(&repo, "hijo");
        req.base = Some("rama-que-no-existe".into());
        assert!(build_blocking(&req).is_err());
        limpiar_repo(&repo);
    }

    #[test]
    fn al_terminar_hace_commit_de_seguridad() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "hijo") else {
            return;
        };
        std::fs::write(child.path.join("trabajo.txt"), "listo\n").unwrap();
        std::fs::write(child.path.join("otro.txt"), "otro\n").unwrap();
        let done = finish_child(&child, "revisar pagos");
        assert!(done.auto_committed);
        assert!(done.auto_hash.is_some());
        assert_eq!(done.ahead, 1);
        assert_eq!(done.files_total, 2);
        assert!(done.files.contains(&PathBuf::from("trabajo.txt")));
        assert!(done.summary.contains(child.branch.as_str()), "{}", done.summary);
        assert!(done.summary.contains("commit automático"), "{}", done.summary);
        // Ya no tiene nada sin commitear, pero sí un commit sin fusionar: se conserva.
        match cleanup_child(&child) {
            Cleanup::Kept { reason } => assert!(reason.contains("sin fusionar"), "{reason}"),
            otro => panic!("con un commit propio se conserva: {otro:?}"),
        }
        assert!(child.path.is_dir());
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn limpio_se_borra_y_con_commits_se_conserva() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        // Limpio y fusionado (igual a la base): se borra con su rama.
        let Some((limpio, _)) = hijo(&repo, "limpio") else {
            return;
        };
        assert!(matches!(cleanup_child(&limpio), Cleanup::Removed { .. }));
        assert!(!limpio.path.exists());
        assert!(!worktrees::branch_exists(&repo, &limpio.branch).unwrap());
        // Con un commit propio: se conserva el worktree y la rama, y se avisa.
        let Some((sucio, _)) = hijo(&repo, "sucio") else {
            return;
        };
        std::fs::write(sucio.path.join("cambio.txt"), "cambio\n").unwrap();
        worktrees::commit_all(&sucio.path, "cambio del hijo").unwrap();
        match cleanup_child(&sucio) {
            Cleanup::Kept { reason } => assert!(reason.contains("sin fusionar"), "{reason}"),
            otro => panic!("con commits se conserva: {otro:?}"),
        }
        assert!(sucio.path.is_dir());
        assert!(worktrees::branch_exists(&repo, &sucio.branch).unwrap());
        let _ = worktrees::remove_worktree(&repo, &sucio.path, true);
        let _ = worktrees::delete_branch(&repo, &sucio.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn fusionada_a_mano_en_el_principal_se_limpia() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "fusionada") else {
            return;
        };
        std::fs::write(child.path.join("cambio.txt"), "cambio\n").unwrap();
        worktrees::commit_all(&child.path, "cambio del hijo").unwrap();
        // El padre la fusiona a mano en su checkout: ya está integrada.
        gg(&repo, &["merge", "--ff-only", child.branch.as_str()]);
        match cleanup_child(&child) {
            Cleanup::Removed { branch_deleted, .. } => assert!(branch_deleted, "la rama fusionada también cae"),
            otro => panic!("fusionada a mano se limpia: {otro:?}"),
        }
        assert!(!child.path.exists());
        assert!(!worktrees::branch_exists(&repo, &child.branch).unwrap());
        limpiar_repo(&repo);
    }

    #[test]
    fn fusionada_en_otra_rama_limpia_la_carpeta_y_deja_la_rama() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "otra-rama") else {
            return;
        };
        std::fs::write(child.path.join("cambio.txt"), "cambio\n").unwrap();
        worktrees::commit_all(&child.path, "cambio del hijo").unwrap();
        let base = worktrees::current_branch(&repo).unwrap().expect("rama base");
        // Se fusiona a mano en `release`, sin pasar por el checkout actual.
        gg(&repo, &["checkout", "-b", "release"]);
        gg(&repo, &["merge", "--no-ff", "--no-edit", "-m", "Fusionar hijo", child.branch.as_str()]);
        gg(&repo, &["checkout", base.as_str()]);
        match cleanup_child(&child) {
            Cleanup::Removed { branch_deleted, .. } => {
                assert!(!branch_deleted, "fusionada en otra rama: la carpeta fuera, la rama sigue");
            }
            otro => panic!("fusionada en otra rama se limpia: {otro:?}"),
        }
        assert!(!child.path.exists());
        assert!(worktrees::branch_exists(&repo, &child.branch).unwrap(), "la rama sigue para integrarla");
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        let _ = worktrees::delete_branch(&repo, "release", true);
        limpiar_repo(&repo);
    }

    #[test]
    fn con_cambios_o_nuevos_sin_commitear_se_conserva() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "travieso") else {
            return;
        };
        // Un archivo seguido tocado: se conserva.
        std::fs::write(child.path.join("base.txt"), "cambiado\n").unwrap();
        match cleanup_child(&child) {
            Cleanup::Kept { reason } => assert!(reason.contains("sin commitear"), "{reason}"),
            otro => panic!("con cambios se conserva: {otro:?}"),
        }
        // Un archivo nuevo sin seguimiento (no ignorado): también se conserva.
        std::fs::write(child.path.join("base.txt"), "base\n").unwrap();
        std::fs::write(child.path.join("nuevo.txt"), "nuevo\n").unwrap();
        match cleanup_child(&child) {
            Cleanup::Kept { reason } => assert!(reason.contains("sin commitear"), "{reason}"),
            otro => panic!("con nuevos se conserva: {otro:?}"),
        }
        assert!(child.path.is_dir());
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn lo_ignorado_no_impide_limpiar() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        // El repo ignora `build/` desde antes: el hijo lo hereda commiteado.
        std::fs::write(repo.join(".gitignore"), "build/\n").unwrap();
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "ignora builds"]);
        let Some((child, _)) = hijo(&repo, "ignorado") else {
            return;
        };
        std::fs::create_dir_all(child.path.join("build")).unwrap();
        std::fs::write(child.path.join("build").join("salida.bin"), "binario").unwrap();
        match cleanup_child(&child) {
            Cleanup::Removed { .. } => {}
            otro => panic!("lo ignorado no frena la limpieza: {otro:?}"),
        }
        assert!(!child.path.exists());
        limpiar_repo(&repo);
    }

    #[test]
    fn si_el_worktree_cambio_de_rama_se_conserva() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "movido") else {
            return;
        };
        // Alguien abrió otra rama dentro del worktree a mano.
        gg(&child.path, &["checkout", "-b", "manual"]);
        match cleanup_child(&child) {
            Cleanup::Kept { reason } => assert!(reason.contains("no en su rama"), "{reason}"),
            otro => panic!("con otra rama abierta se conserva: {otro:?}"),
        }
        assert!(child.path.is_dir());
        gg(&child.path, &["checkout", child.branch.as_str()]);
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        let _ = worktrees::delete_branch(&repo, "manual", true);
        limpiar_repo(&repo);
    }

    #[test]
    fn los_huerfanos_fusionados_se_limpian_y_los_demas_se_conservan() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((fusionado, _)) = hijo(&repo, "huerfano-limpio") else {
            return;
        };
        std::fs::write(fusionado.path.join("cambio.txt"), "cambio\n").unwrap();
        worktrees::commit_all(&fusionado.path, "cambio").unwrap();
        gg(&repo, &["merge", "--ff-only", fusionado.branch.as_str()]);
        let Some((pendiente, _)) = hijo(&repo, "huerfano-sucio") else {
            return;
        };
        std::fs::write(pendiente.path.join("otro.txt"), "otro\n").unwrap();
        worktrees::commit_all(&pendiente.path, "otro").unwrap();
        let clave = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        let report = cleanup_orphans(
            vec![(clave(&fusionado.path), fusionado.path.clone()), (clave(&pendiente.path), pendiente.path.clone())],
            &HashSet::new(),
        );
        assert_eq!(report.cleaned, vec![clave(&fusionado.path)], "{report:?}");
        assert_eq!(report.kept.len(), 1, "{report:?}");
        assert_eq!(report.kept[0].0, clave(&pendiente.path), "{report:?}");
        assert!(report.kept[0].1.contains("sin fusionar"), "{report:?}");
        assert!(!fusionado.path.exists());
        assert!(!worktrees::branch_exists(&repo, &fusionado.branch).unwrap());
        assert!(pendiente.path.is_dir(), "el pendiente se conserva");
        assert!(worktrees::branch_exists(&repo, &pendiente.branch).unwrap());
        let _ = worktrees::remove_worktree(&repo, &pendiente.path, true);
        let _ = worktrees::delete_branch(&repo, &pendiente.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn lo_que_no_es_un_worktree_de_un_hijo_no_se_toca() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let managed = managed_root().expect("carpeta de datos en tests");
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let cajon = managed.join(format!("atic-ajeno-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&cajon).unwrap();
        // Como `gpui-m3`: su propio checkout principal bajo la administrada.
        let clon = cajon.join("gpui-m3");
        std::fs::create_dir_all(&clon).unwrap();
        gg(&clon, &["init"]);
        gg(&clon, &["config", "user.name", "Test"]);
        gg(&clon, &["config", "user.email", "test@localhost"]);
        std::fs::write(clon.join("algo.txt"), "algo\n").unwrap();
        gg(&clon, &["add", "-A"]);
        gg(&clon, &["commit", "-m", "algo"]);
        // Y una carpeta que ni siquiera es un repo.
        let suelta = cajon.join("suelta");
        std::fs::create_dir_all(&suelta).unwrap();
        std::fs::write(suelta.join("notas.md"), "notas\n").unwrap();
        let report =
            cleanup_orphans(vec![("gpui-m3".to_string(), clon.clone()), ("suelta".to_string(), suelta.clone())], &HashSet::new());
        assert!(report.cleaned.is_empty() && report.kept.is_empty(), "{report:?}");
        assert!(clon.join("algo.txt").is_file(), "el clon ajeno no se toca");
        assert!(suelta.join("notas.md").is_file(), "la carpeta suelta no se toca");
        let _ = std::fs::remove_dir_all(&cajon);
        limpiar_repo(&repo);
    }

    #[test]
    fn el_huerfano_con_keep_se_respeta() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "huerfano-keep") else {
            return;
        };
        std::fs::write(child.path.join("cambio.txt"), "cambio\n").unwrap();
        worktrees::commit_all(&child.path, "cambio").unwrap();
        gg(&repo, &["merge", "--ff-only", child.branch.as_str()]);
        let clave = child.path.file_name().unwrap().to_string_lossy().into_owned();
        let keep: HashSet<PathBuf> = [child.path.clone()].into_iter().collect();
        let report = cleanup_orphans(vec![(clave.clone(), child.path.clone())], &keep);
        assert!(report.cleaned.is_empty(), "{report:?}");
        assert_eq!(report.kept.len(), 1, "{report:?}");
        assert!(report.kept[0].1.contains("keep"), "{report:?}");
        assert!(child.path.is_dir(), "con keep no se borra nada");
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn con_keep_no_se_toca_nada() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let mut req = request(&repo, "hijo");
        req.keep = true;
        let child = match build_blocking(&req) {
            Ok(BuildOutcome::Worktree(built)) => built.child,
            otro => panic!("el repo temporal sí aísla: {otro:?}"),
        };
        assert!(matches!(cleanup_child(&child), Cleanup::Kept { .. }));
        assert!(child.path.is_dir(), "con keep no se borra nada");
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn los_huerfanos_se_listan_sin_borrarse() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "huerfano") else {
            return;
        };
        let key = child.path.file_name().unwrap().to_string_lossy().into_owned();
        let fuera: HashSet<String> = HashSet::new();
        let hallados = prune_orphans(&fuera);
        assert!(hallados.iter().any(|(k, _)| k == &key), "{hallados:?}");
        assert!(child.path.is_dir(), "listar no borra");
        let dentro: HashSet<String> = [key.clone()].into_iter().collect();
        assert!(!prune_orphans(&dentro).iter().any(|(k, _)| k == &key));
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn el_worktree_viaja_en_json() {
        let child = ChildWorktree {
            repo_root: PathBuf::from("/r"),
            path: PathBuf::from("/d/worktrees/r-1234abcd/c2-r1"),
            branch: "atic/c1/c2-tema".into(),
            base_commit: "abc123".into(),
            owns: vec!["apps/x.rs".into()],
            keep: true,
            integrate: Integrate::Auto,
            env_extra: Vec::new(),
            setup_note: String::new(),
            setup_skipped: vec!["pnpm install".into()],
        };
        let json = serde_json::to_value(&child).unwrap();
        assert_eq!(json["integrate"], "auto");
        assert_eq!(json["setup_skipped"], serde_json::json!(["pnpm install"]));
        let back: ChildWorktree = serde_json::from_value(json).unwrap();
        assert_eq!(back, child);
        // Sin los opcionales, valen sus defectos (tags de antes de esta fase).
        let viejo = serde_json::json!({ "repo_root": "/r", "path": "/d", "branch": "b", "base_commit": "c" });
        let back: ChildWorktree = serde_json::from_value(viejo).unwrap();
        assert!(back.owns.is_empty() && !back.keep && back.integrate == Integrate::Manual);
        assert!(back.env_extra.is_empty() && back.setup_note.is_empty() && back.setup_skipped.is_empty());
    }

    #[test]
    fn sin_commits_cae_a_compartido_con_nota() {
        if !git_ok() {
            eprintln!("salta: git no está instalado");
            return;
        }
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let vacio = std::env::temp_dir().join(format!("atic-cw-vacio-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vacio);
        std::fs::create_dir_all(&vacio).unwrap();
        gg(&vacio, &["init"]);
        // Sin explícito: repliegue compartido con nota clara, nunca error opaco.
        let mut req = request(&vacio, "hijo");
        req.explicit_worktree = false;
        match build_blocking(&req) {
            Ok(BuildOutcome::SharedFallback { note }) => {
                assert!(note.contains("todavía no tiene ningún commit"), "{note}");
                assert!(note.contains("Haz un primer commit"), "{note}");
            }
            otro => panic!("sin commits y sin explícito cae a compartido: {otro:?}"),
        }
        // Con `isolation: "worktree"` explícito: error claro y accionable.
        let mut req2 = request(&vacio, "hijo");
        req2.explicit_worktree = true;
        let error = build_blocking(&req2).expect_err("explícito sin commits es error");
        assert!(error.contains("todavía no tiene ningún commit"), "{error}");
        assert!(error.contains("primer commit"), "{error}");
        let _ = std::fs::remove_dir_all(&vacio);
    }

    #[test]
    fn desde_head_suelto_aisla() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        gg(&repo, &["checkout", "--detach", "HEAD"]);
        assert_eq!(worktrees::current_branch(&repo).unwrap(), None);
        let sha = worktrees::head_commit(&repo).unwrap();
        let mut req = request(&repo, "suelto");
        req.explicit_worktree = false;
        let built = match build_blocking(&req) {
            Ok(BuildOutcome::Worktree(built)) => built,
            otro => panic!("el HEAD suelto sí aísla desde su commit: {otro:?}"),
        };
        assert_eq!(built.child.base_commit, sha);
        assert!(built.child.path.join("base.txt").is_file());
        let _ = worktrees::remove_worktree(&repo, &built.child.path, true);
        let _ = worktrees::delete_branch(&repo, &built.child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn el_bare_cae_a_compartido() {
        if !git_ok() {
            eprintln!("salta: git no está instalado");
            return;
        }
        let Some(repo) = repo_temporal() else {
            return;
        };
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let bare = std::env::temp_dir().join(format!("atic-cw-bare-{}-{n}", std::process::id()));
        let estado = std::process::Command::new("git")
            .arg("clone")
            .arg("--bare")
            .arg(&repo)
            .arg(&bare)
            .output()
            .expect("git clone --bare para el test");
        assert!(estado.status.success());
        let mut req = request(&bare, "hijo");
        req.explicit_worktree = false;
        match build_blocking(&req) {
            Ok(BuildOutcome::SharedFallback { note }) => assert!(note.contains("bare"), "{note}"),
            otro => panic!("el bare cae a compartido: {otro:?}"),
        }
        let mut req2 = request(&bare, "hijo");
        req2.explicit_worktree = true;
        assert!(build_blocking(&req2).is_err());
        let _ = std::fs::remove_dir_all(&bare);
        limpiar_repo(&repo);
    }

    #[test]
    fn rama_duplicada_usa_sufijo_en_el_hijo() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let mut req = request(&repo, "dupli");
        req.explicit_worktree = false;
        let querido = worktrees::branch_name(&req.parent_key, &req.child_key, &req.label);
        gg(&repo, &["checkout", "-b", querido.as_str()]);
        // Vuelve a una rama base para que el worktree parta limpio.
        let base_nueva = format!("base-dupli-{}", std::process::id());
        gg(&repo, &["checkout", "-b", base_nueva.as_str()]);
        let built = match build_blocking(&req) {
            Ok(BuildOutcome::Worktree(built)) => built,
            otro => panic!("con rama duplicada igual aísla con sufijo: {otro:?}"),
        };
        assert_ne!(built.child.branch, querido);
        assert!(built.child.branch.starts_with(querido.as_str()) || built.child.branch.ends_with("-2"), "{}", built.child.branch);
        assert!(worktrees::branch_exists(&repo, &built.child.branch).unwrap());
        let _ = worktrees::remove_worktree(&repo, &built.child.path, true);
        let _ = worktrees::delete_branch(&repo, &built.child.branch, true);
        let _ = worktrees::delete_branch(&repo, &querido, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn carpeta_ocupada_no_se_borra() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let mut req = request(&repo, "ocupada");
        req.explicit_worktree = false;
        // La carpeta se calcula desde la raíz normalizada del repo, como lo hace `build_blocking`
        // (en macOS `/var` es `/private/var` y el hash de la carpeta sería otro).
        let raiz = worktrees::repo_root(&repo).expect("raíz del repo temporal");
        let dir = worktree_dir(&raiz, &req.child_key).expect("dir administrado en tests");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mio.txt"), "mío\n").unwrap();
        let error = build_blocking(&req).expect_err("destino ocupado es error");
        assert!(error.contains("no está vacía") || error.contains("ya existe") || error.contains("worktree"), "{error}");
        // No se borró nada: el archivo sigue.
        assert!(dir.join("mio.txt").is_file(), "lo ocupado no se toca");
        let _ = std::fs::remove_dir_all(&dir);
        limpiar_repo(&repo);
    }

    #[test]
    fn si_el_entorno_no_vale_no_quedan_ni_carpeta_ni_rama() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        std::fs::create_dir_all(repo.join(".atic")).unwrap();
        std::fs::write(repo.join(".atic/worktree.json"), "{ esto no es json").unwrap();
        let req = request(&repo, "roto");
        let rama = worktrees::branch_name(&req.parent_key, &req.child_key, &req.label);
        let error = build_blocking(&req).expect_err("el archivo no vale");
        assert!(error.contains("worktree.json"), "{error}");
        assert!(!worktrees::branch_exists(&repo, &rama).unwrap(), "quedó la rama");
        assert_eq!(worktrees::list_worktrees(&repo).unwrap().len(), 1, "quedó el worktree");
        limpiar_repo(&repo);
    }

    #[test]
    fn limpiar_dos_veces_no_dice_que_se_conserva() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((limpio, _)) = hijo(&repo, "doble") else {
            return;
        };
        assert!(matches!(cleanup_child(&limpio), Cleanup::Removed { .. }));
        // La segunda (cerrar la conversación tras `atic_close`) ya no encuentra la carpeta.
        assert!(matches!(cleanup_child(&limpio), Cleanup::Removed { .. }));
        // Con commits en su rama y la carpeta borrada a mano sí queda algo que conservar.
        let Some((con_trabajo, _)) = hijo(&repo, "a-mano") else {
            return;
        };
        std::fs::write(con_trabajo.path.join("trabajo.txt"), "x\n").unwrap();
        worktrees::commit_all(&con_trabajo.path, "trabajo del hijo").unwrap();
        std::fs::remove_dir_all(&con_trabajo.path).unwrap();
        assert!(matches!(cleanup_child(&con_trabajo), Cleanup::Kept { .. }));
        assert!(worktrees::branch_exists(&repo, &con_trabajo.branch).unwrap());
        let _ = worktrees::remove_worktree(&repo, &con_trabajo.path, true);
        let _ = worktrees::delete_branch(&repo, &con_trabajo.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn un_hijo_cerrado_recupera_su_worktree_sin_duplicar_ramas() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "vuelve") else {
            return;
        };
        let ramas = |repo: &Path| gg(repo, &["for-each-ref", "--format=%(refname)", "refs/heads"]);
        let con_hijo = ramas(&repo);
        // Cerrado sin cambios: cayeron la carpeta y la rama; vuelve desde su base.
        assert!(matches!(cleanup_child(&child), Cleanup::Removed { .. }));
        let vuelto = restore_blocking(&child).expect("se recrea");
        assert!(vuelto.from_base && child.path.join("base.txt").is_file());
        assert_eq!(ramas(&repo), con_hijo);
        // Con trabajo en su rama y la carpeta borrada a mano: vuelve desde la rama.
        std::fs::write(child.path.join("trabajo.txt"), "x\n").unwrap();
        worktrees::commit_all(&child.path, "trabajo del hijo").unwrap();
        std::fs::remove_dir_all(&child.path).unwrap();
        let vuelto = restore_blocking(&child).expect("se recrea");
        assert!(!vuelto.from_base && child.path.join("trabajo.txt").is_file());
        assert_eq!(ramas(&repo), con_hijo);
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn al_cerrar_el_turno_solo_un_fallo_vacio_quita_el_worktree() {
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((child, _)) = hijo(&repo, "turno") else {
            return;
        };
        // Terminó bien sin tocar nada: su carpeta sigue (se le puede pedir otro turno).
        assert!(!close_turn(&child, "nada", false).removed);
        assert!(child.path.is_dir());
        // Falló sin dejar nada: se quita.
        assert!(close_turn(&child, "nada", true).removed);
        assert!(!child.path.exists());
        // Falló con cambios: se commitean y se conserva.
        let Some((otro, _)) = hijo(&repo, "turno") else {
            return;
        };
        std::fs::write(otro.path.join("medio.txt"), "x\n").unwrap();
        let cierre = close_turn(&otro, "a medias", true);
        assert!(cierre.done.auto_committed && !cierre.removed && otro.path.is_dir());
        let _ = worktrees::remove_worktree(&repo, &otro.path, true);
        let _ = worktrees::delete_branch(&repo, &otro.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn fit_path_len_acorta_con_hash() {
        let largo = PathBuf::from("/datos/worktrees/mi-repo-12345678/un-hijo-con-un-nombre-muy-largo-para-windows");
        assert_eq!(super::fit_path_len(&largo, 500), largo);
        let corto = super::fit_path_len(&largo, 40);
        assert!(corto.to_string_lossy().chars().count() <= 40, "{}", corto.display());
        // Sigue bajo la misma administrada (mismo inicio).
        assert!(corto.starts_with("/datos/worktrees"), "{}", corto.display());
        // Determinista.
        assert_eq!(super::fit_path_len(&largo, 40), corto);
    }

    #[test]
    fn parse_df_lee_la_columna_available() {
        let mac = "Filesystem   1024-blocks      Used Available Capacity iused ifree %iused  Mounted on\n/dev/disk3s1   488245288 120000000  30000000    80% 1000000 2000000   33%   /System/Volumes/Data";
        assert_eq!(super::parse_df_disponible_kb(mac), Some(30_000_000));
        let linux = "Filesystem     1K-blocks    Used Available Use% Mounted on\n/dev/sda1       10000000 8000000   1500000  85% /";
        assert_eq!(super::parse_df_disponible_kb(linux), Some(1_500_000));
        assert_eq!(super::parse_df_disponible_kb("solo cabecera"), None);
        assert_eq!(super::parse_df_disponible_kb("a b c\nx y"), None);
    }

    #[test]
    fn junk_files_detecta_basura() {
        let archivos = vec![
            PathBuf::from("src/main.rs"),
            PathBuf::from("src/__pycache__/cache.pyc"),
            PathBuf::from("app.pyc"),
            PathBuf::from("node_modules/dep/index.js"),
            PathBuf::from(".DS_Store"),
            PathBuf::from("a/.DS_Store"),
            PathBuf::from("target/debug/app"),
            PathBuf::from("dist/bundle.js"),
            PathBuf::from(".env"),
            PathBuf::from("sub/.env.local"),
            PathBuf::from("debug.log"),
            PathBuf::from("notas.md"),
        ];
        let malos = super::junk_files(&archivos);
        assert!(malos.iter().any(|m| m.contains("__pycache__")), "{malos:?}");
        assert!(malos.iter().any(|m| m.ends_with(".pyc")), "{malos:?}");
        assert!(malos.iter().any(|m| m.contains("node_modules")), "{malos:?}");
        assert!(malos.iter().any(|m| m.contains(".DS_Store")), "{malos:?}");
        assert!(malos.iter().any(|m| m.contains("target/")), "{malos:?}");
        assert!(malos.iter().any(|m| m.contains("dist/")), "{malos:?}");
        assert!(malos.iter().any(|m| m.contains(".env")), "{malos:?}");
        assert!(malos.iter().any(|m| m.ends_with(".log")), "{malos:?}");
        assert!(!malos.iter().any(|m| m == "src/main.rs" || m == "notas.md"), "{malos:?}");
    }

    #[test]
    fn el_resumen_avisa_con_una_linea_de_basura() {
        // `finish_summary` es privada: se prueba con un hijo real para no
        // fijar los campos de `ChildWorktree` en el test (otro subagente la
        // extiende en paralelo).
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let Some((work, _)) = hijo(&repo, "basura") else {
            return;
        };
        let done = WorktreeFinish {
            auto_committed: true,
            auto_hash: Some("def456789012".into()),
            ahead: 1,
            files: vec![PathBuf::from("src/main.rs"), PathBuf::from(".env"), PathBuf::from("debug.log")],
            files_total: 3,
            left_out: Vec::new(),
            summary: String::new(),
        };
        let texto = super::finish_summary(&work, &done);
        assert!(texto.contains("Aviso:"), "{texto}");
        assert!(texto.contains(".gitignore"), "{texto}");
        assert!(texto.contains(".env"), "{texto}");
        assert!(texto.contains("secretos"), "{texto}");
        // Una sola línea de aviso: sin saltos nuevos.
        assert!(!texto.contains('\n'), "{texto}");
        // Sin basura no hay aviso.
        let limpio = WorktreeFinish {
            auto_committed: false,
            auto_hash: None,
            ahead: 1,
            files: vec![PathBuf::from("src/main.rs")],
            files_total: 1,
            left_out: Vec::new(),
            summary: String::new(),
        };
        let texto2 = super::finish_summary(&work, &limpio);
        assert!(!texto2.contains("Aviso:"), "{texto2}");
        let _ = worktrees::remove_worktree(&repo, &work.path, true);
        let _ = worktrees::delete_branch(&repo, &work.branch, true);
        limpiar_repo(&repo);
    }
}
