//! «Por revisar»: el trabajo de subagentes que ya terminó y espera una decisión de la persona.
//!
//! Lista los worktrees administrados (y las ramas guardadas) que aún no se integraron al checkout
//! principal, y hace las tres cosas que se le pueden pedir a cada uno: guardarlo para después
//! (quitar la carpeta, dejar la rama), descartarlo (quitar carpeta y rama, con respaldo para
//! deshacer) e integrarlo (fusionar la rama en el checkout del que salió). Es decisión y git, sin
//! GPUI: bloqueante, córrelo fuera del hilo de la interfaz.
//!
//! Lo suelto se commitea antes de cualquiera de las tres, con el mismo freno que al terminar un
//! hijo (`commit_guard`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::child_worktree;
use super::commit_guard;
use super::worktrees;

/// El checkout al que vuelve un trabajo: una carpeta tuya (no de un hijo) y su rama.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destino {
    pub path: PathBuf,
    pub branch: String,
}

/// Un trabajo de subagente que espera una decisión: con carpeta, o guardado (solo su rama).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// Checkout principal del repo.
    pub repo_root: PathBuf,
    /// Nombre de la carpeta del checkout principal.
    pub repo_name: String,
    /// Clave del hijo (nombre de la carpeta del worktree); `None` si solo queda la rama.
    pub key: Option<String>,
    /// `None`: guardado, solo queda la rama.
    pub path: Option<PathBuf>,
    /// `atic/<padre>/<hijo>-<tema>`.
    pub branch: String,
    /// Dónde se integra: de tus checkouts, el más cercano a la rama. `None` si ninguno tiene rama.
    pub destino: Option<Destino>,
    /// Merge-base con el destino (o con el HEAD del checkout principal si no hay).
    pub base: Option<String>,
    /// El nombre que le puso quien lo delegó; si no se sabe, el asunto del último commit propio, y
    /// si tampoco hay, la rama legible.
    pub title: String,
    /// La conversación que lo delegó, si se anotó.
    pub from: Option<String>,
    /// Sus commits ya están en el destino con otro hash (cherry-pick o rebase): no falta nada.
    pub incorporated: bool,
    pub ahead: usize,
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    pub uncommitted: usize,
    /// Unix (s) del último commit de la rama.
    pub changed_at: i64,
    /// Lo que ocupa su carpeta; 0 si no tiene.
    pub bytes: u64,
    /// Ignorados por git que se perderían (relativos a `path`).
    pub unique_ignored: Vec<PathBuf>,
}

/// Los trabajos que esperan una decisión, el más nuevo primero. Bloqueante (disco y git):
/// córrelo fuera del hilo de la interfaz.
///
/// Recorre la carpeta administrada y junta, por repo, los worktrees de hijos registrados
/// (rama `atic/…`) y las ramas locales `atic/…` sin worktree. Entra lo que tiene cambios sin
/// commitear o commits que no están integrados (`branch_merged` es falso). Si git falla en
/// uno, se salta ese uno con un `tracing::debug!`, nunca revienta la lista entera.
///
/// `conocidos` son las carpetas de los proyectos de Atic: así aparecen también las ramas de un
/// repo que ya no tiene ningún worktree ni alcanzó a dejar su nota.
pub fn list_pending(conocidos: &[PathBuf]) -> Vec<Pending> {
    let Some(raiz) = child_worktree::managed_root() else {
        return Vec::new();
    };
    let Ok(repos) = std::fs::read_dir(&raiz) else {
        return Vec::new();
    };
    // Un trabajo vivo encontrado en disco, todavía sin armar.
    struct Vivo {
        key: String,
        path: PathBuf,
        branch: String,
    }
    // Por repo: su raíz, sus vivos y todos sus worktrees registrados (para saber qué ramas
    // tienen worktree y cuáles están guardadas).
    let mut por_repo: Vec<(PathBuf, Vec<Vivo>, Vec<worktrees::WorktreeInfo>)> = Vec::new();
    /// Los worktrees de un repo que todavía no está en la lista (`None` si ya está o no se lee).
    fn ausente(por_repo: &[(PathBuf, Vec<Vivo>, Vec<worktrees::WorktreeInfo>)], repo: &Path) -> Option<Vec<worktrees::WorktreeInfo>> {
        if por_repo.iter().any(|(raiz, _, _)| misma_ruta(raiz, repo)) {
            return None;
        }
        worktrees::list_worktrees(repo).ok()
    }
    for repo in conocidos.iter().filter(|dir| dir.is_dir()).filter_map(|dir| worktrees::repo_root(dir).ok()) {
        if let Some(lista) = ausente(&por_repo, &repo) {
            por_repo.push((repo, Vec::new(), lista));
        }
    }
    for repo_entry in repos.flatten() {
        if repo_entry.file_type().is_ok_and(|kind| kind.is_symlink() || !kind.is_dir()) {
            continue;
        }
        // Con todos sus worktrees quitados, el repo se conoce por su nota.
        if let Some(repo_root) = child_worktree::repo_anotado(&repo_entry.path()) {
            if let Some(lista) = ausente(&por_repo, &repo_root) {
                por_repo.push((repo_root, Vec::new(), lista));
            }
        }
        let Ok(hijos) = std::fs::read_dir(repo_entry.path()) else {
            continue;
        };
        for hijo in hijos.flatten() {
            if hijo.file_type().is_ok_and(|kind| kind.is_symlink() || !kind.is_dir()) {
                continue;
            }
            let key = hijo.file_name().to_string_lossy().into_owned();
            if key.starts_with("integration-") {
                continue;
            }
            let Some(path) = super::worktree_siblings::worktree_in(&hijo.path()) else {
                continue;
            };
            let repo_root = match worktrees::repo_root(&path) {
                Ok(repo) => repo,
                Err(error) => {
                    tracing::debug!(path = %path.display(), %error, "atic code: worktree administrado sin repo legible: se salta para Pendientes");
                    continue;
                }
            };
            let idx = match por_repo.iter().position(|(raiz_repo, _, _)| misma_ruta(raiz_repo, &repo_root)) {
                Some(idx) => idx,
                None => match worktrees::list_worktrees(&repo_root) {
                    Ok(lista) => {
                        por_repo.push((repo_root.clone(), Vec::new(), lista));
                        por_repo.len() - 1
                    }
                    Err(error) => {
                        tracing::debug!(repo = %repo_root.display(), %error, "atic code: no pude listar los worktrees para Pendientes: se salta");
                        continue;
                    }
                },
            };
            // Los repos de antes de que existiera la nota la ganan aquí.
            child_worktree::anotar_repo(&path, &repo_root);
            let Some(info) = por_repo[idx].2.iter().find(|w| misma_ruta(&w.path, &path)).cloned() else {
                continue;
            };
            // El checkout principal clonado bajo la administrada no es un hijo.
            if misma_ruta(&info.path, &repo_root) {
                continue;
            }
            let Some(branch) = info.branch.clone().or_else(|| worktrees::current_branch(&path).ok().flatten()) else {
                continue;
            };
            if !branch.starts_with("atic/") || branch.starts_with("atic/integration/") {
                continue;
            }
            por_repo[idx].1.push(Vivo { key, path, branch });
        }
    }
    let mut pendientes = Vec::new();
    for (repo_root, vivos, registrados) in por_repo {
        let refs = match refs_del_repo(&repo_root) {
            Ok(refs) => refs,
            Err(error) => {
                tracing::debug!(repo = %repo_root.display(), error = %error, "atic code: no pude leer las ramas para Pendientes: sigo sin títulos");
                HashMap::new()
            }
        };
        let con_worktree: HashSet<String> = registrados.iter().filter(|w| w.path.is_dir()).filter_map(|w| w.branch.clone()).collect();
        let destinos = destinos_de(&registrados);
        for vivo in vivos {
            if let Some(item) = armar_pending(&repo_root, &destinos, Some(vivo.key), Some(vivo.path), &vivo.branch, &refs) {
                pendientes.push(item);
            }
        }
        for branch in refs.keys() {
            if !branch.starts_with("atic/") || branch.starts_with("atic/integration/") || con_worktree.contains(branch) {
                continue;
            }
            if let Some(item) = armar_pending(&repo_root, &destinos, None, None, branch, &refs) {
                pendientes.push(item);
            }
        }
    }
    pendientes.sort_by(|a, b| b.changed_at.cmp(&a.changed_at).then_with(|| a.branch.cmp(&b.branch)));
    pendientes
}

