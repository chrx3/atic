//! Los repos vecinos que un proyecto usa por ruta relativa (`../otro-repo`), para
//! que el worktree de un subagente compile igual que el checkout de la persona.
//!
//! `.atic/worktree.json` los declara en `siblings`. Si los declara, el worktree del
//! hijo no va directo en `<datos>/worktrees/<repo>/<hijo>/` sino un nivel más
//! adentro, en `<hijo>/<carpeta del checkout>/`, con los enlaces a sus vecinos al
//! lado: así `../otro-repo` puede ser distinto para cada hijo. Esa carpeta
//! `<hijo>/` es el contenedor y lo dice su `.atic-siblings.json`. Sin `siblings`
//! nada cambia.
//!
//! Sin `rev_file` el enlace va al vecino del checkout desde el que se delega. Con
//! `rev_file` va a un worktree suelto del vecino en ese commit, bajo
//! `<datos>/worktrees-siblings/`, compartido entre quienes piden el mismo y quitado
//! cuando ya nadie lo usa.
//!
//! No pide aprobación: no ejecuta nada del proyecto (los hooks del vecino van
//! apagados), solo vale un hermano directo que no sea oculto, y el enlace no le da
//! al agente permisos que no tenga: leer o escribir ahí sigue pasando por su modo de
//! permisos.
//!
//! Salvo `contained` y `key_of`, todo aquí es disco y git: nunca en el hilo de la
//! interfaz.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::{child_worktree, worktree_env, worktrees};

/// El archivo que hace de una carpeta un contenedor.
const CONTAINER_FILE: &str = ".atic-siblings.json";
/// Dónde viven los worktrees de los vecinos, bajo los datos de Atic. Fuera de la
/// carpeta administrada: lo que la recorre cuenta hijos, y esto no lo es.
const SIBLINGS_ROOT: &str = "worktrees-siblings";
const MAX_REV_BYTES: u64 = 65_536;

/// Lo que el hijo aislado con vecinos lee en su encargo.
pub const AVISO_HIJO: &str = "\n\nAl lado de tu carpeta están los repos vecinos que el proyecto usa (`../…`). Son de la persona o compartidos con otros subagentes: no los modifiques.";

/// Un elemento de `siblings`: `"../nombre"` o `{"path": "../nombre", "rev_file": "…"}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum SiblingItem {
    Short(String),
    Full(SiblingEntry),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiblingEntry {
    path: String,
    #[serde(default)]
    rev_file: Option<String>,
}

/// Un vecino ya validado.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sibling {
    pub name: String,
    /// Archivo del worktree que dice el commit del vecino.
    pub rev_file: Option<String>,
}

/// Valida `siblings`: solo `../nombre`, sin repetir.
pub fn declared(items: &[SiblingItem]) -> Result<Vec<Sibling>, String> {
    let mut vecinos: Vec<Sibling> = Vec::new();
    for (n, item) in items.iter().enumerate() {
        let (path, rev_file) = match item {
            SiblingItem::Short(path) => (path, None),
            SiblingItem::Full(entry) => (&entry.path, entry.rev_file.as_deref()),
        };
        let error = |motivo: String| format!("«{}» `siblings[{n}]`: {motivo}", worktree_env::CONFIG_FILE);
        let name = sibling_name(path).map_err(error)?;
        let rev_file = rev_file.map(str::trim).map(str::to_string);
        if let Some(file) = &rev_file {
            let parts = Path::new(file).components();
            if file.is_empty() || parts.into_iter().any(|part| !matches!(part, Component::Normal(_) | Component::CurDir)) {
                return Err(error(format!("`rev_file` tiene que ser una ruta relativa dentro del repo, sin «..» («{file}»)")));
            }
        }
        if vecinos.iter().any(|otro| otro.name.eq_ignore_ascii_case(&name)) {
            return Err(error(format!("«../{name}» está repetido")));
        }
        vecinos.push(Sibling { name, rev_file });
    }
    Ok(vecinos)
}

/// El nombre de un `../nombre`; cualquier otra forma se rechaza.
fn sibling_name(path: &str) -> Result<String, String> {
    let error = || format!("solo vale un hermano directo, escrito `../nombre` (llegó «{path}»)");
    let parts: Vec<Component> = Path::new(path.trim()).components().collect();
    let [Component::ParentDir, Component::Normal(name)] = parts.as_slice() else {
        return Err(error());
    };
    let name = name.to_str().ok_or_else(error)?;
    // Ocultas no: un clon en la carpeta personal tendría al lado `.ssh` y compañía.
    if name.starts_with('.') {
        return Err(format!("una carpeta oculta no puede ser vecina («{path}»)"));
    }
    if name.chars().any(|letra| letra.is_control() || "\\\"<>|:*?%".contains(letra)) {
        return Err(error());
    }
    Ok(name.to_string())
}

