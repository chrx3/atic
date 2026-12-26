//! Lo que muestra el panel de cambios: por cada repositorio del espacio, su
//! rama y los archivos modificados con las líneas que suman y quitan
//! (`git status` y `git diff --numstat` contra el último commit). Corre `git`:
//! va en segundo plano.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Un archivo nuevo más grande que esto no se cuenta línea por línea.
const MAX_COUNT_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    pub name: String,
    /// La carpeta dentro del repositorio («» si está en la raíz).
    pub dir: String,
    /// `N` sin seguimiento, `A` agregado, `M` modificado, `D` borrado,
    /// `R` renombrado (las letras de la referencia). Se deriva de las dos
    /// columnas sin romper a quien ya la usa.
    pub status: char,
    /// La columna izquierda de git (`X`): lo preparado.
    pub staged: char,
    /// La columna derecha (`Y`): lo sin preparar.
    pub worktree: char,
    /// En un renombre, el nombre viejo (solo el nombre, sin carpeta).
    pub from: Option<String>,
    pub added: usize,
    pub removed: usize,
}

/// En qué sección del panel va un archivo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Staged,
    Work,
    Untracked,
    Conflict,
}

impl FileChange {
    /// Dos en conflicto (`UU`/`AA`/`DD`/`AU`/`UA`/`DU`/`UD`).
    pub fn is_conflict(&self) -> bool {
        section_of(self.staged, self.worktree) == Section::Conflict
    }

    pub fn section(&self) -> Section {
        section_of(self.staged, self.worktree)
    }

    /// «viejo → nuevo» en renombres; si no, el nombre.
    pub fn display_name(&self) -> String {
        match &self.from {
            Some(from) => format!("{from} → {}", self.name),
            None => self.name.clone(),
        }
    }
}

/// En qué sección cae un par de columnas `XY` de git (la regla del panel y la del celular).
pub(crate) fn section_of(staged: char, worktree: char) -> Section {
    if matches!((staged, worktree), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
        Section::Conflict
    } else if (staged, worktree) == ('?', '?') {
        Section::Untracked
    } else if worktree == ' ' {
        // Todo lo suyo está preparado. Con algo sin preparar (`MM`) va en «Cambios»,
        // donde se puede preparar lo que falta.
        Section::Staged
    } else {
        Section::Work
    }
}

/// La letra de estado que se muestra, a partir de las dos columnas.
pub(crate) fn letter_of(x: u8, y: u8) -> char {
    match (x, y) {
        (b'?', _) => 'N',
        (b'A', _) => 'A',
        (b'D', _) | (_, b'D') => 'D',
        (b'R', _) | (b'C', _) => 'R',
        _ => 'M',
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Repo {
    pub name: String,
    /// La raíz del repositorio (o la carpeta, si no es uno).
    pub root: PathBuf,
    pub branch: Option<String>,
    /// `(por subir, por bajar)` respecto del remoto; `None` sin remoto.
    pub ahead_behind: Option<(usize, usize)>,
    /// Lo preparado (`git diff --cached --numstat`): suma y quita.
    pub staged_added: usize,
    pub staged_removed: usize,
    /// Lo sin preparar (`git diff --numstat`): suma y quita.
    pub work_added: usize,
    pub work_removed: usize,
    pub files: Vec<FileChange>,
    /// Una carpeta del espacio que no es un repositorio git.
    pub is_repo: bool,
    /// Lo que dijo git cuando falló (`None` si leyó bien o no es un repo).
    /// Con error, `files` va vacío: no es que esté limpio.
    pub error: Option<String>,
}

impl Repo {
    /// Los archivos de una sección, en el orden en que van en el panel.
    pub fn in_section(&self, section: Section) -> Vec<&FileChange> {
        self.files.iter().filter(|f| f.section() == section).collect()
    }
}

pub(crate) fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn output(command: &mut Command) -> Option<Vec<u8>> {
    let output = command.output().ok()?;
    output.status.success().then_some(output.stdout)
}

/// Corre git y trae su salida, o por qué falló (sin git, repo roto, sin permiso).
/// El panel distingue así un repo limpio de uno que no se pudo leer. Todo va
/// como argumentos (nunca por shell).
pub(crate) fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    match git(dir).args(args).output() {
        Ok(output) if output.status.success() => Ok(output.stdout),
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if detail.is_empty() { output.status.to_string() } else { detail })
        }
        Err(error) => Err(error.to_string()),
    }
}