/// Lo que un `for-each-ref` por repo dice de cada rama que nos importa.
struct RefInfo {
    subject: String,
    changed_at: i64,
}

/// Los checkouts a los que se puede integrar: con rama y que no sean de hijos.
fn destinos_de(registrados: &[worktrees::WorktreeInfo]) -> Vec<Destino> {
    registrados
        .iter()
        .filter(|w| !w.bare && w.path.is_dir() && child_worktree::ensure_managed(&w.path).is_err())
        .filter_map(|w| Some(Destino { path: w.path.clone(), branch: w.branch.clone()? }))
        .filter(|destino| !destino.branch.starts_with("atic/"))
        .collect()
}

/// El destino del que salió la rama: al que le faltan menos commits de ella. Fusionarla en otro
/// arrastraría la historia de ese otro (todo `dev` dentro de `main`). Empatados, el principal,
/// que git lista primero.
fn destino_de(repo: &Path, destinos: &[Destino], branch: &str) -> Option<Destino> {
    destinos
        .iter()
        .filter_map(|destino| {
            let crudo = salida_git(repo, &["rev-list", "--count", &format!("refs/heads/{}..refs/heads/{branch}", destino.branch)]).ok()?;
            Some((texto(&crudo).parse::<usize>().ok()?, destino))
        })
        .min_by_key(|(faltan, _)| *faltan)
        .map(|(_, destino)| destino.clone())
}

/// El pendiente de un hijo que sigue en su worktree, para decidirlo desde su tarjeta.
pub fn pending_of(work: &child_worktree::ChildWorktree) -> Option<Pending> {
    let registrados = worktrees::list_worktrees(&work.repo_root).ok()?;
    let key = super::worktree_siblings::key_of(&work.path);
    armar_pending(&work.repo_root, &destinos_de(&registrados), key, Some(work.path.clone()), &work.branch, &HashMap::new())
}

/// Arma un `Pending` y decide si entra a la lista: con cambios sin commitear o sin integrar;
/// el que está limpio y fusionado ya no espera ninguna decisión, así que no entra.
fn armar_pending(
    repo_root: &Path,
    destinos: &[Destino],
    key: Option<String>,
    path: Option<PathBuf>,
    branch: &str,
    refs: &HashMap<String, RefInfo>,
) -> Option<Pending> {
    let fusionada = match worktrees::branch_merged(repo_root, branch) {
        Ok(fusionada) => fusionada,
        Err(error) => {
            tracing::debug!(repo = %repo_root.display(), branch = %branch, %error, "atic code: no pude saber si la rama está integrada para Pendientes: se salta");
            return None;
        }
    };
    let destino = destino_de(repo_root, destinos, branch);
    let base = match &destino {
        Some(destino) => salida_git(repo_root, &["merge-base", branch, &destino.branch]).ok().map(|crudo| texto(&crudo)).filter(|base| !base.is_empty()),
        None => worktrees::merge_base_with_head(repo_root, branch),
    };
    let (ahead, files, added, removed, uncommitted) = match (&path, &base) {
        (Some(ruta), Some(base_str)) => match worktrees::status(ruta, base_str) {
            Ok(status) => (
                status.ahead,
                status.changed.len(),
                status.changed.iter().map(|c| c.added).sum(),
                status.changed.iter().map(|c| c.removed).sum(),
                status.uncommitted.len(),
            ),
            Err(error) => {
                tracing::debug!(path = %ruta.display(), %error, "atic code: no pude revisar el worktree para Pendientes: se salta");
                return None;
            }
        },
        (Some(ruta), None) => {
            let sin_commitear = match commit_guard::pendientes(ruta) {
                Ok(sucios) => sucios.trabajo.len(),
                Err(error) => {
                    tracing::debug!(path = %ruta.display(), %error, "atic code: no pude revisar el worktree para Pendientes: se salta");
                    return None;
                }
            };
            let ahead = worktrees::unmerged_commits(repo_root, branch).unwrap_or(0);
            let (files, added, removed) = diff_stats(repo_root, &["HEAD", branch]);
            (ahead, files, added, removed, sin_commitear)
        }
        (None, Some(base_str)) => {
            let ahead = contar_commits(repo_root, &format!("{base_str}..{branch}"));
            let rango = format!("{base_str}...{branch}");
            let (files, added, removed) = diff_stats(repo_root, &[rango.as_str()]);
            (ahead, files, added, removed, 0)
        }
        (None, None) => {
            let ahead = worktrees::unmerged_commits(repo_root, branch).unwrap_or(0);
            let (files, added, removed) = diff_stats(repo_root, &["HEAD", branch]);
            (ahead, files, added, removed, 0)
        }
    };
    if uncommitted == 0 && fusionada {
        return None;
    }
    let (subject, changed_at) = match refs.get(branch) {
        Some(info) => (info.subject.clone(), info.changed_at),
        None => ultimo_commit(repo_root, branch),
    };
    let nota = worktrees::branch_description(repo_root, branch).unwrap_or_default();
    let (nombre, from) = leer_descripcion(&nota);
    let title = if let Some(nombre) = nombre {
        nombre
    } else if ahead > 0 && !subject.trim().is_empty() {
        subject.trim().to_string()
    } else {
        rama_legible(branch)
    };
    let repo_name = repo_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| repo_root.display().to_string());
    let bytes = path.as_deref().map(child_worktree::dir_bytes).unwrap_or(0);
    let incorporated = uncommitted == 0
        && match (&destino, &base) {
            (Some(destino), Some(base)) => ya_incorporada(repo_root, base, &destino.branch, branch),
            _ => false,
        };
    let unique_ignored = match &path {
        Some(ruta) => ignorados_unicos(ruta, repo_root),
        None => Vec::new(),
    };
    Some(Pending {
        repo_root: repo_root.to_path_buf(),
        repo_name,
        key,
        path,
        branch: branch.to_string(),
        destino,
        base,
        title,
        from,
        incorporated,
        ahead,
        files,
        added,
        removed,
        uncommitted,
        changed_at,
        bytes,
        unique_ignored,
    })
}

/// Lo que va delante de la conversación de origen en la descripción de la rama.
const DESDE: &str = "Conversación: ";

/// La descripción de la rama de un hijo: su nombre y de qué conversación salió.
pub fn describir(title: &str, from: &str) -> Option<String> {
    let linea = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (title, from) = (linea(title), linea(from));
    match (title.is_empty(), from.is_empty()) {
        (true, true) => None,
        (false, true) => Some(title),
        (true, false) => Some(format!("{DESDE}{from}")),
        (false, false) => Some(format!("{title}\n\n{DESDE}{from}")),
    }
}

/// El nombre y la conversación que anotó `describir` (o el nombre que alguien puso a mano).
fn leer_descripcion(text: &str) -> (Option<String>, Option<String>) {
    let no_vacio = |text: &str| Some(text.trim().to_string()).filter(|text| !text.is_empty());
    let nombre = text.lines().next().filter(|linea| !linea.starts_with(DESDE)).and_then(no_vacio);
    (nombre, text.lines().find_map(|linea| linea.strip_prefix(DESDE)).and_then(no_vacio))
}