#[derive(Deserialize)]
struct OnlySiblings {
    #[serde(default)]
    siblings: Vec<SiblingItem>,
}

/// Lo que declara el `.atic/worktree.json` de `dir`; `None` si no tiene archivo.
/// El resto del archivo lo valida `worktree_env`.
fn read_siblings(dir: &Path) -> Result<Option<Vec<Sibling>>, String> {
    let path = dir.join(worktree_env::CONFIG_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|error| format!("no pude leer «{}»: {error}", path.display()))?;
    let conf: OnlySiblings =
        serde_json::from_str(&text).map_err(|error| format!("«{}» no vale: {error}", worktree_env::CONFIG_FILE))?;
    declared(&conf.siblings).map(Some)
}

/// Lo que guarda el contenedor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Container {
    /// La carpeta del worktree dentro del contenedor.
    worktree: String,
    /// El checkout al lado del cual están los vecinos.
    checkout: PathBuf,
    #[serde(default)]
    branch: String,
    siblings: Vec<Sibling>,
}

fn read_container(dir: &Path) -> Option<Container> {
    let text = std::fs::read_to_string(dir.join(CONTAINER_FILE)).ok()?;
    let container: Container = serde_json::from_str(&text).ok()?;
    let una_parte = |name: &str| matches!(Path::new(name).components().collect::<Vec<_>>().as_slice(), [Component::Normal(_)]);
    (una_parte(&container.worktree) && container.siblings.iter().all(|s| una_parte(&s.name))).then_some(container)
}

/// ¿Este worktree va dentro de un contenedor? Solo mira la forma de la ruta:
/// `worktrees/<repo>/<hijo>/<carpeta>`.
pub fn contained(worktree: &Path) -> bool {
    worktree.ancestors().nth(3).and_then(Path::file_name).is_some_and(|name| name == "worktrees")
}

/// La clave del hijo de un worktree administrado: el nombre de su carpeta, o el
/// del contenedor.
pub fn key_of(worktree: &Path) -> Option<String> {
    let dir = if contained(worktree) { worktree.parent()? } else { worktree };
    dir.file_name().map(|name| name.to_string_lossy().into_owned())
}

/// La carpeta del repo (`<datos>/worktrees/<repo>`) donde cuelga este worktree.
pub fn repo_folder(worktree: &Path) -> Option<&Path> {
    let parent = worktree.parent()?;
    if contained(worktree) { parent.parent() } else { Some(parent) }
}

/// El worktree de una entrada `<repo>/<hijo>`: ella misma, o el de adentro si es
/// un contenedor. `None` si el contenedor ya no tiene worktree.
pub fn worktree_in(entry: &Path) -> Option<PathBuf> {
    match read_container(entry) {
        Some(container) => Some(entry.join(container.worktree)).filter(|path| path.is_dir()),
        None => Some(entry.to_path_buf()),
    }
}

/// Lo que se decide antes de crear un worktree de un proyecto con vecinos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    checkout: PathBuf,
    name: String,
    siblings: Vec<Sibling>,
}

