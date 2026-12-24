//! Worktrees y ramas para los subagentes de Atic Code: cada subagente trabaja en
//! su propio worktree y su propia rama, y al terminar esas ramas se fusionan en
//! una rama de integración sin tocar el checkout del usuario.
//!
//! Es lógica pura de git, sin GPUI y sin red: lanza el binario `git` del
//! sistema con `std::process::Command` (sin shell, con `-C <dir>`, variables
//! `GIT_TERMINAL_PROMPT=0` y `LC_ALL=C` para una salida estable, y rutas como
//! `OsStr` para que valgan espacios y acentos). Nunca hace `push`, nunca toca
//! `origin` y nunca usa `--force` salvo donde se dice (y se documenta).
//!
//! Lo mínimo que se pide es git 2.7 (por `worktree list --porcelain`); la vista
//! previa de conflictos va óptima con git 2.38 o más (por
//! `merge-tree --write-tree`) y si no lo hay usa un worktree temporal
//! descartable (ver `preview_conflicts`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Lo que salió mal corriendo git. Los mensajes van en español y con tuteo,
/// listos para mostrarse tal cual.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    /// No se pudo lanzar el binario `git`.
    SinGit(String),
    /// La carpeta no es un repositorio git.
    NoEsRepo(String),
    /// La rama ya existe.
    RamaYaExiste(String),
    /// La rama no existe en este repo.
    RamaNoExiste(String),
    /// La carpeta ya es un worktree registrado del repo.
    WorktreeYaExiste(String),
    /// La carpeta no es un worktree registrado del repo (no se borra nada).
    NoEsWorktree(String),
    /// Es el worktree principal: no se puede borrar.
    EsPrincipal,
    /// La carpeta ya existe y no está vacía.
    CarpetaNoVacia(String),
    /// La ruta se sale de la carpeta base administrada.
    FueraDeBase(String),
    /// Git falló: el detalle que dio él (en inglés, tal cual).
    Fallo(String),
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::SinGit(detalle) => write!(f, "no pude lanzar git ({detalle}): revisa que esté instalado y en el PATH"),
            GitError::NoEsRepo(dir) => write!(f, "«{dir}» no es un repositorio git"),
            GitError::RamaYaExiste(rama) => write!(f, "la rama «{rama}» ya existe: elige otro nombre o bórrala primero"),
            GitError::RamaNoExiste(rama) => write!(f, "la rama «{rama}» no existe en este repo"),
            GitError::WorktreeYaExiste(ruta) => write!(f, "«{ruta}» ya es un worktree de este repo"),
            GitError::NoEsWorktree(ruta) => write!(f, "«{ruta}» no es un worktree registrado de este repo: no toco nada"),
            GitError::EsPrincipal => write!(f, "ese es el worktree principal: no se puede borrar"),
            GitError::CarpetaNoVacia(ruta) => write!(f, "la carpeta «{ruta}» ya existe y no está vacía: usa una ruta libre"),
            GitError::FueraDeBase(ruta) => write!(f, "la ruta «{ruta}» se sale de la carpeta base: no toco nada fuera de ella"),
            GitError::Fallo(detalle) => write!(f, "{detalle}"),
        }
    }
}

impl std::error::Error for GitError {}

/// El resultado de casi todo este módulo.
pub type Result<T> = std::result::Result<T, GitError>;

/// `git -C <dir>` con salida estable y sin ventana en Windows (como `git::git`).
pub(super) fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("LC_ALL", "C");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// El error de un git que terminó mal (el detalle de su stderr, o su estado).
fn fallo_estado(estado: std::process::ExitStatus, stderr: &[u8]) -> GitError {
    let detalle = String::from_utf8_lossy(stderr).trim().to_string();
    GitError::Fallo(if detalle.is_empty() { estado.to_string() } else { detalle })
}

/// Corre un `Command` de git ya armado y trae su salida, o por qué falló.
pub(super) fn salida_cmd(command: &mut Command) -> Result<Vec<u8>> {
    match command.output() {
        Ok(output) if output.status.success() => Ok(output.stdout),
        Ok(output) => Err(fallo_estado(output.status, &output.stderr)),
        Err(error) => Err(GitError::SinGit(error.to_string())),
    }
}

/// Corre git con `-C <dir>` y estos argumentos (nunca por shell) y trae su
/// salida, o por qué falló.
pub(super) fn salida(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    salida_cmd(git(dir).args(args))
}

/// La salida como texto, sin los saltos de los bordes.
fn texto(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

/// Las rutas de una salida en líneas (un `diff --name-only` o similar).
fn nombres(raw: &[u8]) -> Vec<PathBuf> {
    texto(raw).lines().filter(|linea| !linea.trim().is_empty()).map(PathBuf::from).collect()
}

/// Quita `.`, `..` y separadores de más sin tocar el disco (los enlaces no se
/// resuelven: para eso está `enderezar`).
fn normalizar(ruta: &Path) -> PathBuf {
    use std::path::Component;
    let absoluta = ruta.is_absolute();
    let mut base = PathBuf::new();
    let mut partes: Vec<std::ffi::OsString> = Vec::new();
    for parte in ruta.components() {
        match parte {
            Component::Prefix(prefijo) => base.push(prefijo.as_os_str()),
            Component::RootDir => base.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Más allá de la raíz no se sube; en una relativa se deja el `..`.
                if partes.pop().is_none() && !absoluta {
                    partes.push("..".into());
                }
            }
            Component::Normal(nombre) => partes.push(nombre.to_os_string()),
        }
    }
    for parte in partes {
        base.push(parte);
    }
    if base.as_os_str().is_empty() { PathBuf::from(".") } else { base }
}

/// `canonicalize` sin el prefijo `\\?\` que Windows le pone: git no acepta esas rutas
/// («could not create leading directories») y las que se muestran salen feas. En el resto
/// de sistemas es `canonicalize` tal cual.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(sin_prefijo_verbatim)
}

/// Quita el prefijo `\\?\` (y `\\?\UNC\`) de una ruta de Windows; `None` si no lo trae.
fn quitar_verbatim(texto: &str) -> Option<String> {
    if let Some(resto) = texto.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{resto}"));
    }
    texto.strip_prefix(r"\\?\").map(str::to_string)
}

fn sin_prefijo_verbatim(path: PathBuf) -> PathBuf {
    if cfg!(windows) {
        if let Some(limpia) = quitar_verbatim(&path.to_string_lossy()) {
            return PathBuf::from(limpia);
        }
    }
    path
}

/// La ruta de verdad (con `..` y enlaces resueltos) si existe; si no, la
/// normalizada léxicamente. Es para comparar carpetas, no para mostrar.
fn enderezar(ruta: &Path) -> PathBuf {
    canonical(ruta).unwrap_or_else(|_| normalizar(ruta))
}

/// `-c user.name=… -c user.email=…` si el repo no los tiene, para no fallar en
/// máquinas limpias, sin tocar la configuración del usuario.
fn identidad(cmd: &mut Command, repo: &Path) {
    if texto(&salida(repo, &["config", "user.name"]).unwrap_or_default()).is_empty() {
        cmd.arg("-c").arg("user.name=Atic Code");
    }
    if texto(&salida(repo, &["config", "user.email"]).unwrap_or_default()).is_empty() {
        cmd.arg("-c").arg("user.email=atic-code@localhost");
    }
}

/// La raíz del repo (el worktree principal), usando `--git-common-dir` para
/// que funcione desde cualquier worktree: el `.git` común vive en la raíz
/// (`<raíz>/.git`), salvo en un repo desnudo, que ya es la raíz.
pub fn repo_root(dir: &Path) -> Result<PathBuf> {
    let comun = match salida(dir, &["rev-parse", "--git-common-dir"]) {
        Ok(raw) => texto(&raw),
        Err(GitError::Fallo(_)) => return Err(GitError::NoEsRepo(dir.display().to_string())),
        Err(otro) => return Err(otro),
    };
    if comun.is_empty() {
        return Err(GitError::NoEsRepo(dir.display().to_string()));
    }
    let comun = PathBuf::from(comun);
    let comun = if comun.is_absolute() { comun } else { dir.join(comun) };
    let raiz = if comun.file_name().is_some_and(|nombre| nombre == ".git") {
        comun.parent().map(Path::to_path_buf).unwrap_or(comun)
    } else {
        comun
    };
    Ok(enderezar(&raiz))
}

/// ¿Es `dir` (o algo sobre ella) un repositorio git?
pub fn is_git_repo(dir: &Path) -> bool {
    git(dir).args(["rev-parse", "--git-dir"]).output().is_ok_and(|salida| salida.status.success())
}