/// ¿Todos los commits propios de la rama ya están en el destino, copiados con otro hash? Un
/// cherry-pick o un rebase conservan autor, fecha de autoría y asunto, aunque se haya resuelto un
/// choque. Uno enmendado después de copiarse no cuenta: es más nuevo que su copia.
fn ya_incorporada(repo: &Path, base: &str, destino: &str, branch: &str) -> bool {
    let commits = |rango: String| -> Vec<(i64, String)> {
        let crudo = salida_git(repo, &["log", "--no-merges", "--format=%ct%x09%at %ae %s", rango.as_str()]).unwrap_or_default();
        texto(&crudo).lines().filter_map(|linea| linea.split_once('\t')).filter_map(|(cuando, firma)| Some((cuando.parse().ok()?, firma.to_string()))).collect()
    };
    let propios = commits(format!("refs/heads/{destino}..refs/heads/{branch}"));
    if propios.is_empty() {
        return false;
    }
    let mut copias: HashMap<String, i64> = HashMap::new();
    for (cuando, firma) in commits(format!("{base}..refs/heads/{destino}")) {
        let ultima = copias.entry(firma).or_insert(cuando);
        *ultima = (*ultima).max(cuando);
    }
    propios.iter().all(|(cuando, firma)| copias.get(firma).is_some_and(|copia| cuando <= copia))
}

/// Todas las ramas locales de `repo` en un solo `for-each-ref`: nombre corto, punta, fecha
/// del último commit (unix) y asunto. Quién llama filtra las que parten con `atic/`.
fn refs_del_repo(repo: &Path) -> Result<HashMap<String, RefInfo>, String> {
    let crudo = salida_git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)%09%(objectname)%09%(committerdate:unix)%09%(subject)",
            "refs/heads",
        ],
    )?;
    let mut refs = HashMap::new();
    for linea in texto(&crudo).lines() {
        let mut partes = linea.splitn(4, '\t');
        let (Some(branch), Some(_objeto), Some(unix), Some(asunto)) = (partes.next(), partes.next(), partes.next(), partes.next()) else {
            continue;
        };
        if branch.is_empty() {
            continue;
        }
        refs.insert(
            branch.to_string(),
            RefInfo { subject: asunto.to_string(), changed_at: unix.trim().parse().unwrap_or(0) },
        );
    }
    Ok(refs)
}

/// El asunto y la fecha del último commit de `branch`, para cuando el `for-each-ref` no la traía.
fn ultimo_commit(repo: &Path, branch: &str) -> (String, i64) {
    let Ok(crudo) = salida_git(repo, &["log", "-1", "--format=%ct%x09%s", branch]) else {
        return (String::new(), 0);
    };
    let linea = texto(&crudo);
    let mut partes = linea.splitn(2, '\t');
    let unix = partes.next().and_then(|n| n.trim().parse().ok()).unwrap_or(0);
    let asunto = partes.next().unwrap_or("").to_string();
    (asunto, unix)
}

/// La rama sin el prefijo `atic/`, con barras y guiones como espacios: para mostrarla cuando
/// la rama todavía no tiene commits propios de los que sacar un título.
fn rama_legible(branch: &str) -> String {
    let sin_prefijo = branch.strip_prefix("atic/").unwrap_or(branch);
    let legible: Vec<&str> = sin_prefijo.split(|c| c == '/' || c == '-').filter(|parte| !parte.is_empty()).collect();
    if legible.is_empty() {
        branch.to_string()
    } else {
        legible.join(" ")
    }
}