fn toplevel(dir: &Path) -> Option<PathBuf> {
    let raw = worktrees::salida(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    let text = String::from_utf8_lossy(&raw).trim().to_string();
    worktrees::canonical(Path::new(&text)).ok()
}

/// El checkout de la persona detrás de `checkout`: si es el worktree de un hijo,
/// el que se anotó al crearlo (o el principal, si no se anotó).
fn origin_of(checkout: &Path, repo: &Path) -> PathBuf {
    if child_worktree::ensure_managed(checkout).is_err() {
        return checkout.to_path_buf();
    }
    checkout
        .parent()
        .filter(|_| contained(checkout))
        .and_then(read_container)
        .map(|container| container.checkout)
        .filter(|origin| origin.is_dir())
        .unwrap_or_else(|| repo.to_path_buf())
}

/// Los vecinos del proyecto para quien delega desde `parent_cwd`: lo declara el
/// checkout en que está (no el principal), o el principal si ahí no hay archivo.
/// `None` si no declara ninguno.
pub fn plan(parent_cwd: &Path, repo: &Path) -> Result<Option<Plan>, String> {
    let checkout = toplevel(parent_cwd).unwrap_or_else(|| repo.to_path_buf());
    let siblings = match read_siblings(&checkout)? {
        Some(siblings) => siblings,
        None => read_siblings(repo)?.unwrap_or_default(),
    };
    if siblings.is_empty() {
        return Ok(None);
    }
    let checkout = origin_of(&checkout, repo);
    let Some(name) = checkout.file_name().map(|name| name.to_string_lossy().into_owned()) else {
        return Ok(None);
    };
    if let Some(propio) = siblings.iter().find(|s| s.name.eq_ignore_ascii_case(&name)) {
        return Err(format!("«{}»: «../{}» es el propio proyecto, no un vecino", worktree_env::CONFIG_FILE, propio.name));
    }
    Ok(Some(Plan { checkout, name, siblings }))
}

impl Plan {
    /// Lo que la carpeta del worktree alarga la ruta (para el tope de Windows).
    pub fn extra_len(&self) -> usize {
        self.name.chars().count() + 1
    }

    /// Dónde va el worktree si su contenedor es `dir`. Una carpeta que ya tiene
    /// cosas que no son de un contenedor no se toca.
    pub fn place(&self, dir: &Path) -> Result<PathBuf, String> {
        let ocupada = std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some());
        if ocupada && read_container(dir).is_none() {
            return Err(format!("la carpeta «{}» ya existe y no está vacía", dir.display()));
        }
        Ok(dir.join(&self.name))
    }

    /// Anota en el contenedor de `worktree` de qué checkout son sus vecinos.
    pub fn mark(&self, worktree: &Path, branch: &str) -> Result<(), String> {
        let Some(dir) = worktree.parent() else {
            return Err("el worktree no tiene carpeta contenedora".to_string());
        };
        let container =
            Container { worktree: self.name.clone(), checkout: self.checkout.clone(), branch: branch.to_string(), siblings: self.siblings.clone() };
        let text = serde_json::to_string_pretty(&container).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(dir.join(CONTAINER_FILE), text))
            .map_err(|error| format!("no pude preparar «{}»: {error}", dir.display()))
    }
}

/// Lo que salió de enlazar los vecinos.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Linked {
    /// Para quien delegó.
    pub notes: Vec<String>,
    /// Lo que no quedó como se pidió: también va en el encargo del hijo.
    pub warnings: Vec<String>,
}

impl Linked {
    /// Suma los avisos a la nota de preparado del hijo.
    pub fn child_note(&self, note: String) -> String {
        if self.warnings.is_empty() {
            return note;
        }
        let vecinos = self.warnings.join("; ");
        if note.is_empty() { format!("Ojo con los repos vecinos: {vecinos}") } else { format!("{note}; {vecinos}") }
    }
}

fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Deja al lado de `worktree` los enlaces a sus vecinos, según su contenedor. Se
/// puede repetir (al recrearlo o tras fusionar). Sin contenedor no hace nada.
pub fn link(repo: &Path, worktree: &Path) -> Linked {
    let mut linked = Linked::default();
    let Some(dir) = worktree.parent().filter(|_| contained(worktree) && worktree.is_dir()) else {
        return linked;
    };
    // Borraron el contenedor a mano y el worktree se recreó: se vuelve a anotar.
    let container = read_container(dir).or_else(|| {
        let plan = plan(repo, repo).ok().flatten().filter(|plan| dir.join(&plan.name) == worktree)?;
        plan.mark(worktree, "").ok()?;
        read_container(dir)
    });
    let Some(container) = container else { return linked };
    let checkout = if container.checkout.is_dir() { container.checkout.as_path() } else { repo };
    let _guard = lock();
    let mut replaced = false;
    for sibling in &container.siblings {
        let name = &sibling.name;
        let source = match source(checkout, name) {
            Ok(source) => source,
            Err(why) => {
                linked.warnings.push(format!("no enlacé `../{name}`: {why}"));
                continue;
            }
        };
        let (target, note) = match &sibling.rev_file {
            None => (source, format!("`../{name}` enlazado al que está junto a «{}»: no es una copia", checkout.display())),
            Some(file) => match read_rev(worktree, file).and_then(|rev| detached(&source, name, &rev)) {
                Ok((copy, commit)) => (copy, format!("`../{name}` en el commit {} (una copia aparte)", short(&commit))),
                Err(why) => {
                    linked.warnings.push(format!("`../{name}` quedó enlazado al de la persona, que puede estar en otro commit: {why}"));
                    (source, String::new())
                }
            },
        };
        match place_link(&dir.join(name), &target) {
            Ok(changed) => {
                replaced |= changed;
                linked.notes.push(note);
            }
            Err(why) => linked.warnings.push(format!("no enlacé `../{name}`: {why}")),
        }
    }
    if replaced {
        sweep();
    }
    linked.notes.retain(|note| !note.is_empty());
    linked.notes.extend(linked.warnings.iter().cloned());
    linked
}