/// La rama de `dir`; `None` con el HEAD suelto. En un repo recién creado (sin
/// commits) nombra la rama sin nacer.
pub fn current_branch(dir: &Path) -> Result<Option<String>> {
    if !is_git_repo(dir) {
        return Err(GitError::NoEsRepo(dir.display().to_string()));
    }
    // `branch --show-current` también nombra la rama sin nacer; `symbolic-ref`
    // vale para un git más viejo.
    if let Ok(raw) = salida(dir, &["branch", "--show-current"]) {
        let nombre = texto(&raw);
        if !nombre.is_empty() {
            return Ok(Some(nombre));
        }
    }
    if let Ok(raw) = salida(dir, &["symbolic-ref", "--short", "HEAD"]) {
        let nombre = texto(&raw);
        if !nombre.is_empty() {
            return Ok(Some(nombre));
        }
    }
    Ok(None)
}

/// El commit en que está `dir` (su hash completo).
pub fn head_commit(dir: &Path) -> Result<String> {
    let raw = salida(dir, &["rev-parse", "HEAD"]).map_err(|error| match error {
        GitError::Fallo(_) if !is_git_repo(dir) => GitError::NoEsRepo(dir.display().to_string()),
        otro => otro,
    })?;
    let hash = texto(&raw);
    if hash.is_empty() {
        return Err(GitError::Fallo("git rev-parse HEAD no devolvió nada".to_string()));
    }
    Ok(hash)
}

/// ¿Tiene `dir` al menos un commit? Un `git init` recién creado no lo tiene
/// (HEAD sin nacer): ahí no se puede crear un worktree desde nada.
pub fn has_commits(dir: &Path) -> bool {
    git(dir).args(["rev-parse", "--verify", "HEAD"]).output().is_ok_and(|salida| salida.status.success())
}

/// ¿Es `dir` un repo desnudo (bare, sin carpeta de trabajo)? Ahí no hay
/// checkout que aislar: el hijo no puede trabajar dentro.
pub fn is_bare_repo(dir: &Path) -> bool {
    texto(&salida(dir, &["rev-parse", "--is-bare-repository"]).unwrap_or_default()).trim() == "true"
}

/// ¿Hay cambios sin commitear en `dir`? Los ignorados no cuentan; los archivos
/// nuevos sin seguimiento sí.
pub fn is_dirty(dir: &Path) -> Result<bool> {
    Ok(!texto(&salida(dir, &["status", "--porcelain=v1", "--untracked-files=all"])?).is_empty())
}

/// Una línea de `git status`: las dos letras de estado (índice y carpeta) y la ruta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entrada {
    indice: u8,
    carpeta: u8,
    pub(super) path: PathBuf,
}

impl Entrada {
    /// Archivo nuevo que nadie agregó al índice (`??`).
    pub(super) fn sin_seguimiento(&self) -> bool {
        self.indice == b'?'
    }

    /// Archivo nuevo ya agregado al índice (no los `AA`/`AU` de un choque).
    pub(super) fn agregada(&self) -> bool {
        self.indice == b'A' && !matches!(self.carpeta, b'A' | b'U')
    }

    /// La carpeta tiene algo que el índice no.
    pub(super) fn en_carpeta(&self) -> bool {
        self.carpeta != b' '
    }
}

/// Los archivos con cambios sin commitear (rutas relativas, como las da git,
/// con espacios y acentos intactos). Los ignorados no salen.
pub(super) fn entradas(dir: &Path) -> Result<Vec<Entrada>> {
    let raw = salida(dir, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let mut lista = Vec::new();
    let mut lineas = raw.split(|b| *b == 0);
    while let Some(linea) = lineas.next() {
        if linea.len() <= 3 {
            continue;
        }
        // Los renombres traen la ruta vieja en la entrada siguiente.
        if linea[0] == b'R' || linea[0] == b'C' {
            lineas.next();
        }
        #[cfg(unix)]
        let path = PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&linea[3..]));
        #[cfg(not(unix))]
        let path = PathBuf::from(String::from_utf8_lossy(&linea[3..]).into_owned());
        lista.push(Entrada { indice: linea[0], carpeta: linea[1], path });
    }
    Ok(lista)
}

/// Un texto para usar en una rama: minúsculas, sin acentos ni `ñ`, solo letras,
/// números y `-` (lo raro colapsa en un `-`). Tope de 48 caracteres; si no
/// queda nada, `rama`.
pub fn slug(texto: &str) -> String {
    const TOPE: usize = 48;
    let mut base = String::new();
    let mut guion = false;
    for letra in texto.to_lowercase().chars() {
        let normal = match letra {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            otra => otra,
        };
        if normal.is_ascii_alphanumeric() {
            base.push(normal);
            guion = false;
        } else if !base.is_empty() && !guion {
            base.push('-');
            guion = true;
        }
    }
    let corta: String = base.chars().take(TOPE).collect();
    let corta = corta.trim_matches('-').to_string();
    if corta.is_empty() { "rama".to_string() } else { corta }
}

/// El nombre de la rama de un hijo: `atic/<padre>/<hijo>-<etiqueta>`, con las
/// tres partes normalizadas (`slug`) para que la ref siempre valga.
pub fn branch_name(padre: &str, hijo: &str, etiqueta: &str) -> String {
    format!("atic/{}/{}-{}", slug(padre), slug(hijo), slug(etiqueta))
}

/// Lo pedido sin el `-N` final (`hola-2` → `hola`); si no lo trae, tal cual.
fn tronco_rama(nombre: &str) -> &str {
    match nombre.rfind('-') {
        Some(at) if at > 0 && !nombre[at + 1..].is_empty() && nombre[at + 1..].chars().all(|c| c.is_ascii_digit()) => &nombre[..at],
        _ => nombre,
    }
}

/// Lo pedido si está libre, y si no `pedido-2`, `pedido-3`… hasta dar con una
/// rama que no exista. Si git falla, devuelve lo pedido tal cual.
pub fn unique_branch(repo: &Path, wanted: &str) -> String {
    let pedido = wanted.trim();
    let pedido = if pedido.is_empty() { "rama" } else { pedido };
    if !branch_exists(repo, pedido).unwrap_or(false) {
        return pedido.to_string();
    }
    let base = tronco_rama(pedido);
    let mut numero = 2;
    loop {
        let candidato = format!("{base}-{numero}");
        if !branch_exists(repo, &candidato).unwrap_or(false) {
            return candidato;
        }
        numero += 1;
    }
}

/// ¿Existe la rama en el repo? Un nombre vacío o inválido es que no.
pub fn branch_exists(repo: &Path, branch: &str) -> Result<bool> {
    if branch.trim().is_empty() {
        return Ok(false);
    }
    let refs = format!("refs/heads/{branch}");
    match git(repo).args(["show-ref", "--verify", "--quiet", refs.as_str()]).output() {
        Ok(salida) => Ok(salida.status.success()),
        Err(error) => Err(GitError::SinGit(error.to_string())),
    }
}

/// ¿Está `anterior` fusionado en `posterior` (`merge-base --is-ancestor`)?
/// Sirve para no fusionar dos veces lo mismo.
pub fn is_ancestor(repo: &Path, anterior: &str, posterior: &str) -> Result<bool> {
    match git(repo).args(["merge-base", "--is-ancestor", anterior, posterior]).output() {
        Ok(salida) if salida.status.success() => Ok(true),
        Ok(salida) if salida.status.code() == Some(1) => Ok(false),
        Ok(salida) => Err(fallo_estado(salida.status, &salida.stderr)),
        Err(error) => Err(GitError::SinGit(error.to_string())),
    }
}

/// Las ramas locales que ya contienen `rev` (rama, commit o tag).
pub fn branches_containing(repo: &Path, rev: &str) -> Result<Vec<String>> {
    let raw = salida(repo, &["branch", "--format=%(refname:short)", "--contains", rev])?;
    Ok(texto(&raw).lines().map(str::trim).filter(|linea| !linea.is_empty()).map(str::to_string).collect())
}

/// ¿La punta de `branch` ya está integrada fuera de las ramas de hijos? Vale
/// si es ancestro del checkout actual (`HEAD`) o si alguna otra rama local
/// que no sea de hijos (`atic/…`) ya la contiene (p. ej. la fusionaste a mano
/// en `main`). Si la rama ya no existe, vale como fusionada: no hay nada que
/// conservar.
pub fn branch_merged(repo: &Path, branch: &str) -> Result<bool> {
    if !branch_exists(repo, branch)? {
        return Ok(true);
    }
    if is_ancestor(repo, branch, "HEAD").unwrap_or(false) {
        return Ok(true);
    }
    let contenedoras = branches_containing(repo, branch)?;
    Ok(contenedoras.iter().any(|otra| otra != branch && !otra.starts_with("atic/")))
}