fn line(bytes: Vec<u8>) -> Option<String> {
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// El estado de los repositorios de estas carpetas (cada uno una vez); las
/// carpetas que no son un repositorio van igual, para decirlo.
pub fn status(folders: &[PathBuf]) -> Vec<Repo> {
    let mut out: Vec<Repo> = Vec::new();
    for folder in folders {
        match output(git(folder).args(["rev-parse", "--show-toplevel"])).and_then(line) {
            Some(root) => {
                let root = PathBuf::from(root);
                if !out.iter().any(|r| r.root == root) {
                    out.push(repo(&root));
                }
            }
            None => out.push(Repo { name: short(folder), root: folder.clone(), branch: None, ahead_behind: None, staged_added: 0, staged_removed: 0, work_added: 0, work_removed: 0, files: Vec::new(), is_repo: false, error: None }),
        }
    }
    out
}

fn short(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

fn repo(root: &Path) -> Repo {
    let name = short(root);
    let branch = output(git(root).args(["rev-parse", "--abbrev-ref", "HEAD"])).and_then(line);
    let ahead_behind = upstream_counts(root);
    let status = run(root, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
    let entries = status.as_ref().map(|raw| parse_status(raw)).unwrap_or_default();
    // Si el estado falló, los archivos van vacíos pero no está limpio: se avisa.
    let error = status.err();
    let counts = output(git(root).args(["diff", "--numstat", "-z", "HEAD"]))
        .map(|raw| parse_numstat(&raw))
        .unwrap_or_default();
    // Lo preparado y lo sin preparar, por sección (`--cached` y el árbol).
    let staged = summed_numstat(root, &["diff", "--cached", "--numstat", "-z"]);
    let work = summed_numstat(root, &["diff", "--numstat", "-z"]);
    let files = entries
        .into_iter()
        .map(|entry| {
            let path = root.join(&entry.rel);
            let (added, removed) = counts.get(&entry.rel).copied().unwrap_or_else(|| {
                if matches!(entry.status, 'A' | 'N') {
                    (count_lines(&path), 0)
                } else {
                    (0, 0)
                }
            });
            let (dir, name) = match entry.rel.rsplit_once('/') {
                Some((dir, name)) => (dir.to_string(), name.to_string()),
                None => (String::new(), entry.rel.clone()),
            };
            FileChange { path, name, dir, status: entry.status, staged: entry.staged, worktree: entry.worktree, from: entry.from, added, removed }
        })
        .collect();
    Repo { name, root: root.to_path_buf(), branch, ahead_behind, staged_added: staged.0, staged_removed: staged.1, work_added: work.0, work_removed: work.1, files, is_repo: true, error }
}

/// `(por subir, por bajar)` contra el remoto (`@{u}...HEAD`): la izquierda son
/// los del remoto que faltan aquí y la derecha los de aquí que faltan allá.
/// Sin remoto, `None` (y el panel no muestra las flechas).
pub(crate) fn upstream_counts(root: &Path) -> Option<(usize, usize)> {
    let out = run(root, &["rev-list", "--left-right", "--count", "@{u}...HEAD"]).ok()?;
    let text = String::from_utf8_lossy(&out);
    let mut parts = text.split_whitespace();
    let (behind, ahead) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    Some((ahead, behind))
}

/// Suma y quita de un `git diff --numstat -z` (preparado o del árbol).
fn summed_numstat(root: &Path, args: &[&str]) -> (usize, usize) {
    let counts = output(git(root).args(args)).map(|raw| parse_numstat(&raw)).unwrap_or_default();
    counts.values().fold((0, 0), |(added, removed), (a, r)| (added + a, removed + r))
}

/// Lo que cambió en `dir` para el celular (`phone.rs`): la rama y, por archivo, su ruta
/// relativa a `dir` (con `/`), su estado y las líneas que suma y quita. Si `dir` es una
/// subcarpeta del repositorio, solo lo de adentro. `None` si no es un repositorio.
pub(crate) fn changes_in(dir: &Path) -> Option<(Option<String>, Vec<(String, char, usize, usize)>)> {
    let root = PathBuf::from(output(git(dir).args(["rev-parse", "--show-toplevel"])).and_then(line)?);
    let prefix = output(git(dir).args(["rev-parse", "--show-prefix"])).and_then(line).unwrap_or_default();
    let repo = repo(&root);
    let files = within(&prefix, repo.files.into_iter().map(|f| {
        let rel = f.path.strip_prefix(&root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        (rel, f.status, f.added, f.removed)
    }));
    Some((repo.branch, files))
}

/// La rama de `dir`, si es un repositorio.
pub(crate) fn branch_of(dir: &Path) -> Option<String> {
    output(git(dir).args(["rev-parse", "--abbrev-ref", "HEAD"])).and_then(line)
}

/// Solo lo que está bajo `prefix` (la subcarpeta, como la da `--show-prefix`), relativo a ella.
fn within(prefix: &str, files: impl Iterator<Item = (String, char, usize, usize)>) -> Vec<(String, char, usize, usize)> {
    files
        .filter_map(|(rel, status, added, removed)| {
            let inner = rel.strip_prefix(prefix)?;
            (!inner.is_empty()).then(|| (inner.to_string(), status, added, removed))
        })
        .collect()
}

/// Una entrada de `git status --porcelain=v1 -z`: las dos columnas y, en
/// renombres, de dónde viene.
struct RawEntry {
    rel: String,
    status: char,
    staged: char,
    worktree: char,
    from: Option<String>,
}

/// `git status --porcelain=v1 -z`: `XY ruta\0`; los renombres traen la ruta
/// vieja en la entrada siguiente.
fn parse_status(raw: &[u8]) -> Vec<RawEntry> {
    let mut out = Vec::new();
    let mut entries = raw.split(|b| *b == 0).filter(|e| e.len() > 3);
    while let Some(entry) = entries.next() {
        let (x, y) = (entry[0], entry[1]);
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        let from = if x == b'R' || x == b'C' {
            entries.next().map(|old| {
                let old = String::from_utf8_lossy(old).into_owned();
                old.rsplit('/').next().unwrap_or(&old).to_string()
            })
        } else {
            None
        };
        let status = letter_of(x, y);
        out.push(RawEntry { rel: path, status, staged: x as char, worktree: y as char, from });
    }
    out
}

/// `git diff --numstat -z`: `sumadas\tquitadas\truta\0`; en un renombre la
/// ruta va vacía y siguen la vieja y la nueva. Los binarios traen `-`.
pub(crate) fn parse_numstat(raw: &[u8]) -> HashMap<String, (usize, usize)> {
    let mut out = HashMap::new();
    let mut parts = raw.split(|b| *b == 0);
    while let Some(entry) = parts.next() {
        let text = String::from_utf8_lossy(entry);
        let mut fields = text.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            parts.next();
            parts.next().map(|p| String::from_utf8_lossy(p).into_owned()).unwrap_or_default()
        } else {
            path.to_string()
        };
        out.insert(path, (added.parse().unwrap_or(0), removed.parse().unwrap_or(0)));
    }
    out
}

pub(crate) fn count_lines(path: &Path) -> usize {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_COUNT_BYTES => std::fs::read(path)
            .ok()
            .filter(|bytes| !bytes.iter().take(8192).any(|b| *b == 0))
            .map(|bytes| bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()).count())
            .unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_el_estado_con_nuevos_borrados_y_renombres() {
        let raw = b" M src/a.rs\0?? nuevo.txt\0R  b.rs\0viejo.rs\0 D borrado.rs\0A  agregado.rs\0";
        let parsed: Vec<(String, char)> = parse_status(raw).into_iter().map(|e| (e.rel, e.status)).collect();
        assert_eq!(
            parsed,
            vec![
                ("src/a.rs".to_string(), 'M'),
                ("nuevo.txt".to_string(), 'N'),
                ("b.rs".to_string(), 'R'),
                ("borrado.rs".to_string(), 'D'),
                ("agregado.rs".to_string(), 'A'),
            ]
        );
    }

    #[test]
    fn guarda_las_dos_columnas_y_el_origen_de_los_renombres() {
        // `M.`, `.M`, `MM`, `A.`, `??`, `UU` y `R.` con su origen.
        let raw = b"M  a.rs\0 M b.rs\0MM c.rs\0A  d.rs\0?? e.rs\0UU f.rs\0R  g.rs\0viejo.rs\0";
        let parsed = parse_status(raw);
        let cols: Vec<(char, char, char, Option<&str>)> =
            parsed.iter().map(|e| (e.status, e.staged, e.worktree, e.from.as_deref())).collect();
        assert_eq!(
            cols,
            vec![
                ('M', 'M', ' ', None),
                ('M', ' ', 'M', None),
                ('M', 'M', 'M', None),
                ('A', 'A', ' ', None),
                ('N', '?', '?', None),
                ('M', 'U', 'U', None),
                ('R', 'R', ' ', Some("viejo.rs")),
            ]
        );
        // Las secciones del panel: preparado, sin preparar, sin seguimiento y conflictos.
        let sections: Vec<Section> = parsed.iter().map(|e| change_of(e).section()).collect();
        assert_eq!(
            sections,
            vec![
                Section::Staged,
                Section::Work,
                Section::Work,
                Section::Staged,
                Section::Untracked,
                Section::Conflict,
                Section::Staged,
            ]
        );
        // Un `DU` también es conflicto.
        assert!(change_of(&parse_status(b"DU h.rs\0")[0]).is_conflict());
    }

    #[cfg(test)]
    fn change_of(entry: &RawEntry) -> FileChange {
        FileChange {
            path: PathBuf::from(&entry.rel),
            name: entry.rel.clone(),
            dir: String::new(),
            status: entry.status,
            staged: entry.staged,
            worktree: entry.worktree,
            from: entry.from.clone(),
            added: 0,
            removed: 0,
        }
    }

    #[test]
    fn desde_una_subcarpeta_solo_lo_de_adentro() {
        let files = vec![("app/src/a.kt".to_string(), 'M', 1, 0), ("README.md".to_string(), 'M', 2, 2), ("app/b.apk".to_string(), 'N', 0, 0)];
        let inner = within("app/", files.clone().into_iter());
        assert_eq!(inner, vec![("src/a.kt".to_string(), 'M', 1, 0), ("b.apk".to_string(), 'N', 0, 0)]);
        // En la raíz no hay prefijo: va todo.
        assert_eq!(within("", files.clone().into_iter()), files);
    }

    #[test]
    fn el_estado_fallido_se_distinguen_de_un_repo_limpio() {
        // `git -C` en una carpeta que no existe falla: no es que esté limpio.
        assert!(run(std::path::Path::new("/definitivamente/no/existe-atic"), &["status", "--porcelain=v1", "-z"]).is_err());
        let clean = Repo { name: "r".into(), root: PathBuf::from("/r"), branch: Some("main".into()), ahead_behind: None, staged_added: 0, staged_removed: 0, work_added: 0, work_removed: 0, files: Vec::new(), is_repo: true, error: None };
        let broken = Repo { error: Some("fatal: repo roto".into()), ..clean.clone() };
        assert!(clean.error.is_none());
        assert!(broken.error.is_some());
        assert_ne!(clean, broken);
    }

    #[test]
    fn una_carpeta_sin_git_se_dice_igual() {
        let dir = std::env::temp_dir().join(format!("atic-nogit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let repos = status(&[dir.clone()]);
        // El temporal no está dentro de un repositorio.
        if repos.first().is_some_and(|r| !r.is_repo) {
            assert_eq!(repos[0].root, dir);
            assert!(repos[0].files.is_empty() && repos[0].branch.is_none());
            assert!(repos[0].error.is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cuenta_las_lineas_tambien_en_renombres_y_binarios() {
        let raw = b"3\t1\tsrc/a.rs\x000\t0\t\x00viejo.rs\x00nuevo.rs\x00-\t-\tlogo.png\x00";
        let counts = parse_numstat(raw);
        assert_eq!(counts.get("src/a.rs"), Some(&(3, 1)));
        assert_eq!(counts.get("nuevo.rs"), Some(&(0, 0)));
        assert_eq!(counts.get("logo.png"), Some(&(0, 0)));
        assert_eq!(counts.len(), 3);
    }
}