/// El vecino `name` junto a `checkout`: una carpeta, y si es un enlace, que no
/// salga de la carpeta que comparten.
fn source(checkout: &Path, name: &str) -> Result<PathBuf, String> {
    let parent = checkout.parent().ok_or_else(|| "tu carpeta no tiene vecinas".to_string())?;
    let path = parent.join(name);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| format!("no existe «{}»", path.display()))?;
    let real = worktrees::canonical(&path).map_err(|error| format!("no pude resolver «{}»: {error}", path.display()))?;
    if meta.file_type().is_symlink() && real.parent() != worktrees::canonical(parent).ok().as_deref() {
        return Err(format!("«{}» es un enlace que sale de su carpeta", path.display()));
    }
    if !real.is_dir() {
        return Err(format!("«{}» no es una carpeta", path.display()));
    }
    Ok(real)
}

/// El commit que dice `file` dentro del worktree: su primera línea que no sea
/// vacía ni comentario.
fn read_rev(worktree: &Path, file: &str) -> Result<String, String> {
    let path = worktrees::ensure_inside(worktree, &worktree.join(file)).map_err(|error| error.to_string())?;
    let meta = std::fs::metadata(&path).map_err(|_| format!("no existe «{file}»"))?;
    if !meta.is_file() || meta.len() > MAX_REV_BYTES {
        return Err(format!("«{file}» no parece un archivo con un commit"));
    }
    let text = std::fs::read_to_string(&path).map_err(|error| format!("no pude leer «{file}»: {error}"))?;
    let rev = text.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with('#'));
    match rev {
        Some(rev) if (7..=64).contains(&rev.len()) && rev.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(rev.to_string()),
        _ => Err(format!("«{file}» no dice un hash de commit")),
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// git en el repo de un vecino, sin bajar nada de la red.
fn offline_git(dir: &Path) -> std::process::Command {
    let mut command = worktrees::git(dir);
    command.env("GIT_NO_LAZY_FETCH", "1").env("GIT_LFS_SKIP_SMUDGE", "1");
    command
}

fn siblings_root() -> Option<PathBuf> {
    crate::paths::atic_data_dir().map(|data| data.join(SIBLINGS_ROOT))
}

/// El worktree suelto de `source` en `rev`, reutilizando el que ya esté entero.
/// Devuelve su carpeta y el hash completo.
fn detached(source: &Path, name: &str, rev: &str) -> Result<(PathBuf, String), String> {
    if toplevel(source).as_deref() != Some(source) {
        return Err(format!("`../{name}` no es un repositorio git"));
    }
    let commit = worktrees::salida_cmd(offline_git(source).args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]))
        .map_err(|_| format!("el commit {} no está en tu copia de `../{name}` y no bajo nada de la red", short(rev)))?;
    let commit = String::from_utf8_lossy(&commit).trim().to_string();
    let repo = worktrees::repo_root(source).map_err(|error| error.to_string())?;
    let root = siblings_root().ok_or_else(|| "no encontré la carpeta de datos de Atic".to_string())?;
    let base = root.join(format!("{}-{}", worktrees::slug(name), hash(&repo)));
    // Si alguien tocó una copia, no se comparte: se hace otra al lado.
    for n in 0..20 {
        let slot = base.join(if n == 0 { short(&commit).to_string() } else { format!("{}-{n}", short(&commit)) });
        let dir = slot.join(name);
        if dir.exists() {
            if usable(&repo, &dir, &commit) {
                return Ok((dir, commit));
            }
            continue;
        }
        // La borraron a mano: su registro viejo no deja crearla (falla sin más si no había).
        let _ = worktrees::git(&repo).args(["worktree", "remove", "--force"]).arg(&dir).output();
        std::fs::create_dir_all(&slot).map_err(|error| format!("no pude crear «{}»: {error}", slot.display()))?;
        let mut add = offline_git(&repo);
        // Sin hooks del vecino: enlazarlo no ejecuta nada.
        add.args(["-c", "core.hooksPath=/dev/null", "worktree", "add", "--detach"]).arg(&dir).arg(&commit);
        if let Err(error) = worktrees::salida_cmd(&mut add) {
            let _ = std::fs::remove_dir(&slot);
            return Err(format!("no pude sacar el commit {} de `../{name}`: {error}", short(&commit)));
        }
        return Ok((dir, commit));
    }
    Err(format!("hay demasiadas copias modificadas de `../{name}` en {}", short(&commit)))
}