/// El ancestro común de `branch` y el checkout actual: el punto del que
/// partió, si no hubo fusiones cruzadas por en medio. `None` si no se puede
/// calcular (sin commits, historias sueltas…).
pub fn merge_base_with_head(repo: &Path, branch: &str) -> Option<String> {
    let raw = salida(repo, &["merge-base", branch, "HEAD"]).ok()?;
    let base = texto(&raw);
    (!base.is_empty()).then_some(base)
}

/// Cuántos commits de `branch` no están en el checkout actual (`HEAD..branch`):
/// el trabajo propio sin integrar ahí. Es para el aviso, no para decidir.
pub fn unmerged_commits(repo: &Path, branch: &str) -> Result<usize> {
    let rango = format!("HEAD..{branch}");
    Ok(texto(&salida(repo, &["rev-list", "--count", rango.as_str()])?).parse().unwrap_or(0))
}

/// Un worktree con su rama. `branch` es `None` en uno suelto (`--detach`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub base: String,
    pub head: String,
}

/// Lo que `git worktree list --porcelain` dice de cada worktree. `branch` es
/// `None` en uno suelto o desnudo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// La carpeta padre existe y `path` no existe o es una carpeta vacía (que se
/// quita para que git la cree él). No pisa nada ni usa un worktree ajeno.
fn preparar_destino(repo: &Path, path: &Path) -> Result<()> {
    let real = enderezar(path);
    if real == enderezar(repo) {
        return Err(GitError::Fallo("esa carpeta es la raíz del repo: el worktree va en otra carpeta".to_string()));
    }
    if list_worktrees(repo)?.iter().any(|w| enderezar(&w.path) == real) {
        return Err(GitError::WorktreeYaExiste(path.display().to_string()));
    }
    if path.exists() {
        let vacia = path.is_dir() && std::fs::read_dir(path).map(|mut dir| dir.next().is_none()).unwrap_or(false);
        if !vacia {
            return Err(GitError::CarpetaNoVacia(path.display().to_string()));
        }
        std::fs::remove_dir(path).map_err(|error| GitError::Fallo(format!("no pude usar «{}»: {error}", path.display())))?;
    }
    if let Some(padre) = path.parent() {
        if !padre.as_os_str().is_empty() {
            std::fs::create_dir_all(padre).map_err(|error| GitError::Fallo(format!("no pude crear «{}»: {error}", padre.display())))?;
        }
    }
    Ok(())
}

/// Crea un worktree en `path` con la rama nueva `branch` desde `base_ref`
/// (`git worktree add -b <branch> <path> <base_ref>`). La carpeta padre se
/// crea si falta; si `path` ya existe y no está vacía, da error.
pub fn create_worktree(repo: &Path, base_ref: &str, path: &Path, branch: &str) -> Result<Worktree> {
    let repo = repo_root(repo)?;
    if branch.trim().is_empty() {
        return Err(GitError::Fallo("la rama no puede ir vacía".to_string()));
    }
    if branch_exists(&repo, branch)? {
        return Err(GitError::RamaYaExiste(branch.to_string()));
    }
    preparar_destino(&repo, path)?;
    let estado = git(&repo).arg("worktree").arg("add").arg("-b").arg(branch).arg(path).arg(base_ref).output().map_err(|error| GitError::SinGit(error.to_string()))?;
    if !estado.status.success() {
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    Ok(Worktree { path: path.to_path_buf(), branch: Some(branch.to_string()), base: base_ref.to_string(), head: head_commit(path)? })
}

/// Crea un worktree suelto en `path` desde `base_ref` (`--detach`, sin rama).
#[allow(dead_code)]
pub fn create_detached(repo: &Path, base_ref: &str, path: &Path) -> Result<Worktree> {
    let repo = repo_root(repo)?;
    preparar_destino(&repo, path)?;
    let estado = git(&repo).arg("worktree").arg("add").arg("--detach").arg(path).arg(base_ref).output().map_err(|error| GitError::SinGit(error.to_string()))?;
    if !estado.status.success() {
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    Ok(Worktree { path: path.to_path_buf(), branch: None, base: base_ref.to_string(), head: head_commit(path)? })
}

/// Todos los worktrees del repo, con espacios en las rutas intactos (se lee
/// por prefijo de línea, no por columnas).
pub fn list_worktrees(repo: &Path) -> Result<Vec<WorktreeInfo>> {
    let raw = salida(repo, &["worktree", "list", "--porcelain"])?;
    let mut lista = Vec::new();
    let mut actual: Option<WorktreeInfo> = None;
    // La línea vacía cierra cada bloque; la extra del final cierra el último.
    for linea in String::from_utf8_lossy(&raw).lines().chain(std::iter::once("")) {
        if linea.is_empty() {
            if let Some(info) = actual.take() {
                lista.push(info);
            }
            continue;
        }
        if let Some(resto) = linea.strip_prefix("worktree ") {
            if let Some(info) = actual.take() {
                lista.push(info);
            }
            actual = Some(WorktreeInfo { path: PathBuf::from(resto), branch: None, head: None, bare: false, locked: false, prunable: false });
        } else if let Some(info) = actual.as_mut() {
            if let Some(resto) = linea.strip_prefix("HEAD ") {
                if !resto.is_empty() {
                    info.head = Some(resto.to_string());
                }
            } else if let Some(resto) = linea.strip_prefix("branch ") {
                info.branch = Some(resto.strip_prefix("refs/heads/").unwrap_or(resto).to_string());
            } else if linea == "detached" {
                info.branch = None;
            } else if linea == "bare" {
                info.bare = true;
            } else if linea == "locked" || linea.starts_with("locked ") {
                info.locked = true;
            } else if linea == "prunable" || linea.starts_with("prunable ") {
                info.prunable = true;
            }
        }
    }
    Ok(lista)
}

/// Cuánto suma y quita un archivo respecto de la base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub path: PathBuf,
    pub added: usize,
    pub removed: usize,
}

/// Cómo va un worktree respecto de `base_ref`: su rama, cuántos commits lleva
/// por encima (`ahead`) y cuántos le faltan de la base (`behind`), si está
/// sucio, lo que cambió respecto de la base con +/− y lo sin commitear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub dirty: bool,
    pub changed: Vec<FileStat>,
    pub uncommitted: Vec<PathBuf>,
}

/// `git diff --numstat -z base...HEAD`: lo que suma y quita cada archivo desde
/// el ancestro común hasta HEAD (los binarios van con `-`, o sea 0 y 0).
pub(super) fn parse_numstat(raw: &[u8]) -> Vec<FileStat> {
    let mut stats = Vec::new();
    let mut partes = raw.split(|b| *b == 0);
    while let Some(entrada) = partes.next() {
        if entrada.is_empty() {
            continue;
        }
        let texto = String::from_utf8_lossy(entrada);
        let mut campos = texto.splitn(3, '\t');
        let (Some(suma), Some(quita), Some(ruta)) = (campos.next(), campos.next(), campos.next()) else {
            continue;
        };
        let ruta = if ruta.is_empty() {
            // Renombre: vieja y nueva en las dos entradas siguientes.
            partes.next();
            match partes.next() {
                Some(nueva) => String::from_utf8_lossy(nueva).into_owned(),
                None => continue,
            }
        } else {
            ruta.to_string()
        };
        if ruta.is_empty() {
            continue;
        }
        stats.push(FileStat { path: PathBuf::from(ruta), added: suma.parse().unwrap_or(0), removed: quita.parse().unwrap_or(0) });
    }
    stats
}

pub fn status(path: &Path, base_ref: &str) -> Result<Status> {
    let branch = current_branch(path)?;
    // `base...HEAD`: a la izquierda lo que solo está en la base (behind), a la
    // derecha lo que solo está aquí (ahead).
    let rango = format!("{base_ref}...HEAD");
    let conteo = texto(&salida(path, &["rev-list", "--left-right", "--count", rango.as_str()])?);
    let mut partes = conteo.split_whitespace();
    let behind: usize = partes.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let ahead: usize = partes.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut diff = git(path);
    diff.args(["diff", "--numstat", "-z", rango.as_str()]);
    let changed = parse_numstat(&salida_cmd(&mut diff)?);
    // Una compilación o un caché sin seguimiento no son trabajo pendiente.
    let uncommitted = super::commit_guard::pendientes(path)?.trabajo;
    Ok(Status { branch, ahead, behind, dirty: !uncommitted.is_empty(), changed, uncommitted })
}