/// `git -C <dir>` con estos argumentos y su salida, o el detalle en español de por qué falló.
/// Es el `salida` de `worktrees`, pero con errores como `String` para esta capa.
fn salida_git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = worktrees::git(dir);
    cmd.args(args);
    match cmd.output() {
        Ok(salida) if salida.status.success() => Ok(salida.stdout),
        Ok(salida) => {
            let detalle = String::from_utf8_lossy(&salida.stderr).trim().to_string();
            Err(if detalle.is_empty() { salida.status.to_string() } else { detalle })
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Corre git y solo importa que haya andado.
fn correr_git(dir: &Path, args: &[&str]) -> Result<(), String> {
    salida_git(dir, args)?;
    Ok(())
}

/// La salida como texto, sin los saltos de los bordes (como `texto` en `worktrees`).
fn texto(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

/// Dos rutas son la misma si resuelven igual (con enlaces); si no resuelven, si son iguales tal cual.
fn misma_ruta(una: &Path, otra: &Path) -> bool {
    match (worktrees::canonical(una), worktrees::canonical(otra)) {
        (Ok(una), Ok(otra)) => una == otra,
        _ => una == otra,
    }
}

/// Cuántos commits hay en `rango` (`rev-list --count`); 0 si git no responde.
fn contar_commits(repo: &Path, rango: &str) -> usize {
    salida_git(repo, &["rev-list", "--count", rango]).map(|crudo| texto(&crudo).parse::<usize>().unwrap_or(0)).unwrap_or(0)
}

/// Archivos, líneas sumadas y quitadas de un `diff --numstat -z` con estos argumentos.
fn diff_stats(repo: &Path, args: &[&str]) -> (usize, usize, usize) {
    let mut todos: Vec<&str> = vec!["diff", "--numstat", "-z"];
    todos.extend(args.iter().copied());
    match salida_git(repo, &todos) {
        Ok(crudo) => {
            let stats = worktrees::parse_numstat(&crudo);
            (stats.len(), stats.iter().map(|s| s.added).sum(), stats.iter().map(|s| s.removed).sum())
        }
        Err(error) => {
            tracing::debug!(repo = %repo.display(), %error, "atic code: no pude contar los cambios de la rama para Pendientes");
            (0, 0, 0)
        }
    }
}

/// Un archivo de un trabajo y lo que cambió en él, para «Ver cambios».
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Relativa al repo, con `/`.
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// El diff unificado de ese archivo; vacío si es binario o solo cambió de nombre o permisos.
    pub patch: String,
}

/// Lo que cambia un trabajo respecto de donde se integraría, archivo por archivo. Con carpeta se
/// mira lo que hay en ella, así entra también lo que no alcanzó a commitear. Bloqueante.
pub fn changes(item: &Pending) -> Result<Vec<FileChange>, String> {
    let rango;
    let (dir, args): (&Path, Vec<&str>) = match (&item.path, &item.base) {
        (Some(path), Some(base)) => (path, vec![base]),
        (None, Some(base)) => {
            rango = format!("{base}...{}", item.branch);
            (&item.repo_root, vec![&rango])
        }
        (_, None) => (&item.repo_root, vec!["HEAD", &item.branch]),
    };
    let mut todos = vec!["-c", "core.quotePath=false", "diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", "--src-prefix=a/", "--dst-prefix=b/"];
    todos.extend(args);
    let mut lista = partir_diff(&String::from_utf8_lossy(&salida_git(dir, &todos)?));
    // Un archivo nuevo sin commitear no sale en el diff: se arma el suyo. Lo que frena el commit
    // automático no se integra, así que tampoco se muestra: un .env tendría sus claves a la vista.
    if let Some(path) = &item.path {
        let con_barras = |ruta: &Path| ruta.to_string_lossy().replace('\\', "/");
        let (entran, frenados) = commit_guard::nuevos(path).map_err(|error| error.to_string())?;
        let frenados: Vec<String> = frenados.iter().map(|ruta| con_barras(ruta)).collect();
        lista.retain(|cambio| !frenados.contains(&cambio.path));
        for ruta in entran {
            let nombre = con_barras(&ruta);
            let completa = path.join(&ruta);
            if lista.iter().any(|cambio| cambio.path == nombre) || !completa.is_file() {
                continue;
            }
            lista.push(archivo_nuevo(nombre, std::fs::read_to_string(&completa).ok().as_deref()));
        }
    }
    lista.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(lista)
}

/// El cambio de un archivo que todavía no está en git; sin texto, es binario.
fn archivo_nuevo(path: String, texto: Option<&str>) -> FileChange {
    let Some(texto) = texto.filter(|texto| !texto.is_empty()) else {
        return FileChange { path, added: 0, removed: 0, patch: String::new() };
    };
    let added = texto.lines().count();
    let mut patch = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{added} @@\n");
    for linea in texto.lines() {
        patch.push('+');
        patch.push_str(linea);
        patch.push('\n');
    }
    FileChange { path, added, removed: 0, patch }
}

/// Un `git diff` de varios archivos, partido en uno por archivo.
fn partir_diff(diff: &str) -> Vec<FileChange> {
    let mut lista: Vec<FileChange> = Vec::new();
    // Dentro de un tramo, un «+++ …» es una línea del archivo y no su cabecera.
    let mut en_tramo = false;
    for linea in diff.lines() {
        if let Some(nombres) = linea.strip_prefix("diff --git ") {
            en_tramo = false;
            // «a/x b/x»: sin cambio de nombre, las dos mitades son la misma ruta.
            let mitad = nombres.len().saturating_sub(1) / 2;
            let path = nombres.get(..mitad).and_then(|a| a.strip_prefix("a/")).unwrap_or(nombres).to_string();
            lista.push(FileChange { path, added: 0, removed: 0, patch: String::new() });
            continue;
        }
        let Some(actual) = lista.last_mut() else { continue };
        if linea.starts_with("@@") {
            en_tramo = true;
        } else if en_tramo {
            match linea.as_bytes().first() {
                Some(b'+') => actual.added += 1,
                Some(b'-') => actual.removed += 1,
                _ => {}
            }
        } else {
            // Con espacios en la ruta, git cierra estas líneas con un tabulador.
            let ruta = |resto: &str| resto.trim_end_matches('\t').to_string();
            if let Some(resto) = linea.strip_prefix("rename to ").or_else(|| linea.strip_prefix("+++ b/")).or_else(|| linea.strip_prefix("--- a/")) {
                actual.path = ruta(resto);
            }
        }
        if en_tramo || linea.starts_with("--- ") || linea.starts_with("+++ ") {
            actual.patch.push_str(linea);
            actual.patch.push('\n');
        }
    }
    lista
}

/// La punta de la rama (hash completo).
fn punta(repo: &Path, branch: &str) -> Result<String, String> {
    let refname = format!("refs/heads/{branch}");
    let tip = texto(&salida_git(repo, &["rev-parse", refname.as_str()])?);
    if tip.is_empty() {
        return Err(format!("«{branch}» no tiene ningún commit"));
    }
    Ok(tip)
}

/// La carpeta tiene abierta la rama que dice el `Pending`; si no, alguien la movió a mano y
/// no se sabe qué se borraría o fusionaría.
fn verificar_rama(path: &Path, branch: &str) -> Result<(), String> {
    match worktrees::current_branch(path) {
        Ok(Some(actual)) if actual == branch => Ok(()),
        Ok(Some(actual)) => Err(format!("su carpeta está en la rama «{actual}» y no en «{branch}»: no toco nada")),
        Ok(None) => Err(format!("su carpeta está en un HEAD suelto, no en «{branch}»: no toco nada")),
        Err(error) => Err(format!("no pude leer la rama de «{}»: {error}", path.display())),
    }
}

/// Hasta tres rutas para nombrarlas en un error, y el resto como contador.
fn nombrar(rutas: &[PathBuf]) -> String {
    let mostrados: Vec<String> = rutas.iter().take(3).map(|ruta| ruta.display().to_string()).collect();
    let mut texto = mostrados.join(", ");
    if rutas.len() > 3 {
        texto.push_str(&format!(" y {} más", rutas.len() - 3));
    }
    texto
}

/// Commitea lo que quedó suelto en la carpeta, con el freno de siempre.
fn commitear_suelto(path: &Path, branch: &str) -> Result<(), String> {
    verificar_rama(path, branch)?;
    if worktrees::merge_in_progress(path) {
        return Err(format!("«{branch}» tiene una fusión a medias en su carpeta: termínala o abórtala primero"));
    }
    commit_guard::commit_safe(path, &format!("Cambios de {branch} (commit automático)"))
        .map(|_| ())
        .map_err(|error| format!("no pude guardar sus cambios: {error}"))
}

/// Lo que se perdería al borrar la carpeta: lo que el freno dejó fuera del commit y los ignorados
/// que no están en el checkout principal.
fn se_perderia(path: &Path, repo_root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut rutas = commit_guard::pendientes(path).map_err(|error| format!("no pude revisar «{}»: {error}", path.display()))?.trabajo;
    rutas.extend(ignorados_unicos(path, repo_root));
    Ok(rutas)
}

/// Deja la carpeta lista para borrarse sin perder nada, o dice qué archivos hay que mover antes.
fn listo_para_borrar(path: &Path, item: &Pending) -> Result<(), String> {
    commitear_suelto(path, &item.branch)?;
    let quedan = se_perderia(path, &item.repo_root)?;
    if quedan.is_empty() {
        return Ok(());
    }
    Err(format!("No borré nada: mueve antes {}, que no está en git ni en tu repo", nombrar(&quedan)))
}

/// Los `.env` ignorados por git que solo existen en este worktree: la limpieza sola no los borra.
pub fn secretos_unicos(worktree: &Path, repo_root: &Path) -> Vec<PathBuf> {
    ignorados_unicos(worktree, repo_root)
        .into_iter()
        .filter(|ruta| ruta.file_name().and_then(|n| n.to_str()).is_some_and(commit_guard::es_env))
        .collect()
}

/// Guarda el trabajo para después: commitea lo suelto, quita su carpeta y deja su rama.
/// Bloqueante: es git, córrelo fuera del hilo de la interfaz. Nunca `--force`: si la carpeta
/// tiene algo que se perdería, es error y no se borra.
pub fn save_for_later(item: &Pending) -> Result<(), String> {
    let Some(path) = item.path.as_deref() else {
        return Err(format!("«{}» ya está guardado: solo queda su rama, sin carpeta que quitar", item.branch));
    };
    let lock = child_worktree::repo_lock(&item.repo_root);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    child_worktree::ensure_managed(path)?;
    listo_para_borrar(path, item)?;
    // Sin carpeta, la nota es lo único que lleva de vuelta a esta rama.
    child_worktree::anotar_repo(path, &item.repo_root);
    worktrees::remove_worktree(&item.repo_root, path, false)
        .map_err(|error| format!("no pude quitar su carpeta «{}»: {error}", path.display()))
}

/// Lo descartado, con lo necesario para deshacerlo: la rama y la punta que tenía.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discarded {
    pub repo_root: PathBuf,
    pub branch: String,
    pub tip: String,
    pub title: String,
    /// La descripción que tenía la rama: git la borra con ella.
    pub description: Option<String>,
}

/// Descarta el trabajo: quita su carpeta y su rama, pero antes respalda la punta en
/// `refs/atic/descartadas/<rama>` para que `undo_discard` la pueda recuperar. Bloqueante:
/// es git, córrelo fuera del hilo de la interfaz. Lo suelto se commitea antes; si la carpeta tiene
/// algo que el respaldo no alcanza a guardar, es error y no se borra nada.
pub fn discard(item: &Pending) -> Result<Discarded, String> {
    if item.branch.trim().is_empty() {
        return Err("el trabajo no trae rama: no descarté nada".to_string());
    }
    let lock = child_worktree::repo_lock(&item.repo_root);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(path) = item.path.as_deref() {
        child_worktree::ensure_managed(path)?;
        if path.is_dir() {
            listo_para_borrar(path, item)?;
        }
    }
    let description = worktrees::branch_description(&item.repo_root, &item.branch);
    let tip = punta(&item.repo_root, &item.branch).map_err(|error| format!("no pude leer la punta de «{}»: {error}", item.branch))?;
    let respaldo = format!("refs/atic/descartadas/{}", item.branch);
    correr_git(&item.repo_root, &["update-ref", respaldo.as_str(), tip.as_str()])
        .map_err(|error| format!("no pude respaldar la punta de «{}» en {}: {error}", item.branch, respaldo))?;
    if let Some(path) = item.path.as_deref() {
        if path.exists() {
            worktrees::remove_worktree(&item.repo_root, path, false).map_err(|error| {
                format!(
                    "no pude quitar su carpeta «{}» ({error}): la rama «{}» sigue y su respaldo quedó en {respaldo} ({tip})",
                    path.display(),
                    item.branch
                )
            })?;
        }
    }
    worktrees::delete_branch(&item.repo_root, &item.branch, true).map_err(|error| {
        format!(
            "quité la carpeta de «{}» y el respaldo quedó en {} ({}), pero no pude borrar la rama: {error}",
            item.branch, respaldo, tip
        )
    })?;
    Ok(Discarded { repo_root: item.repo_root.clone(), branch: item.branch.clone(), tip, title: item.title.clone(), description })
}

/// Deshace un descarte: recrea la rama en la punta respaldada y borra el respaldo.
/// Bloqueante: es git, córrelo fuera del hilo de la interfaz. Si ya existe una rama con
/// ese nombre en otra punta, es error y no se toca.
pub fn undo_discard(gone: &Discarded) -> Result<(), String> {
    if gone.branch.trim().is_empty() || gone.tip.trim().is_empty() {
        return Err("el descarte no trae rama ni punta: no hay nada que recuperar".to_string());
    }
    let lock = child_worktree::repo_lock(&gone.repo_root);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let existe = worktrees::branch_exists(&gone.repo_root, &gone.branch)
        .map_err(|error| format!("no pude revisar si «{}» ya existe: {error}", gone.branch))?;
    if existe {
        let actual = punta(&gone.repo_root, &gone.branch)?;
        if actual != gone.tip {
            return Err(format!("la rama «{}» ya existe en otra punta ({}): no la toco", gone.branch, actual));
        }
    } else {
        correr_git(&gone.repo_root, &["branch", gone.branch.as_str(), gone.tip.as_str()])
            .map_err(|error| format!("no pude recrear la rama «{}» en {}: {error}", gone.branch, gone.tip))?;
        if let Some(text) = &gone.description {
            let _ = worktrees::describe_branch(&gone.repo_root, &gone.branch, text);
        }
    }
    let respaldo = format!("refs/atic/descartadas/{}", gone.branch);
    let presente = worktrees::git(&gone.repo_root)
        .args(["show-ref", "--verify", "--quiet", respaldo.as_str()])
        .output()
        .is_ok_and(|salida| salida.status.success());
    if presente {
        correr_git(&gone.repo_root, &["update-ref", "-d", respaldo.as_str()]).map_err(|error| {
            format!("recreé la rama «{}» en {}, pero no pude borrar el respaldo {}: {error}", gone.branch, gone.tip, respaldo)
        })?;
    }
    Ok(())
}

/// Lo que pasó al integrar un `Pending`. Al quedar fusionado se quitan su carpeta y su rama; si la
/// carpeta tenía algo que se perdería, se queda y viene el motivo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    /// Se fusionó.
    Done(Option<String>),
    /// Ya estaba fusionado.
    Already(Option<String>),
    /// Chocó: tu checkout quedó como estaba, con los archivos que chocan.
    Conflict(Vec<PathBuf>),
}