fn hash(path: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut sum = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut sum);
    format!("{:08x}", sum.finish() & 0xffff_ffff)
}

/// ¿Sin cambios en lo que git sigue?
fn clean(dir: &Path) -> bool {
    worktrees::salida(dir, &["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|out| out.trim_ascii().is_empty())
}

fn usable(repo: &Path, dir: &Path, commit: &str) -> bool {
    let real = worktrees::canonical(dir).ok();
    let registered = worktrees::list_worktrees(repo)
        .is_ok_and(|list| list.iter().any(|w| worktrees::canonical(&w.path).ok() == real));
    registered && clean(dir) && worktrees::head_commit(dir).is_ok_and(|head| head == commit)
}

#[cfg(unix)]
fn create_link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_link(target: &Path, link: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    if std::os::windows::fs::symlink_dir(target, link).is_ok() {
        return Ok(());
    }
    // Sin el modo desarrollador no hay symlinks; una unión (junction) no pide permisos.
    let output = std::process::Command::new("cmd")
        .raw_arg(format!("/C mklink /J \"{}\" \"{}\"", link.display(), target.display()))
        .creation_flags(0x0800_0000)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_string()))
    }
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Quita un enlace sin tocar a dónde apunta.
fn remove_link(link: &Path) -> std::io::Result<()> {
    // En Windows un enlace a carpeta (o una unión) se quita como carpeta vacía.
    if cfg!(windows) && std::fs::remove_dir(link).is_ok() {
        return Ok(());
    }
    std::fs::remove_file(link)
}

/// Pone el enlace; lo que haya que no sea un enlace no se toca. `true` si
/// reemplazó uno que apuntaba a otra parte.
fn place_link(link: &Path, target: &Path) -> Result<bool, String> {
    let mut replaced = false;
    if std::fs::symlink_metadata(link).is_ok() {
        if !is_link(link) {
            return Err(format!("ya hay algo en «{}» que no es un enlace", link.display()));
        }
        if worktrees::canonical(link).ok() == worktrees::canonical(target).ok() {
            return Ok(false);
        }
        remove_link(link).map_err(|error| format!("no pude cambiar el enlace «{}»: {error}", link.display()))?;
        replaced = true;
    }
    create_link(target, link).map_err(|error| format!("no pude crear «{}»: {error}", link.display()))?;
    Ok(replaced)
}

/// Las subcarpetas de verdad de `dir` (los enlaces no se siguen).
fn folders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|entry| entry.path()).collect()
}

/// A dónde apuntan los enlaces de los worktrees que siguen en disco.
fn used_targets() -> HashSet<PathBuf> {
    let mut used = HashSet::new();
    let Some(managed) = child_worktree::managed_root() else { return used };
    for entry in folders(&managed).iter().flat_map(|repo| folders(repo)) {
        let Some(container) = read_container(&entry).filter(|c| entry.join(&c.worktree).is_dir()) else {
            continue;
        };
        used.extend(
            container.siblings.iter().map(|s| entry.join(&s.name)).filter(|path| is_link(path)).filter_map(|path| worktrees::canonical(&path).ok()),
        );
    }
    used
}

/// Quita con `git worktree remove` (sin `--force`) las copias de vecinos que nadie
/// usa. Una con cambios, archivos nuevos o commits sueltos se queda. Llamar con el
/// candado tomado.
fn sweep() {
    let Some(root) = siblings_root() else { return };
    let used = used_targets();
    for base in folders(&root) {
        for slot in folders(&base) {
            let commit = slot.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('-').next()).unwrap_or_default().to_string();
            for dir in folders(&slot) {
                if worktrees::canonical(&dir).is_ok_and(|real| used.contains(&real)) || !clean(&dir) {
                    continue;
                }
                let Ok(repo) = worktrees::repo_root(&dir) else { continue };
                let Ok(head) = worktrees::head_commit(&dir) else { continue };
                // Un commit hecho ahí encima solo se perdería si ninguna rama lo tiene.
                if !head.starts_with(&commit) && !worktrees::branches_containing(&repo, &head).is_ok_and(|b| !b.is_empty()) {
                    continue;
                }
                if let Err(error) = worktrees::salida_cmd(worktrees::git(&repo).args(["worktree", "remove"]).arg(&dir)) {
                    tracing::info!("atic code: dejo la copia del vecino «{}»: {error}", dir.display());
                }
            }
            let _ = std::fs::remove_dir(&slot);
        }
        let _ = std::fs::remove_dir(&base);
    }
}