/// `git add -A` y `commit` si hay algo: devuelve el hash nuevo, o `None` si no
/// había cambios. Pone identidad por comando si el repo no tiene (sin tocar tu
/// configuración), para no fallar en máquinas limpias.
pub fn commit_all(path: &Path, message: &str) -> Result<Option<String>> {
    if message.trim().is_empty() {
        return Err(GitError::Fallo("escribe un mensaje para el commit".to_string()));
    }
    salida(path, &["add", "-A"])?;
    if !is_dirty(path)? {
        return Ok(None);
    }
    commit_index(path, message).map(Some)
}

/// Commitea lo que ya está en el índice y devuelve el hash.
pub(super) fn commit_index(path: &Path, message: &str) -> Result<String> {
    let mut cmd = git(path);
    identidad(&mut cmd, path);
    cmd.arg("commit").arg("-m").arg(message);
    salida_cmd(&mut cmd)?;
    head_commit(path)
}

/// Una rama en conflicto: la rama y los archivos que chocan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub branch: String,
    pub files: Vec<PathBuf>,
}

/// Lo que pasó al fusionar una rama (ver `merge_one`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Se fusionó con un commit de merge.
    Merged,
    /// Ya estaba fusionada: no se tocó nada.
    AlreadyMerged,
    /// Chocó: se abortó y el worktree queda limpio.
    Conflict(Conflict),
}

/// El resultado de `merge_all`: lo fusionado, lo que chocó y lo saltado, con
/// su motivo (`already_merged`, `no_existe`, `sin_cambios` o `nombre_vacio`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeReport {
    /// Lo que no quedó como se pidió en el worktree de integración.
    pub notes: Vec<String>,
    pub integration_branch: String,
    pub integration_path: PathBuf,
    pub merged: Vec<String>,
    pub conflicts: Vec<Conflict>,
    pub skipped: Vec<(String, String)>,
}

/// Los archivos en conflicto del worktree (`--diff-filter=U`), antes de abortar.
fn conflict_files(path: &Path) -> Result<Vec<PathBuf>> {
    Ok(nombres(&salida(path, &["diff", "--name-only", "--diff-filter=U"])?))
}

/// ¿Quedó una fusión a medias en `path` (hay `MERGE_HEAD`)?
pub(super) fn merge_in_progress(path: &Path) -> bool {
    git(path).args(["rev-parse", "-q", "--verify", "MERGE_HEAD"]).output().is_ok_and(|salida| salida.status.success())
}

/// Una fusión a medias es de quien la está resolviendo: ni se fusiona encima ni se aborta.
fn refuse_half_merge(path: &Path) -> Result<()> {
    if merge_in_progress(path) {
        return Err(GitError::Fallo(format!(
            "«{}» tiene una fusión a medias (MERGE_HEAD): no fusioné ni aborté nada. Termínala (resuelve y commitea) o córtala con `git merge --abort` en esa carpeta, y vuelve a pedir la integración",
            path.display()
        )));
    }
    Ok(())
}