/// Integra el trabajo en su destino, fusionando su rama ahí (`merge_one`, que aborta si choca).
/// Bloqueante: es git, córrelo fuera del hilo de la interfaz. Se niega si el destino tiene cambios
/// en archivos que git sigue; los archivos nuevos no estorban (git no los pisa).
pub fn integrate(item: &Pending) -> Result<Merged, String> {
    let Some(destino) = item.destino.as_ref().filter(|_| !item.branch.trim().is_empty()) else {
        return Err("no encontré una rama tuya donde integrarlo: abre una en tu checkout y vuelve a intentarlo".to_string());
    };
    let lock = child_worktree::repo_lock(&item.repo_root);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match worktrees::current_branch(&destino.path) {
        Ok(Some(actual)) if actual == destino.branch => {}
        _ => return Err(format!("«{}» ya no está en la rama {}: vuelve a abrir la lista", destino.path.display(), destino.branch)),
    }
    let sucios = worktrees::entradas(&destino.path)
        .map_err(|error| format!("no pude revisar «{}»: {error}", destino.path.display()))?
        .iter()
        .filter(|entrada| !entrada.sin_seguimiento())
        .count();
    if sucios > 0 {
        let cuantos = if sucios == 1 { "1 cambio".to_string() } else { format!("{sucios} cambios") };
        return Err(format!("Commitea antes tus cambios: {} tiene {cuantos} sin commitear", destino.branch));
    }
    let carpeta = item.path.as_deref().filter(|path| path.is_dir());
    if let Some(path) = carpeta {
        child_worktree::ensure_managed(path)?;
        commitear_suelto(path, &item.branch)?;
    }
    let resultado = worktrees::merge_one(&destino.path, &item.branch).map_err(|error| error.to_string())?;
    if let worktrees::MergeOutcome::Conflict(conflicto) = resultado {
        return Ok(Merged::Conflict(conflicto.files));
    }
    let conservada = quitar_integrada(item, carpeta).err();
    Ok(if resultado == worktrees::MergeOutcome::Merged { Merged::Done(conservada) } else { Merged::Already(conservada) })
}

/// Con la rama ya fusionada, quita su carpeta y la rama; el error dice por qué se quedan.
fn quitar_integrada(item: &Pending, carpeta: Option<&Path>) -> Result<(), String> {
    if let Some(path) = carpeta {
        let quedan = se_perderia(path, &item.repo_root)?;
        if !quedan.is_empty() {
            return Err(format!("tiene archivos que no están en git ni en tu repo ({})", nombrar(&quedan)));
        }
        worktrees::remove_worktree(&item.repo_root, path, false).map_err(|error| error.to_string())?;
    }
    // `-D` porque `-d` compara con el checkout principal, y el destino puede ser otro: la fusión
    // recién hecha ya la contiene.
    worktrees::delete_branch(&item.repo_root, &item.branch, true).map_err(|error| error.to_string())
}

/// Tramos de ruta que delatan algo regenerable: perderlos al quitar la carpeta no duele.
const TRAMOS_REGENERABLES: &[&str] = &[
    "node_modules", "__pycache__", ".next", ".gradle", ".pytest_cache", ".venv", "target", "build", "dist", ".DS_Store",
];

/// Bajo este peso se comparan los bytes contra el checkout principal; sobre él, solo el tamaño.
const UN_MB: u64 = 1024 * 1024;

/// ¿Lo de `rel` en `worktree` se regenera solo? Un tramo conocido, un `.pyc`, o una carpeta
/// sobre ella (o ella misma) con `CACHEDIR.TAG` (la marca estándar de las carpetas de caché).
fn es_regenerable(rel: &Path, worktree: &Path) -> bool {
    let texto = rel.to_string_lossy().replace('\\', "/");
    if texto.ends_with(".pyc") {
        return true;
    }
    let partes: Vec<&str> = texto.split('/').filter(|parte| !parte.is_empty()).collect();
    if partes.iter().any(|parte| TRAMOS_REGENERABLES.contains(parte)) {
        return true;
    }
    let mut prefijo = PathBuf::new();
    for parte in partes {
        prefijo.push(parte);
        if worktree.join(&prefijo).join("CACHEDIR.TAG").is_file() {
            return true;
        }
    }
    false
}

/// ¿El mismo archivo, con el mismo contenido, ya está en el checkout principal? Si es
/// carpeta cuenta como único igual (su contenido no se compara); si pesa 1 MB o más vale
/// solo que los tamaños coincidan.
fn mismo_contenido_en_principal(rel: &Path, worktree: &Path, repo_root: &Path) -> bool {
    let en_hijo = worktree.join(rel);
    let en_principal = repo_root.join(rel);
    let Ok(meta_hijo) = std::fs::symlink_metadata(&en_hijo) else {
        return false;
    };
    if meta_hijo.is_dir() || !meta_hijo.is_file() {
        return false;
    }
    let Ok(meta_principal) = std::fs::symlink_metadata(&en_principal) else {
        return false;
    };
    if meta_principal.is_symlink() || !meta_principal.is_file() {
        return false;
    }
    if meta_hijo.len() != meta_principal.len() {
        return false;
    }
    if meta_hijo.len() >= UN_MB {
        return true;
    }
    matches!((std::fs::read(&en_hijo), std::fs::read(&en_principal)), (Ok(a), Ok(b)) if a == b)
}