/// Se quitó `worktree`: se van sus enlaces y las copias de vecinos que ya nadie
/// usa. El contenedor se queda, para poder recrearlo.
pub fn released(worktree: &Path) {
    let Some(dir) = worktree.parent().filter(|_| contained(worktree) && !worktree.exists()) else {
        return;
    };
    let Some(container) = read_container(dir) else { return };
    let _guard = lock();
    for path in container.siblings.iter().map(|s| dir.join(&s.name)).filter(|path| is_link(path)) {
        if let Err(error) = remove_link(&path) {
            tracing::warn!("atic code: no pude quitar el enlace «{}»: {error}", path.display());
        }
    }
    sweep();
}

/// Dónde va la integración que se pensaba en `flat`: la que ya existe se respeta;
/// una nueva de un proyecto con vecinos va en su propio contenedor, con los de
/// los hijos que se fusionan.
pub fn integration_dir(repo: &Path, flat: &Path, branch: &str, branches: &[String]) -> Result<PathBuf, String> {
    if let Some(container) = read_container(flat) {
        return Ok(flat.join(container.worktree));
    }
    let real = worktrees::canonical(flat).ok();
    let existe = real.is_some()
        && worktrees::list_worktrees(repo).is_ok_and(|list| list.iter().any(|w| worktrees::canonical(&w.path).ok() == real));
    if existe {
        return Ok(flat.to_path_buf());
    }
    let origin = flat
        .parent()
        .map(folders)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| read_container(entry))
        .find(|c| branches.contains(&c.branch) && c.checkout.is_dir())
        .map_or_else(|| repo.to_path_buf(), |c| c.checkout);
    match plan(&origin, repo)? {
        Some(plan) => {
            let dir = plan.place(flat)?;
            plan.mark(&dir, branch)?;
            Ok(dir)
        }
        None => Ok(flat.to_path_buf()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::super::child_worktree::{
        build_blocking, cleanup_child, managed_stats, prune_orphans, restore_blocking, BuildOutcome, ChildWorktree, Cleanup, Integrate,
        WorktreeRequest,
    };
    use super::super::{integrate, worktree_pending};
    use super::*;

    static SIGUIENTE: AtomicU64 = AtomicU64::new(0);

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = worktrees::git(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, file: &str, text: &str) -> String {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        git(dir, &["config", "user.name", "t"]);
        git(dir, &["config", "user.email", "t@t"]);
        git(dir, &["config", "core.autocrlf", "false"]);
    }

    /// Un proyecto `app` junto a su vecino `lib`, que lleva dos commits.
    struct Escena {
        dir: PathBuf,
        app: PathBuf,
        lib: PathBuf,
        v2: String,
    }

    impl Drop for Escena {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn escena(siblings: &str) -> Escena {
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("atic-vecinos-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = worktrees::canonical(&dir).unwrap();
        let (app, lib) = (dir.join("app"), dir.join("lib"));
        repo(&lib);
        let v1 = commit(&lib, "version.txt", "uno");
        let v2 = commit(&lib, "version.txt", "dos");
        repo(&app);
        std::fs::write(app.join("lib.rev"), format!("# el commit de lib\n\n{v1}\n")).unwrap();
        commit(&app, worktree_env::CONFIG_FILE, &format!("{{\"siblings\": [{siblings}]}}"));
        Escena { dir, app, lib, v2 }
    }

    const FIJO: &str = r#"{"path": "../lib", "rev_file": "lib.rev"}"#;
    const SUELTO: &str = r#""../lib""#;

    fn hijo(desde: &Path, key: &str) -> ChildWorktree {
        let request = WorktreeRequest {
            parent_cwd: desde.to_path_buf(),
            parent_key: "c1".to_string(),
            child_key: key.to_string(),
            label: "probar".to_string(),
            title: String::new(),
            from: String::new(),
            base: None,
            owns: Vec::new(),
            keep: false,
            integrate: Integrate::Manual,
            explicit_worktree: true,
        };
        match build_blocking(&request).expect("se crea") {
            BuildOutcome::Worktree(built) => built.child,
            other => panic!("sin worktree: {other:?}"),
        }
    }

    /// Lo que ve el hijo en `../lib/version.txt`.
    fn version(worktree: &Path) -> String {
        std::fs::read_to_string(worktree.join("../lib/version.txt")).unwrap_or_default()
    }

    fn copias(lib: &Path) -> usize {
        worktrees::list_worktrees(lib).unwrap().len() - 1
    }

    fn quitar(child: &ChildWorktree) {
        let done = cleanup_child(child);
        assert!(matches!(done, Cleanup::Removed { .. }), "{done:?}");
    }

    #[test]
    fn solo_vale_un_hermano_directo_y_visible() {
        let vale = |json: &str| declared(&serde_json::from_str::<Vec<SiblingItem>>(json).unwrap());
        for malo in [r#"["lib"]"#, r#"["/etc"]"#, r#"["../../lib"]"#, r#"["../lib/sub"]"#, r#"["../.ssh"]"#, r#"[".."]"#,
            r#"["../lib", "../lib"]"#, r#"[{"path": "../lib", "rev_file": "../x"}]"#]
        {
            assert!(vale(malo).is_err(), "{malo}");
        }
        let vecinos = vale(r#"["../lib/", {"path": "../otro", "rev_file": "a/b.rev"}]"#).unwrap();
        assert_eq!(vecinos[0], Sibling { name: "lib".to_string(), rev_file: None });
        assert_eq!(vecinos[1].rev_file.as_deref(), Some("a/b.rev"));
    }

    #[test]
    fn sin_rev_file_el_hijo_ve_el_vecino_del_checkout_y_lo_demas_lo_encuentra() {
        let e = escena(SUELTO);
        let child = hijo(&e.app, "c2-suelto");
        assert!(contained(&child.path), "{}", child.path.display());
        assert_eq!(child.path.file_name().unwrap(), "app");
        assert_eq!(key_of(&child.path).as_deref(), Some("c2-suelto"));
        assert_eq!(version(&child.path), "dos");
        assert_eq!(copias(&e.lib), 0);
        let huerfanos = prune_orphans(&HashSet::new());
        let real = |path: &Path| worktrees::canonical(path).unwrap();
        assert!(huerfanos.iter().any(|(key, path)| key == "c2-suelto" && real(path) == child.path), "{huerfanos:?}");
        assert!(managed_stats().count >= 1);
        std::fs::write(child.path.join("nuevo.txt"), "x").unwrap();
        let pendientes = worktree_pending::list_pending(&[]);
        assert!(pendientes.iter().any(|p| p.key.as_deref() == Some("c2-suelto") && p.path.as_deref().is_some_and(|path| real(path) == child.path)));
        std::fs::remove_file(child.path.join("nuevo.txt")).unwrap();
        quitar(&child);
        // Se va el enlace, no lo enlazado.
        assert!(!is_link(&child.path.with_file_name("lib")));
        assert_eq!(std::fs::read_to_string(e.lib.join("version.txt")).unwrap(), "dos");
        assert!(!prune_orphans(&HashSet::new()).iter().any(|(key, _)| key == "c2-suelto"));
    }

    #[test]
    fn cada_hijo_ve_su_commit_y_la_copia_se_va_con_el_ultimo() {
        let e = escena(FIJO);
        let a = hijo(&e.app, "c2-a");
        let b = hijo(&e.app, "c3-b");
        std::fs::write(e.app.join("lib.rev"), &e.v2).unwrap();
        git(&e.app, &["commit", "-qam", "sube lib"]);
        let c = hijo(&e.app, "c4-c");
        assert_eq!((version(&a.path), version(&b.path), version(&c.path)), ("uno".into(), "uno".into(), "dos".into()));
        assert_eq!(copias(&e.lib), 2, "los del mismo commit comparten copia");
        quitar(&a);
        assert_eq!(version(&b.path), "uno");
        assert_eq!(copias(&e.lib), 2);
        quitar(&b);
        assert_eq!(copias(&e.lib), 1);
        quitar(&c);
        assert_eq!(copias(&e.lib), 0);
        // El checkout de la persona no se movió.
        assert_eq!(git(&e.lib, &["rev-parse", "HEAD"]), e.v2);
        assert_eq!(git(&e.lib, &["status", "--porcelain"]), "");

        let vuelto = restore_blocking(&a).expect("se recrea");
        assert_eq!(version(&vuelto.work.path), "uno");
        quitar(&vuelto.work);
        // Aunque hayan borrado el contenedor entero a mano.
        std::fs::remove_dir_all(a.path.parent().unwrap()).unwrap();
        let vuelto = restore_blocking(&a).expect("se recrea");
        assert_eq!(version(&vuelto.work.path), "uno");
        quitar(&vuelto.work);
        assert_eq!(copias(&e.lib), 0);
    }

    #[test]
    fn una_copia_tocada_no_se_borra_ni_se_reparte() {
        let e = escena(FIJO);
        let a = hijo(&e.app, "c2-toca");
        std::fs::write(a.path.join("../lib/version.txt"), "tocado").unwrap();
        let b = hijo(&e.app, "c3-limpio");
        assert_eq!(version(&b.path), "uno");
        quitar(&a);
        quitar(&b);
        assert_eq!(copias(&e.lib), 1, "la tocada se queda");
        assert_eq!(std::fs::read_to_string(e.lib.join("version.txt")).unwrap(), "dos");
    }

    #[test]
    fn un_commit_que_no_esta_se_avisa_y_se_usa_el_del_checkout() {
        let e = escena(FIJO);
        std::fs::write(e.app.join("lib.rev"), "0123456789012345678901234567890123456789\n").unwrap();
        git(&e.app, &["commit", "-qam", "commit ajeno"]);
        let child = hijo(&e.app, "c2-falta");
        assert_eq!(version(&child.path), "dos");
        assert!(child.setup_note.contains("no está en tu copia"), "{}", child.setup_note);
        assert_eq!(copias(&e.lib), 0);
        quitar(&child);
    }

    #[cfg(unix)]
    #[test]
    fn un_vecino_que_sale_por_un_enlace_no_se_enlaza() {
        let e = escena(SUELTO);
        let fuera = e.dir.join("fondo/secreto");
        std::fs::create_dir_all(&fuera).unwrap();
        std::fs::remove_dir_all(&e.lib).unwrap();
        std::os::unix::fs::symlink(&fuera, &e.lib).unwrap();
        let child = hijo(&e.app, "c2-escapa");
        assert!(!child.path.with_file_name("lib").exists());
        assert!(child.setup_note.contains("sale de su carpeta"), "{}", child.setup_note);
        quitar(&child);
    }

    #[test]
    fn los_vecinos_son_los_del_checkout_desde_el_que_se_delega() {
        let e = escena(SUELTO);
        // Otro worktree del proyecto, en otra carpeta y con su propio vecino.
        let otra = e.dir.join("otra");
        repo(&otra.join("lib"));
        commit(&otra.join("lib"), "version.txt", "de al lado");
        git(&e.app, &["worktree", "add", "-q", "-b", "dev", otra.join("app-dev").to_str().unwrap()]);
        std::fs::create_dir_all(otra.join("app-dev/web")).unwrap();
        let child = hijo(&otra.join("app-dev"), "c2-otra");
        assert_eq!(version(&child.path), "de al lado");
        assert_eq!(child.path.file_name().unwrap(), "app-dev");
        assert_eq!(child.repo_root, e.app);
        // Un nieto mira junto al checkout de la persona, no junto a los enlaces del hijo.
        let nieto = hijo(&child.path, "c3-nieto");
        assert_eq!(version(&nieto.path), "de al lado");
        assert_eq!(nieto.path.file_name().unwrap(), "app-dev");
        quitar(&nieto);
        quitar(&child);
    }

    #[test]
    fn la_integracion_tiene_los_vecinos_que_pide_lo_fusionado() {
        let e = escena(FIJO);
        let child = hijo(&e.app, "c2-sube");
        std::fs::write(child.path.join("lib.rev"), &e.v2).unwrap();
        git(&child.path, &["commit", "-qam", "sube lib"]);
        let base = git(&e.app, &["rev-parse", "HEAD"]);
        let trabajo = integrate::Mezcla {
            repo: e.app.clone(),
            base,
            rama: "atic/integration/c1-vecinos".to_string(),
            ruta: integrate::dir_integracion(&e.app, "c1-vecinos").unwrap(),
            ramas: vec![integrate::RamaHijo { session: "c2-sube".to_string(), branch: child.branch.clone() }],
        };
        let report = integrate::mezclar(&trabajo).expect("fusiona");
        assert!(contained(&report.integration_path), "{}", report.integration_path.display());
        assert_eq!(report.notes, Vec::<String>::new());
        assert_eq!(version(&report.integration_path), "dos");
        assert_eq!(version(&child.path), "uno");
        // Volver a fusionar usa la misma carpeta.
        let otra_vez = integrate::mezclar(&trabajo).expect("fusiona");
        assert_eq!(otra_vez.integration_path, report.integration_path);
        worktrees::remove_worktree(&e.app, &report.integration_path, true).unwrap();
        worktrees::remove_worktree(&e.app, &child.path, true).unwrap();
        assert_eq!(copias(&e.lib), 0);
    }

    #[test]
    fn sin_siblings_el_worktree_queda_como_siempre() {
        let e = escena("");
        let child = hijo(&e.app, "c2-plano");
        assert!(!contained(&child.path), "{}", child.path.display());
        assert_eq!(child.path.file_name().unwrap(), "c2-plano");
        quitar(&child);
    }
}