/// Fusiona `branch` en el worktree de `path` (`merge --no-ff --no-edit`, con
/// mensaje «Fusionar <rama>»). Si ya estaba fusionada no toca nada; si choca,
/// aborta y devuelve el conflicto (el worktree siempre queda limpio). Con una
/// fusión a medias de antes, es un error y no se toca.
pub fn merge_one(path: &Path, branch: &str) -> Result<MergeOutcome> {
    if branch.trim().is_empty() {
        return Err(GitError::Fallo("la rama a fusionar no puede ir vacía".to_string()));
    }
    let repo = repo_root(path)?;
    if !branch_exists(&repo, branch)? {
        return Err(GitError::RamaNoExiste(branch.to_string()));
    }
    refuse_half_merge(path)?;
    if is_ancestor(path, branch, "HEAD")? {
        return Ok(MergeOutcome::AlreadyMerged);
    }
    let mensaje = format!("Fusionar {branch}");
    let estado = git(path).arg("merge").arg("--no-ff").arg("--no-edit").arg("-m").arg(mensaje).arg(branch).output().map_err(|error| GitError::SinGit(error.to_string()))?;
    if estado.status.success() {
        return Ok(MergeOutcome::Merged);
    }
    let archivos = conflict_files(path).unwrap_or_default();
    // Se aborta para dejar el worktree limpio, haya conflicto o no.
    let _ = git(path).args(["merge", "--abort"]).output();
    if archivos.is_empty() {
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    Ok(MergeOutcome::Conflict(Conflict { branch: branch.to_string(), files: archivos }))
}

/// Corta una fusión a medias en `path` (`merge --abort`).
pub fn abort_merge(path: &Path) -> Result<()> {
    salida(path, &["merge", "--abort"])?;
    Ok(())
}

/// El worktree de integración en `integration_path` con `integration_branch`
/// desde `base_ref`: si ya está registrado se reutiliza (con la misma rama);
/// si la rama existe se engancha; si no, se crea desde `base_ref`.
fn ensure_integration(repo: &Path, base_ref: &str, integration_path: &Path, integration_branch: &str) -> Result<()> {
    if integration_branch.trim().is_empty() {
        return Err(GitError::Fallo("la rama de integración no puede ir vacía".to_string()));
    }
    let real = enderezar(integration_path);
    if let Some(info) = list_worktrees(repo)?.iter().find(|w| enderezar(&w.path) == real) {
        if info.branch.as_deref() == Some(integration_branch) {
            return Ok(());
        }
        return Err(GitError::Fallo(format!("«{}» ya es un worktree con otra rama: usa otra carpeta", integration_path.display())));
    }
    preparar_destino(repo, integration_path)?;
    let estado = if branch_exists(repo, integration_branch)? {
        // La rama ya existe (de una corrida anterior): se engancha sin moverla.
        git(repo).arg("worktree").arg("add").arg(integration_path).arg(integration_branch).output()
    } else {
        git(repo).arg("worktree").arg("add").arg("-b").arg(integration_branch).arg(integration_path).arg(base_ref).output()
    }
    .map_err(|error| GitError::SinGit(error.to_string()))?;
    if !estado.status.success() {
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    Ok(())
}

/// Cuántos commits lleva `hasta` por encima de `desde` (`desde..hasta`).
fn commits_entre(repo: &Path, desde: &str, hasta: &str) -> Result<usize> {
    let rango = format!("{desde}..{hasta}");
    Ok(texto(&salida(repo, &["rev-list", "--count", rango.as_str()])?).parse().unwrap_or(0))
}

/// Fusiona las ramas en el worktree de integración, en el orden dado, sin
/// tocar el checkout del usuario (todo corre con `-C` en la integración):
/// crea el worktree si no existe, fusiona una por una con `merge --no-ff`, y
/// si una choca la aborta, la anota y sigue con las demás. Es idempotente: lo
/// ya fusionado se salta como `already_merged`.
#[allow(dead_code)]
pub fn merge_all(repo: &Path, base_ref: &str, integration_branch: &str, integration_path: &Path, branches: &[String]) -> Result<MergeReport> {
    let repo = repo_root(repo)?;
    ensure_integration(&repo, base_ref, integration_path, integration_branch)?;
    // Antes de la primera rama: con todas saltadas también tiene que avisar.
    refuse_half_merge(integration_path)?;
    let mut report = MergeReport { integration_branch: integration_branch.to_string(), integration_path: integration_path.to_path_buf(), merged: Vec::new(), conflicts: Vec::new(), skipped: Vec::new(), notes: Vec::new() };
    // Sin duplicados, en el orden dado.
    let mut pendientes: Vec<String> = Vec::new();
    for rama in branches {
        if !pendientes.iter().any(|vista| vista == rama) {
            pendientes.push(rama.clone());
        }
    }
    for rama in &pendientes {
        if rama.trim().is_empty() {
            report.skipped.push((rama.clone(), "nombre_vacio".to_string()));
            continue;
        }
        if !branch_exists(&repo, rama)? {
            report.skipped.push((rama.clone(), "no_existe".to_string()));
            continue;
        }
        if commits_entre(&repo, base_ref, rama)? == 0 {
            report.skipped.push((rama.clone(), "sin_cambios".to_string()));
            continue;
        }
        match merge_one(integration_path, rama)? {
            MergeOutcome::Merged => report.merged.push(rama.clone()),
            MergeOutcome::AlreadyMerged => report.skipped.push((rama.clone(), "already_merged".to_string())),
            MergeOutcome::Conflict(conflicto) => report.conflicts.push(conflicto),
        }
    }
    Ok(report)
}

/// La versión de git (`--version`), o `None` si no se entiende.
fn git_version(repo: &Path) -> Option<(u32, u32)> {
    let salida = git(repo).arg("--version").output().ok()?;
    if !salida.status.success() {
        return None;
    }
    let numero = texto(&salida.stdout).strip_prefix("git version ")?.to_string();
    let mut partes = numero.split('.');
    Some((partes.next()?.parse().ok()?, partes.next().unwrap_or("0").parse().ok()?))
}

static VISTA: AtomicU64 = AtomicU64::new(0);

/// Cuándo se pidió, en nanosegundos (para nombrar temporales únicos con el pid).
fn ahora_nanos() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Detecta conflictos con `git merge-tree --write-tree` (git 2.38+), sin crear
/// ramas ni commits ni tocar ningún checkout: fusiona en memoria cada rama
/// sobre el resultado anterior, como `merge_all`. Los archivos en conflicto son
/// los que tocan ambas partes respecto de su base común (si chocan contra la
/// base misma, los que toca la rama). Devuelve `None` si el git no lo soporta
/// o algo no se puede interpretar: ahí prueba el worktree temporal.
fn vista_previa_merge_tree(repo: &Path, base: &str, ramas: &[String]) -> Option<Vec<Conflict>> {
    if !git_version(repo).is_some_and(|version| version >= (2, 38)) {
        return None;
    }
    let mut ours = base.to_string();
    // Lo que ya tocan las ramas aceptadas (para cruzar con la que choca).
    let mut tocados: Vec<PathBuf> = Vec::new();
    let mut conflictos = Vec::new();
    for rama in ramas {
        let comun = texto(&salida(repo, &["merge-base", ours.as_str(), rama.as_str()]).ok()?);
        if comun.is_empty() {
            return None;
        }
        let mut cmd = git(repo);
        cmd.arg("merge-tree").arg("--write-tree").arg(ours.as_str()).arg(rama.as_str()).arg(comun.as_str());
        let estado = cmd.output().ok()?;
        let stdout = String::from_utf8_lossy(&estado.stdout).into_owned();
        if !estado.status.success() && !stdout.contains("<<<<<<<") {
            return None;
        }
        let de_rama = nombres(&salida(repo, &["diff", "--name-only", comun.as_str(), rama.as_str()]).ok()?);
        if stdout.contains("<<<<<<<") {
            let mut archivos: Vec<PathBuf> = de_rama.iter().filter(|ruta| tocados.contains(ruta)).cloned().collect();
            if archivos.is_empty() {
                archivos = de_rama;
            }
            archivos.sort();
            conflictos.push(Conflict { branch: rama.clone(), files: archivos });
            continue;
        }
        let arbol = stdout.lines().map(str::trim).find(|linea| linea.len() >= 40 && linea.chars().all(|c| c.is_ascii_hexdigit()))?;
        ours = arbol.to_string();
        for ruta in de_rama {
            if !tocados.contains(&ruta) {
                tocados.push(ruta);
            }
        }
    }
    Some(conflictos)
}

/// Detecta los mismos conflictos con fusiones de verdad en un worktree suelto
/// temporal (que se borra al terminar). Crea commits temporales sobre el
/// HEAD suelto para acumular como `merge_all`: quedan colgando y se van con
/// la próxima recolección de git; no crea ramas ni mueve ningún commit
/// existente.
fn vista_previa_temporal(repo: &Path, base: &str, ramas: &[String]) -> Result<Vec<Conflict>> {
    let tmp = std::env::temp_dir().join(format!("atic-vista-{}-{}-{}", std::process::id(), ahora_nanos(), VISTA.fetch_add(1, Ordering::Relaxed)));
    let estado = git(repo).arg("worktree").arg("add").arg("--detach").arg(&tmp).arg(base).output().map_err(|error| GitError::SinGit(error.to_string()))?;
    if !estado.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    let resultado: Result<Vec<Conflict>> = (|| {
        let mut conflictos = Vec::new();
        for rama in ramas {
            let estado = git(&tmp).arg("merge").arg("--no-commit").arg("--no-ff").arg(rama).output().map_err(|error| GitError::SinGit(error.to_string()))?;
            if estado.status.success() {
                if is_dirty(&tmp)? {
                    let mut cmd = git(&tmp);
                    identidad(&mut cmd, repo);
                    cmd.arg("commit").arg("-m").arg("vista previa de Atic (temporal)");
                    salida_cmd(&mut cmd)?;
                }
                continue;
            }
            let archivos = conflict_files(&tmp).unwrap_or_default();
            let _ = git(&tmp).args(["merge", "--abort"]).output();
            conflictos.push(Conflict { branch: rama.clone(), files: archivos });
        }
        Ok(conflictos)
    })();
    // Limpieza aunque algo fallara: quitar el worktree y su carpeta.
    let _ = git(repo).arg("worktree").arg("remove").arg("--force").arg(&tmp).output();
    let _ = git(repo).args(["worktree", "prune"]).output();
    let _ = std::fs::remove_dir_all(&tmp);
    resultado
}

/// Dice qué ramas chocarían al fusionarse sobre `base_ref`, en el orden dado,
/// sin modificar nada del repo (ni ramas, ni commits existentes, ni checkouts):
/// con git 2.38+ usa `merge-tree --write-tree` en memoria; si no lo hay, un
/// worktree temporal descartable (ver `vista_previa_temporal`). Las ramas que
/// no existen se ignoran (`merge_all` las marca `no_existe`).
#[allow(dead_code)]
pub fn preview_conflicts(repo: &Path, base_ref: &str, branches: &[String]) -> Result<Vec<Conflict>> {
    let repo = repo_root(repo)?;
    let mut validas = Vec::new();
    for rama in branches {
        if branch_exists(&repo, rama)? {
            validas.push(rama.clone());
        }
    }
    if let Some(conflictos) = vista_previa_merge_tree(&repo, base_ref, &validas) {
        return Ok(conflictos);
    }
    vista_previa_temporal(&repo, base_ref, &validas)
}

/// Quita el worktree de `path` (`worktree remove`, con `--force` solo si
/// `force`; después `worktree prune`). Antes valida que sea un worktree
/// registrado del repo y nunca borra el principal. Sin `force`, las compilaciones y los
/// cachés sin seguimiento no lo frenan (ver `commit_guard::purgar`); lo demás sí.
pub fn remove_worktree(repo: &Path, path: &Path, force: bool) -> Result<()> {
    let repo = repo_root(repo)?;
    let real = enderezar(path);
    if real == enderezar(&repo) {
        return Err(GitError::EsPrincipal);
    }
    if !list_worktrees(&repo)?.iter().any(|w| enderezar(&w.path) == real) {
        return Err(GitError::NoEsWorktree(path.display().to_string()));
    }
    let mut cmd = git(&repo);
    cmd.arg("worktree").arg("remove");
    if force {
        cmd.arg("--force");
    } else {
        super::commit_guard::purgar(path);
    }
    cmd.arg(path);
    let estado = cmd.output().map_err(|error| GitError::SinGit(error.to_string()))?;
    if !estado.status.success() {
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    let _ = git(&repo).args(["worktree", "prune"]).output();
    super::worktree_siblings::released(path);
    Ok(())
}

/// Vuelve a crear en `path` el worktree de un hijo que se quitó: con su rama si
/// sigue, y si no (cayó por estar fusionada) la crea de nuevo desde `base_ref`.
/// Nunca duplica ramas. Devuelve si hubo que partir de la base.
pub fn restore_worktree(repo: &Path, base_ref: &str, path: &Path, branch: &str) -> Result<bool> {
    let repo = repo_root(repo)?;
    // Si la carpeta la borraron a mano, su registro viejo bloquea el `add`: se quita solo ese
    // (falla sin más si no había registro).
    if !path.exists() {
        let _ = git(&repo).arg("worktree").arg("remove").arg("--force").arg(path).output();
    }
    if !branch_exists(&repo, branch)? {
        create_worktree(&repo, base_ref, path, branch)?;
        return Ok(true);
    }
    preparar_destino(&repo, path)?;
    let estado = git(&repo).arg("worktree").arg("add").arg(path).arg(branch).output().map_err(|error| GitError::SinGit(error.to_string()))?;
    if !estado.status.success() {
        return Err(fallo_estado(estado.status, &estado.stderr));
    }
    Ok(false)
}

/// La descripción de una rama (`git config branch.<rama>.description`): git la borra con ella.
pub fn branch_description(repo: &Path, branch: &str) -> Option<String> {
    let raw = salida(repo, &["config", "--local", "--get", format!("branch.{branch}.description").as_str()]).ok()?;
    Some(texto(&raw)).filter(|text| !text.is_empty())
}

pub fn describe_branch(repo: &Path, branch: &str, text: &str) -> Result<()> {
    salida(repo, &["config", "--local", format!("branch.{branch}.description").as_str(), text])?;
    Ok(())
}

/// Borra la rama (`-d`, o `-D` si `force`). No borra la que tiene en uso algún
/// worktree (incluido el principal).
pub fn delete_branch(repo: &Path, branch: &str, force: bool) -> Result<()> {
    if branch.trim().is_empty() {
        return Err(GitError::Fallo("la rama no puede ir vacía".to_string()));
    }
    let repo = repo_root(repo)?;
    if !branch_exists(&repo, branch)? {
        return Err(GitError::RamaNoExiste(branch.to_string()));
    }
    if list_worktrees(&repo)?.iter().any(|w| w.branch.as_deref() == Some(branch)) {
        return Err(GitError::Fallo(format!("la rama «{branch}» está en uso en un worktree: quítalo primero")));
    }
    salida(&repo, &["branch", if force { "-D" } else { "-d" }, branch])?;
    Ok(())
}

/// Limpia los metadatos de worktrees que ya no están (`worktree prune`).
#[allow(dead_code)]
pub fn prune_stale(repo: &Path) -> Result<()> {
    let repo = repo_root(repo)?;
    salida(&repo, &["worktree", "prune"])?;
    Ok(())
}

/// Quita el worktree y, si su rama quedó fusionada fuera de las ramas de
/// hijos, la borra con `git branch -d` (nunca `-D`); si no, la conserva, salvo
/// que `keep_branch_if_unmerged` sea `false` (ahí la borra con `-D`). El
/// worktree sucio no se quita (git avisa).
pub fn cleanup(repo: &Path, worktree: &Worktree, keep_branch_if_unmerged: bool) -> Result<()> {
    let repo = repo_root(repo)?;
    remove_worktree(&repo, &worktree.path, false)?;
    let Some(branch) = worktree.branch.as_deref() else {
        return Ok(());
    };
    // La base misma no se borra.
    if branch == worktree.base {
        return Ok(());
    }
    let fusionada = branch_merged(&repo, branch).unwrap_or(false);
    if fusionada || !keep_branch_if_unmerged {
        match delete_branch(&repo, branch, !fusionada) {
            Ok(()) => Ok(()),
            // Si ya no está, el objetivo se cumplió igual.
            Err(GitError::RamaNoExiste(_)) => Ok(()),
            // La carpeta ya está fuera y el trabajo a salvo en su rama: si
            // `-d` se niega (fusionada en otra rama, no en este HEAD), se
            // conserva la rama en vez de fallar a medias.
            Err(_) if fusionada => Ok(()),
            Err(otro) => Err(otro),
        }
    } else {
        Ok(())
    }
}

/// La ruta resuelta (con `..` y enlaces resueltos) si cuelga de `base`; si no,
/// error. Las relativas van contra el directorio actual y las que aún no
/// existen se resuelven por su ancestro real más cercano: un enlace dentro que
/// apunte fuera se rechaza igual.
pub fn ensure_inside(base: &Path, path: &Path) -> Result<PathBuf> {
    let base_real = canonical(base).map_err(|_| GitError::Fallo(format!("la carpeta base no existe: {}", base.display())))?;
    let absoluta = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path) };
    let mut ancestro: &Path = &absoluta;
    let mut cuelga: Vec<std::ffi::OsString> = Vec::new();
    let real = loop {
        if let Ok(real) = canonical(ancestro) {
            break real;
        }
        match (ancestro.parent(), ancestro.file_name()) {
            (Some(padre), Some(nombre)) => {
                cuelga.push(nombre.to_os_string());
                ancestro = padre;
            }
            _ => return Err(GitError::Fallo(format!("no pude resolver «{}»", path.display()))),
        }
    };
    let mut resuelta = real;
    for parte in cuelga.iter().rev() {
        resuelta.push(parte);
    }
    let resuelta = normalizar(&resuelta);
    if resuelta.starts_with(&base_real) {
        Ok(resuelta)
    } else {
        Err(GitError::FueraDeBase(path.display().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_prefijo_verbatim_de_windows_se_quita() {
        assert_eq!(quitar_verbatim(r"\\?\C:\Users\a\repo").as_deref(), Some(r"C:\Users\a\repo"));
        assert_eq!(quitar_verbatim(r"\\?\UNC\server\share\repo").as_deref(), Some(r"\\server\share\repo"));
        assert_eq!(quitar_verbatim(r"C:\Users\a\repo"), None);
        assert_eq!(quitar_verbatim("/tmp/repo"), None);
    }

    macro_rules! repo_o_salta {
        () => {
            match repo_temporal() {
                Some(dir) => dir,
                None => {
                    eprintln!("salta: git no está instalado");
                    return;
                }
            }
        };
    }

    static SIGUIENTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// ¿Está git instalado? Si no, los tests se saltan (avisan, no fallan).
    fn git_disponible() -> bool {
        Command::new("git").arg("--version").output().is_ok_and(|salida| salida.status.success())
    }

    /// Un repo git temporal con un commit, solo para el test. Quien lo pide lo
    /// borra con `limpiar`: nunca se toca un repo real ni los datos del usuario.
    fn repo_temporal() -> Option<PathBuf> {
        if !git_disponible() {
            return None;
        }
        let n = SIGUIENTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("atic-wt-repo-{}-{}", std::process::id(), n));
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

    /// Una carpeta hermana bajo el temporal, con nombre único (para worktrees
    /// fuera del repo).
    fn hermano(nombre: &str) -> PathBuf {
        let n = SIGUIENTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("atic-wt-{nombre}-{pid}-{n}", nombre = nombre, pid = std::process::id(), n = n))
    }

    /// Corre git en `dir` y exige éxito (para armar el escenario del test).
    fn gg(dir: &Path, args: &[&str]) -> String {
        let salida = git(dir).args(args).output().expect("git para el test");
        assert!(salida.status.success(), "git {args:?} falló: {}", String::from_utf8_lossy(&salida.stderr));
        String::from_utf8_lossy(&salida.stdout).trim().to_string()
    }

    /// Borra el temporal del test: primero los worktrees registrados (con
    /// `--force`, son todos del test) y después el repo.
    fn limpiar(dir: &Path) {
        if let Ok(lista) = list_worktrees(dir) {
            let raiz = repo_root(dir).unwrap_or_else(|_| dir.to_path_buf());
            for info in lista {
                if enderezar(&info.path) != enderezar(&raiz) {
                    let _ = remove_worktree(dir, &info.path, true);
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Tres ramas desde la base: `rama-a` (un archivo aparte), `rama-b` y
    /// `rama-c` (la misma línea del mismo archivo: chocan entre sí).
    fn armar_conflicto(dir: &Path, base: &str) {
        std::fs::write(dir.join("compartido.txt"), "uno\ndos\ntres\n").unwrap();
        gg(dir, &["add", "-A"]);
        gg(dir, &["commit", "-m", "compartido"]);
        gg(dir, &["checkout", "-b", "rama-a"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        gg(dir, &["add", "-A"]);
        gg(dir, &["commit", "-m", "a"]);
        gg(dir, &["checkout", base]);
        gg(dir, &["checkout", "-b", "rama-b"]);
        std::fs::write(dir.join("compartido.txt"), "uno\nB\ntres\n").unwrap();
        gg(dir, &["add", "-A"]);
        gg(dir, &["commit", "-m", "b"]);
        gg(dir, &["checkout", base]);
        gg(dir, &["checkout", "-b", "rama-c"]);
        std::fs::write(dir.join("compartido.txt"), "uno\nC\ntres\n").unwrap();
        gg(dir, &["add", "-A"]);
        gg(dir, &["commit", "-m", "c"]);
    }

    #[test]
    fn una_fusion_a_medias_no_se_toca() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        armar_conflicto(&dir, &base);
        gg(&dir, &["checkout", "rama-b"]);
        // Alguien quedó resolviendo `rama-c`: hay MERGE_HEAD y marcadores.
        let choque = git(&dir).args(["merge", "--no-ff", "rama-c"]).output().unwrap();
        assert!(!choque.status.success(), "tenían que chocar");
        let error = merge_one(&dir, "rama-a").expect_err("con una fusión a medias no se fusiona");
        assert!(error.to_string().contains("MERGE_HEAD"), "{error}");
        assert!(merge_in_progress(&dir), "la fusión a medias sigue ahí");
        assert!(std::fs::read_to_string(dir.join("compartido.txt")).unwrap().contains("<<<<<<<"));
        limpiar(&dir);
    }

    #[test]
    fn slug_deja_ramas_validas() {
        assert_eq!(slug("Mi Tarea Ñoña 123!"), "mi-tarea-nona-123");
        assert_eq!(slug("ÁÉÍÓÚÜÑÇ"), "aeiouunc");
        assert_eq!(slug("a/b\\c:d"), "a-b-c-d");
        assert_eq!(slug("  ---  "), "rama");
        assert_eq!(slug(""), "rama");
        let largo = slug(&"x".repeat(100));
        assert_eq!(largo.chars().count(), 48);
        assert_eq!(branch_name("Main", "Ana", "Mi tarea!"), "atic/main/ana-mi-tarea");
    }

    #[test]
    fn raiz_rama_y_limpieza_basicas() {
        let dir = repo_o_salta!();
        assert!(is_git_repo(&dir));
        let base = current_branch(&dir).unwrap().expect("rama base");
        // La raíz se ve igual desde una subcarpeta.
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(repo_root(&sub).unwrap(), repo_root(&dir).unwrap());
        // HEAD suelto: sin rama, pero con commit.
        gg(&dir, &["checkout", "--detach", "HEAD"]);
        assert_eq!(current_branch(&dir).unwrap(), None);
        assert!(!head_commit(&dir).unwrap().is_empty());
        gg(&dir, &["checkout", base.as_str()]);
        assert!(!is_dirty(&dir).unwrap());
        // Fuera de git no hay repo.
        let fresco = hermano("nogit");
        std::fs::create_dir_all(&fresco).unwrap();
        assert!(!is_git_repo(&fresco));
        assert!(matches!(repo_root(&fresco), Err(GitError::NoEsRepo(_))));
        let _ = std::fs::remove_dir_all(&fresco);
        limpiar(&dir);
    }

    #[test]
    fn crea_worktree_en_rama_nueva() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        let destino = hermano("hijo");
        let wt = create_worktree(&dir, &base, &destino, "atic/main/ana-hola").unwrap();
        assert_eq!(wt.branch.as_deref(), Some("atic/main/ana-hola"));
        assert!(destino.join("base.txt").exists());
        assert_eq!(current_branch(&destino).unwrap().as_deref(), Some("atic/main/ana-hola"));
        // Desde el worktree se ve la misma raíz.
        assert_eq!(repo_root(&destino).unwrap(), repo_root(&dir).unwrap());
        // La misma rama dos veces: error claro.
        let destino2 = hermano("hijo2");
        assert!(matches!(create_worktree(&dir, &base, &destino2, "atic/main/ana-hola"), Err(GitError::RamaYaExiste(_))));
        // Destino no vacío: error sin tocar nada.
        std::fs::create_dir_all(&destino2).unwrap();
        std::fs::write(destino2.join("algo.txt"), "x").unwrap();
        assert!(matches!(create_worktree(&dir, &base, &destino2, "otra-rama"), Err(GitError::CarpetaNoVacia(_))));
        assert!(!branch_exists(&dir, "otra-rama").unwrap());
        let _ = std::fs::remove_dir_all(&destino2);
        limpiar(&dir);
    }

    #[test]
    fn rama_unica_agrega_sufijo() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        gg(&dir, &["checkout", "-b", "hola"]);
        gg(&dir, &["checkout", base.as_str()]);
        assert_eq!(unique_branch(&dir, "hola"), "hola-2");
        assert_eq!(unique_branch(&dir, "otra"), "otra");
        gg(&dir, &["checkout", "-b", "hola-2"]);
        gg(&dir, &["checkout", base.as_str()]);
        assert_eq!(unique_branch(&dir, "hola"), "hola-3");
        assert_eq!(unique_branch(&dir, "hola-2"), "hola-3");
        limpiar(&dir);
    }

    #[test]
    fn estado_adelante_atras_y_cambiados() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        gg(&dir, &["checkout", "-b", "hija"]);
        std::fs::write(dir.join("hija.txt"), "hola\n").unwrap();
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "hija"]);
        gg(&dir, &["checkout", base.as_str()]);
        std::fs::write(dir.join("base.txt"), "base\notra\n").unwrap();
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "avanza base"]);
        gg(&dir, &["checkout", "hija"]);
        let estado = status(&dir, base.as_str()).unwrap();
        assert_eq!(estado.branch.as_deref(), Some("hija"));
        assert_eq!((estado.ahead, estado.behind), (1, 1));
        assert_eq!(estado.changed, vec![FileStat { path: PathBuf::from("hija.txt"), added: 1, removed: 0 }]);
        assert!(!estado.dirty);
        // Sin commitear: sucio, con el archivo en la lista.
        std::fs::write(dir.join("hija.txt"), "hola\notra\n").unwrap();
        assert!(is_dirty(&dir).unwrap());
        assert!(entradas(&dir).unwrap().iter().any(|e| e.path == Path::new("hija.txt")));
        let estado2 = status(&dir, base.as_str()).unwrap();
        assert!(estado2.dirty);
        assert!(estado2.uncommitted.contains(&PathBuf::from("hija.txt")));
        limpiar(&dir);
    }

    #[test]
    fn commit_all_solo_si_hay_cambios() {
        let dir = repo_o_salta!();
        assert!(commit_all(&dir, "  ").is_err());
        assert_eq!(commit_all(&dir, "nada").unwrap(), None);
        std::fs::write(dir.join("nuevo.txt"), "nuevo\n").unwrap();
        let hash = commit_all(&dir, "agrega nuevo").unwrap().expect("hash");
        assert!(hash.len() >= 40 && hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(head_commit(&dir).unwrap(), hash);
        assert!(!is_dirty(&dir).unwrap());
        limpiar(&dir);
    }

    #[test]
    fn fusion_integra_dos_y_marca_una() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        armar_conflicto(&dir, &base);
        let head_antes = head_commit(&dir).unwrap();
        let rama_antes = current_branch(&dir).unwrap();
        let integ = hermano("integracion");
        let ramas = ["rama-a".to_string(), "rama-b".to_string(), "rama-c".to_string()];
        let report = merge_all(&dir, &base, "atic/integracion/prueba", &integ, &ramas).unwrap();
        assert_eq!(report.merged, vec!["rama-a".to_string(), "rama-b".to_string()]);
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(report.conflicts[0].branch, "rama-c");
        assert!(report.conflicts[0].files.contains(&PathBuf::from("compartido.txt")));
        assert!(report.skipped.is_empty());
        // La integración trae lo fusionado y queda limpia, sin fusión a medias.
        assert!(integ.join("a.txt").exists());
        assert!(texto(&std::fs::read(integ.join("compartido.txt")).unwrap()).contains('B'));
        assert!(!is_dirty(&integ).unwrap());
        let a_medias = git(&integ).args(["rev-parse", "--verify", "MERGE_HEAD"]).output().map(|salida| salida.status.success()).unwrap_or(false);
        assert!(!a_medias, "quedó una fusión a medias");
        // El checkout original no se movió ni se ensució.
        assert_eq!(current_branch(&dir).unwrap(), rama_antes);
        assert_eq!(head_commit(&dir).unwrap(), head_antes);
        assert!(!is_dirty(&dir).unwrap());
        // Idempotente: la segunda vez lo ya fusionado va a `already_merged` y la que chocaba
        // vuelve a chocar (sigue sin poder fusionarse), sin dejar nada a medias.
        let otra = merge_all(&dir, &base, "atic/integracion/prueba", &integ, &ramas).unwrap();
        assert!(otra.merged.is_empty());
        assert_eq!(otra.conflicts.len(), 1);
        assert_eq!(otra.conflicts[0].branch, "rama-c");
        assert_eq!(otra.skipped.len(), 2);
        assert!(otra.skipped.iter().all(|(_, motivo)| motivo == "already_merged"));
        assert!(!is_dirty(&integ).unwrap());
        limpiar(&dir);
    }

    #[test]
    fn vista_previa_detecta_lo_mismo() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        armar_conflicto(&dir, &base);
        let antes_refs = gg(&dir, &["for-each-ref"]);
        let antes_n = gg(&dir, &["rev-list", "--all", "--count"]);
        let ramas = ["rama-a".to_string(), "rama-b".to_string(), "rama-c".to_string()];
        let conflictos = preview_conflicts(&dir, &base, &ramas).unwrap();
        assert_eq!(conflictos.len(), 1);
        assert_eq!(conflictos[0].branch, "rama-c");
        assert!(conflictos[0].files.contains(&PathBuf::from("compartido.txt")));
        // Sin ramas ni commits nuevos, sin worktrees de más.
        assert_eq!(gg(&dir, &["for-each-ref"]), antes_refs);
        assert_eq!(gg(&dir, &["rev-list", "--all", "--count"]), antes_n);
        assert_eq!(list_worktrees(&dir).unwrap().len(), 1);
        limpiar(&dir);
    }

    #[test]
    fn fusionada_de_verdad_mira_el_checkout_y_otras_ramas() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        gg(&dir, &["checkout", "-b", "hija"]);
        std::fs::write(dir.join("hija.txt"), "hola\n").unwrap();
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "hija"]);
        gg(&dir, &["checkout", base.as_str()]);
        assert!(!branch_merged(&dir, "hija").unwrap(), "sin fusionar no vale");
        // Otra rama de hijo que la contenga no cuenta.
        gg(&dir, &["checkout", "-b", "atic/copia", "hija"]);
        gg(&dir, &["checkout", base.as_str()]);
        assert!(!branch_merged(&dir, "hija").unwrap(), "solo en ramas atic/ no vale");
        // Fusionada a mano en una rama normal, sin pasar por el checkout: vale.
        gg(&dir, &["checkout", "-b", "release"]);
        gg(&dir, &["merge", "--no-ff", "--no-edit", "-m", "Fusionar hija", "hija"]);
        gg(&dir, &["checkout", base.as_str()]);
        assert!(branch_merged(&dir, "hija").unwrap(), "fusionada en otra rama vale");
        assert!(unmerged_commits(&dir, "hija").unwrap() >= 1);
        // Fusionada en el checkout: también vale (y ya no debe nada).
        gg(&dir, &["merge", "--ff-only", "release"]);
        assert!(branch_merged(&dir, "hija").unwrap());
        assert_eq!(unmerged_commits(&dir, "hija").unwrap(), 0);
        // La que no existe no tiene nada que conservar.
        assert!(branch_merged(&dir, "rama-que-no-existe").unwrap());
        limpiar(&dir);
    }

    #[test]
    fn borrar_cuida_la_rama() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        // Rama con un commit sin fusionar, en su worktree.
        let destino = hermano("borrar1");
        let wt = create_worktree(&dir, &base, &destino, "feature-x").unwrap();
        std::fs::write(destino.join("f.txt"), "f\n").unwrap();
        commit_all(&destino, "trabajo").unwrap().expect("commit");
        // Conservarla: quita el worktree pero no la rama.
        cleanup(&dir, &wt, true).unwrap();
        assert!(!destino.exists());
        assert!(branch_exists(&dir, "feature-x").unwrap());
        // Fusionada en la base: la quita con el worktree.
        gg(&dir, &["merge", "--no-ff", "--no-edit", "-m", "Fusionar feature-x", "feature-x"]);
        let destino2 = hermano("borrar2");
        let estado = git(&dir).arg("worktree").arg("add").arg(&destino2).arg("feature-x").output().expect("git");
        assert!(estado.status.success());
        let wt2 = Worktree { path: destino2.clone(), branch: Some("feature-x".to_string()), base: base.clone(), head: head_commit(&destino2).unwrap() };
        cleanup(&dir, &wt2, true).unwrap();
        assert!(!destino2.exists());
        assert!(!branch_exists(&dir, "feature-x").unwrap());
        // El principal y lo ajeno no se tocan.
        assert!(matches!(remove_worktree(&dir, &dir, false), Err(GitError::EsPrincipal)));
        assert!(matches!(remove_worktree(&dir, &std::env::temp_dir(), false), Err(GitError::NoEsWorktree(_))));
        prune_stale(&dir).unwrap();
        limpiar(&dir);
    }

    #[test]
    fn lista_worktrees_con_espacios() {
        let dir = repo_o_salta!();
        let base = current_branch(&dir).unwrap().expect("rama base");
        let n = SIGUIENTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let con_espacios = std::env::temp_dir().join(format!("atic wt con espacios {} {}", std::process::id(), n));
        let wt = create_detached(&dir, &base, &con_espacios).unwrap();
        assert!(wt.branch.is_none());
        let lista = list_worktrees(&dir).unwrap();
        let info = lista.iter().find(|w| enderezar(&w.path) == enderezar(&con_espacios)).expect("el worktree con espacios sale en la lista");
        assert!(info.branch.is_none());
        assert!(info.head.is_some());
        assert!(!info.bare && !info.locked && !info.prunable);
        limpiar(&dir);
    }

    #[test]
    fn dentro_rechaza_escapes() {
        let dir = repo_o_salta!();
        let base = dir.join("base");
        std::fs::create_dir_all(&base).unwrap();
        // Dentro (aunque aún no exista) pasa, resuelta.
        assert_eq!(ensure_inside(&base, &base.join("hijo")).unwrap(), enderezar(&base).join("hijo"));
        // Con `..` hacia fuera, no.
        assert!(matches!(ensure_inside(&base, &base.join("..").join("escape")), Err(GitError::FueraDeBase(_))));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let fuera = dir.join("fuera");
            std::fs::create_dir_all(&fuera).unwrap();
            let enlace = base.join("enlace");
            if symlink(&fuera, &enlace).is_ok() {
                // El enlace vive dentro pero apunta fuera: se rechaza.
                assert!(matches!(ensure_inside(&base, &enlace), Err(GitError::FueraDeBase(_))));
            } else {
                eprintln!("salta: no se pudo crear el enlace");
            }
        }
        limpiar(&dir);
    }

    #[test]
    fn sin_commits_no_hay_desde_donde_partir() {
        let dir = repo_o_salta!();
        // Con commits sí hay desde dónde partir.
        assert!(has_commits(&dir));
        assert!(!is_bare_repo(&dir));
        limpiar(&dir);
        // Recién `init`, sin commits: HEAD sin nacer.
        if !git_disponible() {
            eprintln!("salta: git no está instalado");
            return;
        }
        let n = SIGUIENTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let vacio = std::env::temp_dir().join(format!("atic-wt-vacio-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vacio);
        std::fs::create_dir_all(&vacio).unwrap();
        gg(&vacio, &["init"]);
        assert!(!has_commits(&vacio));
        assert!(!is_bare_repo(&vacio));
        // Sin rama nombrable todavía: `current_branch` nombra la que nacerá.
        let rama = current_branch(&vacio).unwrap();
        assert!(rama.is_some(), "el init nombra la rama sin nacer");
        assert!(head_commit(&vacio).is_err(), "sin commits no hay hash");
        let _ = std::fs::remove_dir_all(&vacio);
    }

    #[test]
    fn desde_head_suelto_se_crea_igual() {
        let dir = repo_o_salta!();
        let sha = head_commit(&dir).unwrap();
        gg(&dir, &["checkout", "--detach", "HEAD"]);
        assert_eq!(current_branch(&dir).unwrap(), None);
        assert_eq!(head_commit(&dir).unwrap(), sha);
        // Crear el worktree desde el SHA del HEAD suelto funciona.
        let destino = hermano("suelto");
        let wt = create_worktree(&dir, &sha, &destino, "atic/test/suelto-uno").unwrap();
        assert_eq!(wt.branch.as_deref(), Some("atic/test/suelto-uno"));
        assert_eq!(wt.base, sha);
        assert!(destino.join("base.txt").exists());
        let _ = remove_worktree(&dir, &destino, true);
        limpiar(&dir);
    }

    #[test]
    fn el_bare_se_detecta() {
        if !git_disponible() {
            eprintln!("salta: git no está instalado");
            return;
        }
        let dir = repo_o_salta!();
        let n = SIGUIENTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bare = std::env::temp_dir().join(format!("atic-wt-bare-{pid}-{n}", pid = std::process::id(), n = n));
        let estado = std::process::Command::new("git")
            .arg("clone")
            .arg("--bare")
            .arg(&dir)
            .arg(&bare)
            .output()
            .expect("git clone --bare para el test");
        assert!(estado.status.success(), "git clone --bare falló: {}", String::from_utf8_lossy(&estado.stderr));
        assert!(is_bare_repo(&bare));
        assert!(has_commits(&bare));
        let _ = std::fs::remove_dir_all(&bare);
        limpiar(&dir);
    }
}