/// Los ignorados de `worktree` que se perderían al quitarla y no están en el checkout
/// principal: las entradas `!!` de `git status` que no sean regenerables ni enlaces
/// simbólicos (un enlace no se pierde al borrarlo, apunta a otro lado). Relativos a
/// `worktree`, en el orden que los da git.
fn ignorados_unicos(worktree: &Path, repo_root: &Path) -> Vec<PathBuf> {
    let crudo = match salida_git(worktree, &["status", "--porcelain=v1", "-z", "--ignored", "--untracked-files=normal"]) {
        Ok(crudo) => crudo,
        Err(error) => {
            tracing::debug!(path = %worktree.display(), %error, "atic code: no pude listar los ignorados para Pendientes");
            return Vec::new();
        }
    };
    let mut unicos = Vec::new();
    let mut entradas = crudo.split(|b| *b == 0);
    while let Some(entrada) = entradas.next() {
        if entrada.len() <= 3 {
            continue;
        }
        if entrada[0] == b'R' || entrada[0] == b'C' {
            // Los renombres traen la ruta vieja en la entrada siguiente.
            entradas.next();
            continue;
        }
        if entrada[0] != b'!' || entrada[1] != b'!' {
            continue;
        }
        let ruta = String::from_utf8_lossy(&entrada[3..]).into_owned();
        let rel = PathBuf::from(ruta.trim_end_matches('/'));
        if rel.as_os_str().is_empty() {
            continue;
        }
        // Sin seguir enlaces: lo que apunta a otro lado no se pierde con la carpeta.
        match std::fs::symlink_metadata(worktree.join(&rel)) {
            Ok(meta) if meta.file_type().is_symlink() => continue,
            Ok(_) => {}
            Err(_) => continue,
        }
        if es_regenerable(&rel, worktree) {
            continue;
        }
        if mismo_contenido_en_principal(&rel, worktree, repo_root) {
            continue;
        }
        if !unicos.contains(&rel) {
            unicos.push(rel);
        }
    }
    unicos
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SIGUIENTE: AtomicU64 = AtomicU64::new(0);

    fn git_ok() -> bool {
        std::process::Command::new("git").arg("--version").output().is_ok_and(|salida| salida.status.success())
    }

    /// Corre git en `dir` y exige éxito (para armar el escenario del test).
    fn gg(dir: &Path, args: &[&str]) -> String {
        let salida = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .output()
            .expect("git para el test");
        assert!(salida.status.success(), "git {args:?} falló: {}", String::from_utf8_lossy(&salida.stderr));
        String::from_utf8_lossy(&salida.stdout).trim().to_string()
    }

    /// Un repo git temporal con un commit. Quien lo pide lo borra con `limpiar_repo`: nunca
    /// se toca un repo real ni los datos del usuario.
    fn repo_temporal() -> Option<PathBuf> {
        if !git_ok() {
            return None;
        }
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("atic-wp-repo-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok()?;
        gg(&dir, &["init"]);
        gg(&dir, &["config", "user.name", "Test"]);
        gg(&dir, &["config", "user.email", "test@localhost"]);
        gg(&dir, &["config", "core.autocrlf", "false"]);
        std::fs::write(dir.join("base.txt"), "base\n").ok()?;
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "base"]);
        Some(dir)
    }

    /// Borra el repo del test y los worktrees que colgaban de él (con `--force`: son todos
    /// del test).
    fn limpiar_repo(dir: &Path) {
        let raiz = worktrees::canonical(dir).unwrap_or_else(|_| dir.to_path_buf());
        if let Ok(lista) = worktrees::list_worktrees(dir) {
            for info in lista {
                let ruta = worktrees::canonical(&info.path).unwrap_or_else(|_| info.path.clone());
                if ruta != raiz {
                    let _ = worktrees::remove_worktree(dir, &info.path, true);
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// El hijo creado con `build_blocking` en el repo temporal: su worktree vive en la
    /// carpeta administrada de tests, como en los tests de `child_worktree`.
    fn hijo(repo: &Path, nombre: &str) -> child_worktree::ChildWorktree {
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let req = child_worktree::WorktreeRequest {
            parent_cwd: repo.to_path_buf(),
            parent_key: "c1-runa".into(),
            child_key: format!("{nombre}-{}-{n}", std::process::id()),
            label: "revisar pagos".into(),
            title: String::new(),
            from: String::new(),
            base: None,
            owns: Vec::new(),
            keep: false,
            integrate: child_worktree::Integrate::Manual,
            explicit_worktree: true,
        };
        match child_worktree::build_blocking(&req) {
            Ok(child_worktree::BuildOutcome::Worktree(built)) => {
                assert!(built.notes.is_empty(), "{:?}", built.notes);
                built.child
            }
            Ok(child_worktree::BuildOutcome::SharedFallback { .. }) => panic!("el repo temporal sí es un repo git"),
            Err(error) => panic!("no se pudo crear el worktree del test: {error}"),
        }
    }

    /// Deja un archivo commiteado en el worktree del hijo, con su commit propio.
    fn commitear(child: &child_worktree::ChildWorktree, archivo: &str, contenido: &str, mensaje: &str) {
        std::fs::write(child.path.join(archivo), contenido).unwrap();
        let hash = worktrees::commit_all(&child.path, mensaje).expect("commit del hijo").expect("el hijo sí dejó un cambio");
        assert!(!hash.is_empty());
    }

    /// El `Pending` de un hijo ya con trabajo, armado a mano como lo armaría `list_pending`
    /// (sin escanear toda la carpeta administrada, que otros tests comparten).
    fn pendiente_de(child: &child_worktree::ChildWorktree) -> Pending {
        Pending {
            repo_root: child.repo_root.clone(),
            repo_name: child.repo_root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            key: child.path.file_name().map(|n| n.to_string_lossy().into_owned()),
            path: Some(child.path.clone()),
            branch: child.branch.clone(),
            destino: Some(Destino { path: child.repo_root.clone(), branch: worktrees::current_branch(&child.repo_root).unwrap().unwrap() }),
            base: worktrees::merge_base_with_head(&child.repo_root, &child.branch),
            title: "trabajo del hijo".into(),
            from: None,
            incorporated: false,
            ahead: 1,
            files: 1,
            added: 1,
            removed: 0,
            uncommitted: 0,
            changed_at: 0,
            bytes: 0,
            unique_ignored: Vec::new(),
        }
    }

    fn repo_o_salta() -> Option<PathBuf> {
        match repo_temporal() {
            Some(dir) => Some(dir),
            None => {
                eprintln!("salta: git no está instalado");
                None
            }
        }
    }

    #[test]
    fn la_rama_legible_saca_el_prefijo_y_espacia() {
        assert_eq!(rama_legible("atic/c1-runa/c2-revisar-pagos"), "c1 runa c2 revisar pagos");
        assert_eq!(rama_legible("sin-prefijo"), "sin prefijo");
    }

    #[test]
    fn lo_regenerable_no_cuenta_como_unico() {
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("atic-wp-cache-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("cache")).unwrap();
        std::fs::write(base.join("cache").join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n").unwrap();
        std::fs::write(base.join("cache").join("datos.bin"), "datos").unwrap();
        assert!(es_regenerable(Path::new("cache/datos.bin"), &base), "la carpeta con CACHEDIR.TAG es caché");
        assert!(es_regenerable(Path::new("target/debug/app"), &base));
        assert!(es_regenerable(Path::new("src/app.pyc"), &base));
        assert!(es_regenerable(Path::new(".DS_Store"), &base));
        assert!(!es_regenerable(Path::new(".env"), &base));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn guardar_quita_la_carpeta_y_deja_la_rama() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let child = hijo(&repo, "guardar");
        commitear(&child, "trabajo.txt", "trabajo\n", "trabajo del hijo");
        let ruta = child.path.clone();
        let rama = child.branch.clone();
        save_for_later(&pendiente_de(&child)).expect("guardar sin nada colgando");
        assert!(!ruta.exists(), "la carpeta se quitó");
        assert!(worktrees::branch_exists(&repo, &rama).unwrap(), "la rama quedó guardada");
        let _ = worktrees::delete_branch(&repo, &rama, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn guardar_commitea_lo_suelto_y_se_niega_si_algo_se_perderia() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let child = hijo(&repo, "sucio-guardar");
        std::fs::write(child.path.join("suelto.txt"), "suelto\n").unwrap();
        std::fs::write(child.path.join(".env"), "CLAVE=1\n").unwrap();
        let error = save_for_later(&pendiente_de(&child)).expect_err("un .env propio se perdería");
        assert!(error.contains(".env") && !error.contains("suelto"), "{error}");
        assert!(child.path.join(".env").is_file(), "no se borró nada");
        std::fs::remove_file(child.path.join(".env")).unwrap();
        save_for_later(&pendiente_de(&child)).expect("sin nada que perder, se guarda");
        assert!(!child.path.exists());
        let suelto = format!("{}:suelto.txt", child.branch);
        assert_eq!(gg(&repo, &["show", suelto.as_str()]), "suelto");
        limpiar_repo(&repo);
    }

    #[test]
    fn el_diff_se_parte_por_archivo_sin_confundir_lineas_con_cabeceras() {
        let diff = "diff --git a/src/a b.rs b/src/a b.rs\nindex 1..2 100644\n--- a/src/a b.rs\t\n+++ b/src/a b.rs\t\n@@ -1,2 +1,2 @@\n igual\n--- era un comentario\n+++ ahora es otro\n\
                    diff --git a/logo.png b/logo.png\nindex 1..2 100644\nBinary files a/logo.png and b/logo.png differ\n\
                    diff --git a/viejo.txt b/nuevo.txt\nsimilarity index 100%\nrename from viejo.txt\nrename to nuevo.txt\n";
        let lista = partir_diff(diff);
        let resumen: Vec<(&str, usize, usize, bool)> = lista.iter().map(|c| (c.path.as_str(), c.added, c.removed, c.patch.is_empty())).collect();
        assert_eq!(resumen, vec![("src/a b.rs", 1, 1, false), ("logo.png", 0, 0, true), ("nuevo.txt", 0, 0, true)]);
    }

    #[test]
    fn los_cambios_traen_lo_commiteado_y_lo_suelto() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let child = hijo(&repo, "ver-cambios");
        commitear(&child, "hecho.txt", "uno\ndos\n", "hecho");
        std::fs::write(child.path.join("suelto.txt"), "tres\n").unwrap();
        std::fs::write(child.path.join(".env"), "CLAVE=1\n").unwrap();
        std::fs::write(child.path.join(".env.local"), "CLAVE=2\n").unwrap();
        gg(&child.path, &["add", "-f", ".env.local"]);
        let resumen = |lista: Vec<FileChange>| lista.into_iter().map(|c| (c.path, c.added, c.removed)).collect::<Vec<_>>();
        let mut item = pendiente_de(&child);
        assert_eq!(resumen(changes(&item).unwrap()), vec![("hecho.txt".to_string(), 2, 0), ("suelto.txt".to_string(), 1, 0)]);
        item.path = None;
        assert_eq!(resumen(changes(&item).unwrap()), vec![("hecho.txt".to_string(), 2, 0)], "guardado: solo lo de su rama");
        limpiar_repo(&repo);
    }

    /// El `.gitignore` con `.env` va commiteado antes de crear al hijo, para que lo herede.
    fn repo_con_env_ignorado() -> Option<PathBuf> {
        let repo = repo_temporal()?;
        std::fs::write(repo.join(".gitignore"), ".env\n").unwrap();
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "ignora .env"]);
        Some(repo)
    }

    #[test]
    fn guardar_se_niega_con_un_env_ignorado_unico() {
        let Some(repo) = repo_con_env_ignorado() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let child = hijo(&repo, "con-env");
        commitear(&child, "trabajo.txt", "trabajo\n", "trabajo del hijo");
        std::fs::write(child.path.join(".env"), "secreto=1\n").unwrap();
        let error = save_for_later(&pendiente_de(&child)).expect_err("con un .env único no se guarda");
        assert!(error.contains(".env"), "{error}");
        assert!(child.path.is_dir(), "no se tocó nada");
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn un_env_igual_al_del_principal_no_cuenta() {
        let Some(repo) = repo_con_env_ignorado() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let child = hijo(&repo, "env-igual");
        commitear(&child, "trabajo.txt", "trabajo\n", "trabajo del hijo");
        std::fs::write(child.path.join(".env"), "secreto=1\n").unwrap();
        std::fs::write(repo.join(".env"), "secreto=1\n").unwrap();
        save_for_later(&pendiente_de(&child)).expect("el .env también está en el principal: no se pierde nada");
        assert!(!child.path.exists(), "la carpeta se quitó igual");
        assert!(worktrees::branch_exists(&repo, &child.branch).unwrap());
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn descartar_deja_el_respaldo_y_deshacer_recupera_el_mismo_commit() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let child = hijo(&repo, "descartar");
        commitear(&child, "trabajo.txt", "trabajo\n", "trabajo del hijo");
        // Algo suelto sin commitear: el descarte lo commitea antes de respaldar.
        std::fs::write(child.path.join("extra.txt"), "extra\n").unwrap();
        let rama = child.branch.clone();
        let ruta = child.path.clone();
        let gone = discard(&pendiente_de(&child)).expect("descartar commitea lo suelto y respalda la punta");
        assert_eq!(gone.branch, rama);
        assert_eq!(gone.repo_root, child.repo_root);
        assert!(!gone.tip.is_empty());
        assert!(!ruta.exists(), "la carpeta se quitó");
        assert!(!worktrees::branch_exists(&repo, &rama).unwrap(), "la rama se borró");
        let respaldo = format!("refs/atic/descartadas/{rama}");
        let linea = gg(&repo, &["show-ref", "--verify", respaldo.as_str()]);
        assert!(linea.contains(&gone.tip), "{linea}");
        let asunto = gg(&repo, &["log", "-1", "--format=%s", gone.tip.as_str()]);
        assert!(asunto.contains("automático"), "{asunto}");
        // Con la rama recreada a mano en otra punta, deshacer se niega sin tocarla.
        gg(&repo, &["branch", rama.as_str()]);
        let error = undo_discard(&gone).expect_err("con otra punta no se deshace");
        assert!(error.contains("ya existe"), "{error}");
        let _ = worktrees::delete_branch(&repo, &rama, true);
        undo_discard(&gone).expect("deshacer recrea la rama en la punta respaldada");
        assert!(worktrees::branch_exists(&repo, &rama).unwrap());
        let punta_repo = format!("refs/heads/{rama}");
        assert_eq!(gg(&repo, &["rev-parse", punta_repo.as_str()]), gone.tip);
        let salida = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["show-ref", "--verify", "--quiet", respaldo.as_str()])
            .output()
            .expect("git para el test");
        assert!(!salida.status.success(), "el respaldo se borró al deshacer");
        let _ = worktrees::delete_branch(&repo, &rama, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn integrar_se_niega_con_el_checkout_sucio_y_fusiona_limpio() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let child = hijo(&repo, "integrar");
        commitear(&child, "integrable.txt", "integrable\n", "trabajo integrable");
        let item = pendiente_de(&child);
        // Un archivo nuevo en tu carpeta no estorba; uno seguido con cambios sí.
        std::fs::write(repo.join("sucio.txt"), "sucio\n").unwrap();
        std::fs::write(repo.join("base.txt"), "a medias\n").unwrap();
        let error = integrate(&item).expect_err("con el checkout sucio no se integra");
        assert!(error.contains("sin commitear"), "{error}");
        assert!(!repo.join("integrable.txt").exists(), "no se fusionó nada");
        gg(&repo, &["checkout", "--", "base.txt"]);
        assert_eq!(integrate(&item).expect("limpio sí se integra"), Merged::Done(None));
        assert!(!child.path.exists() && !worktrees::branch_exists(&repo, &child.branch).unwrap(), "integrado, no queda nada suyo");
        assert_eq!(std::fs::read_to_string(repo.join("integrable.txt")).unwrap(), "integrable\n");
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn se_integra_en_el_checkout_del_que_salio_y_no_en_el_principal() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        // El principal en su rama y `dev`, más adelante, abierta en otra carpeta: de ahí sale el hijo.
        let dev = std::env::temp_dir().join(format!("atic-wp-dev-{}-{}", std::process::id(), SIGUIENTE.fetch_add(1, Ordering::Relaxed)));
        gg(&repo, &["worktree", "add", "-b", "dev", dev.to_str().unwrap()]);
        std::fs::write(dev.join("solo-dev.txt"), "dev\n").unwrap();
        gg(&dev, &["add", "-A"]);
        gg(&dev, &["commit", "-m", "avance de dev"]);
        let child = hijo(&dev, "de-dev");
        commitear(&child, "trabajo.txt", "trabajo\n", "trabajo del hijo");
        let item = pending_of(&child).expect("espera una decisión");
        assert_eq!(item.destino.as_ref().map(|d| d.branch.as_str()), Some("dev"));
        assert_eq!((item.ahead, item.files), (1, 1), "solo lo suyo, no todo dev");
        assert_eq!(integrate(&item).unwrap(), Merged::Done(None));
        assert!(dev.join("trabajo.txt").is_file());
        assert!(!repo.join("trabajo.txt").exists() && !repo.join("solo-dev.txt").exists(), "el principal no se toca");
        limpiar_repo(&repo);
    }

    #[test]
    fn un_choque_devuelve_conflict_y_deja_el_checkout_limpio() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        std::fs::write(repo.join("compartido.txt"), "uno\ndos\ntres\n").unwrap();
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "compartido"]);
        let child = hijo(&repo, "choque");
        commitear(&child, "compartido.txt", "uno\ndel hijo\ntres\n", "cambio del hijo");
        std::fs::write(repo.join("compartido.txt"), "uno\ndel principal\ntres\n").unwrap();
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "cambio del principal"]);
        let resultado = integrate(&pendiente_de(&child)).expect("el choque es un resultado, no un error");
        match resultado {
            Merged::Conflict(archivos) => {
                assert!(archivos.contains(&PathBuf::from("compartido.txt")), "{archivos:?}");
            }
            otro => panic!("tenían que chocar: {otro:?}"),
        }
        assert!(!worktrees::is_dirty(&repo).unwrap(), "el checkout quedó limpio tras abortar");
        let texto_repo = std::fs::read_to_string(repo.join("compartido.txt")).unwrap();
        assert!(texto_repo.contains("del principal"), "{texto_repo}");
        assert!(!texto_repo.contains("<<<<<<<"), "{texto_repo}");
        let _ = worktrees::remove_worktree(&repo, &child.path, true);
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn la_descripcion_guarda_el_nombre_y_la_conversacion() {
        let par = |a: Option<&str>, b: Option<&str>| (a.map(str::to_string), b.map(str::to_string));
        assert_eq!(describir(" ", ""), None);
        assert_eq!(leer_descripcion(&describir("Lista\n de pruebas", "Mejorar Atic").unwrap()), par(Some("Lista de pruebas"), Some("Mejorar Atic")));
        assert_eq!(leer_descripcion(&describir("", "Mejorar Atic").unwrap()), par(None, Some("Mejorar Atic")));
        assert_eq!(leer_descripcion(&describir("Solo nombre", "").unwrap()), par(Some("Solo nombre"), None));
        assert_eq!(leer_descripcion(""), par(None, None));
    }

    #[test]
    fn lo_copiado_con_cherry_pick_cuenta_como_incorporado_y_deshacer_recupera_el_nombre() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let child = hijo(&repo, "copiada");
        commitear(&child, "uno.txt", "uno\n", "primer trabajo");
        commitear(&child, "dos.txt", "dos\n", "segundo trabajo");
        worktrees::describe_branch(&repo, &child.branch, &describir("Arreglar pagos", "Tienda").unwrap()).unwrap();
        // El destino avanza por su lado, así que las copias quedan con otro hash.
        std::fs::write(repo.join("otro.txt"), "otro\n").unwrap();
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "avance"]);
        let ver = || pending_of(&child).expect("no está fusionada: sigue en la lista");
        let antes = ver();
        assert_eq!((antes.title.as_str(), antes.from.as_deref(), antes.incorporated), ("Arreglar pagos", Some("Tienda"), false));
        gg(&repo, &["cherry-pick", format!("{}~1", child.branch).as_str()]);
        assert!(!ver().incorporated, "falta uno de los dos");
        gg(&repo, &["cherry-pick", child.branch.as_str()]);
        assert!(ver().incorporated);
        std::fs::write(child.path.join("suelto.txt"), "suelto\n").unwrap();
        assert!(!ver().incorporated, "lo suelto todavía no está en ninguna parte");
        std::fs::remove_file(child.path.join("suelto.txt")).unwrap();
        let gone = discard(&ver()).expect("descartar");
        undo_discard(&gone).expect("deshacer");
        assert_eq!(leer_descripcion(&worktrees::branch_description(&repo, &child.branch).unwrap()).0.as_deref(), Some("Arreglar pagos"));
        let _ = worktrees::delete_branch(&repo, &child.branch, true);
        limpiar_repo(&repo);
    }

    #[test]
    fn una_rama_guardada_aparece_en_la_lista() {
        let Some(repo) = repo_o_salta() else {
            return;
        };
        let guardada = hijo(&repo, "guardada-lista");
        commitear(&guardada, "guardado.txt", "guardado\n", "trabajo guardado");
        save_for_later(&pendiente_de(&guardada)).expect("guardar la primera");
        // Sin ninguna carpeta en disco, el repo se encuentra por su nota.
        assert!(list_pending(&[]).iter().any(|p| p.branch == guardada.branch), "guardar la última no la pierde de vista");
        // Sin la nota (carpetas quitadas por una versión anterior), basta con que Atic conozca el proyecto.
        let nota = guardada.path.parent().unwrap().join(".repo");
        std::fs::remove_file(&nota).expect("la nota estaba");
        assert!(!list_pending(&[]).iter().any(|p| p.branch == guardada.branch));
        let veces = list_pending(&[repo.clone(), repo.clone()]).iter().filter(|p| p.branch == guardada.branch).count();
        assert_eq!(veces, 1, "un repo conocido dos veces no se repite");
        let viva = hijo(&repo, "viva-lista");
        commitear(&viva, "vivo.txt", "vivo\n", "trabajo vivo");
        let lista = list_pending(&[]);
        let hallada = lista.iter().find(|p| p.branch == guardada.branch).expect("la guardada aparece en la lista");
        assert_eq!(hallada.path, None);
        assert_eq!(hallada.key, None);
        assert_eq!(hallada.uncommitted, 0);
        assert_eq!(hallada.ahead, 1);
        assert_eq!(hallada.title, "trabajo guardado");
        assert_eq!(hallada.bytes, 0);
        assert!(!hallada.branch.starts_with("atic/integration/"));
        let viva_en_lista = lista.iter().find(|p| p.branch == viva.branch).expect("la viva sigue en la lista");
        assert!(viva_en_lista.path.as_deref().is_some_and(|ruta| misma_ruta(ruta, &viva.path)));
        assert!(viva_en_lista.bytes > 0, "la carpeta viva ocupa algo");
        let _ = worktrees::remove_worktree(&repo, &viva.path, true);
        let _ = worktrees::delete_branch(&repo, &guardada.branch, true);
        let _ = worktrees::delete_branch(&repo, &viva.branch, true);
        limpiar_repo(&repo);
    }
}
