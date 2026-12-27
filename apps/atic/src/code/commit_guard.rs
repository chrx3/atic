//! El freno del commit automático de los subagentes: qué archivos nuevos no entran aunque falten
//! en el .gitignore. Se frenan las carpetas que se regeneran solas (compilaciones, dependencias,
//! cachés), los .env y los archivos enormes; lo que git ya sigue se commitea siempre.
//!
//! Lo frenado queda en su carpeta y se le cuenta al padre. Lo regenerable no cuenta como trabajo
//! pendiente y se borra junto con el worktree; un .env propio o un archivo enorme sí cuentan, y
//! mientras existan la carpeta se conserva.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::worktrees::{self, Result};

/// Desde cuánto un archivo nuevo es enorme: GitHub avisa a los 50 MB y rechaza a los 100.
const ENORME: u64 = 50 * 1024 * 1024;

/// Carpetas que son lo que su nombre dice, sin mirar adentro.
const REGENERABLES: [&str; 8] =
    ["node_modules", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".gradle", ".next", ".parcel-cache"];

/// La firma que manda la especificación de CACHEDIR.TAG (la dejan cargo, pytest, uv…).
const FIRMA_CACHE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Por qué un archivo nuevo quedó fuera del commit automático.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motivo {
    /// Compilación, dependencias o caché: se vuelve a generar.
    Regenerable,
    /// Un .env. Con copia, el checkout principal ya tiene el mismo: borrarlo no pierde nada.
    Secreto { copia: bool },
    /// Pesa más que ENORME (sus bytes).
    Enorme(u64),
}

impl Motivo {
    /// Se puede borrar con el worktree sin perder nada.
    fn desechable(self) -> bool {
        matches!(self, Motivo::Regenerable | Motivo::Secreto { copia: true })
    }

    pub fn texto(self) -> String {
        match self {
            Motivo::Regenerable => "se regenera".to_string(),
            Motivo::Secreto { .. } => "puede tener claves".to_string(),
            Motivo::Enorme(bytes) => format!("pesa {} MB", bytes / (1024 * 1024)),
        }
    }
}

/// Lo que quedó fuera: un archivo, o la carpeta regenerable entera (una vez, no por archivo).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Omitido {
    pub path: PathBuf,
    pub motivo: Motivo,
}

/// El resultado de commit_safe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guardado {
    /// El commit nuevo; None si no había nada que commitear.
    pub hash: Option<String>,
    pub fuera: Vec<Omitido>,
}

/// Una ruta con «/» y sin la barra final, como la entiende git.
fn con_barras(ruta: &Path) -> String {
    ruta.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string()
}

/// ¿Trae dir un CACHEDIR.TAG de verdad? El nombre solo no basta.
fn marcada_como_cache(dir: &Path) -> bool {
    let mut inicio = [0u8; FIRMA_CACHE.len()];
    std::fs::File::open(dir.join("CACHEDIR.TAG")).and_then(|mut f| f.read_exact(&mut inicio)).is_ok() && inicio == *FIRMA_CACHE
}

/// ¿Es dir la salida de una herramienta? «target» solo vale con señas de cargo o de maven: es un
/// nombre que también puede tener una carpeta de código.
fn es_regenerable(dir: &Path) -> bool {
    let nombre = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if REGENERABLES.contains(&nombre) || marcada_como_cache(dir) || dir.join("pyvenv.cfg").is_file() {
        return true;
    }
    let hermano = |archivo: &str| dir.parent().is_some_and(|padre| padre.join(archivo).is_file());
    nombre == "target"
        && ((hermano("Cargo.toml") && (dir.join("debug").is_dir() || dir.join("release").is_dir()))
            || (hermano("pom.xml") && dir.join("classes").is_dir()))
}

/// Un .env con valores; las plantillas (.env.example y parecidas) sí van en git.
pub(super) fn es_env(nombre: &str) -> bool {
    let Some(resto) = nombre.strip_prefix(".env") else {
        return false;
    };
    let plantilla = ["example", "sample", "template", "dist", "defaults"].iter().any(|fin| resto.ends_with(&format!(".{fin}")));
    (resto.is_empty() || resto.starts_with('.')) && !plantilla
}

/// Decide archivo por archivo, recordando lo que ya sabe de cada carpeta: una compilación trae
/// miles de archivos bajo la misma raíz.
struct Filtro<'a> {
    dir: &'a Path,
    carpetas: HashMap<PathBuf, bool>,
}

impl<'a> Filtro<'a> {
    fn new(dir: &'a Path) -> Self {
        Self { dir, carpetas: HashMap::new() }
    }

    /// Regenerable y ajena al repo: si HEAD ya la trae, alguien la quiso en git.
    fn carpeta_regenerable(&mut self, carpeta: &Path) -> bool {
        if let Some(sabido) = self.carpetas.get(carpeta) {
            return *sabido;
        }
        let en_head = || worktrees::salida(self.dir, &["cat-file", "-e", &format!("HEAD:{}", con_barras(carpeta))]).is_ok();
        let vale = es_regenerable(&self.dir.join(carpeta)) && !en_head();
        self.carpetas.insert(carpeta.to_path_buf(), vale);
        vale
    }

    /// Por qué no debe entrar este archivo nuevo; None si entra.
    fn revisar(&mut self, ruta: &Path) -> Option<Omitido> {
        let completa = self.dir.join(ruta);
        let meta = std::fs::symlink_metadata(&completa).ok()?;
        let mut padres: Vec<&Path> = ruta.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()).collect();
        padres.reverse();
        if let Some(raiz) = padres.into_iter().find(|padre| self.carpeta_regenerable(padre)) {
            return Some(Omitido { path: raiz.to_path_buf(), motivo: Motivo::Regenerable });
        }
        let nombre = ruta.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let enlace = meta.file_type().is_symlink();
        let motivo = if nombre == ".DS_Store" || nombre.ends_with(".pyc") || (enlace && REGENERABLES.contains(&nombre)) {
            Motivo::Regenerable
        } else if meta.is_dir() {
            // Un repo anidado: git lo anota como tal, no entra su contenido.
            return None;
        } else if es_env(nombre) {
            Motivo::Secreto { copia: enlace || self.igual_en_el_principal(ruta) }
        } else if meta.len() > ENORME && !self.va_por_lfs(ruta) {
            Motivo::Enorme(meta.len())
        } else {
            return None;
        };
        Some(Omitido { path: ruta.to_path_buf(), motivo })
    }

    fn igual_en_el_principal(&self, ruta: &Path) -> bool {
        let Ok(principal) = worktrees::repo_root(self.dir) else {
            return false;
        };
        let otra = principal.join(ruta);
        let propia = self.dir.join(ruta);
        // Si este ya es el checkout principal, no hay otra copia.
        if worktrees::canonical(&otra).ok() == worktrees::canonical(&propia).ok() {
            return false;
        }
        matches!((std::fs::read(otra), std::fs::read(propia)), (Ok(una), Ok(dos)) if una == dos)
    }

    /// Con Git LFS solo entra un puntero: el peso no es problema.
    fn va_por_lfs(&self, ruta: &Path) -> bool {
        worktrees::salida(self.dir, &["check-attr", "filter", "--", &con_barras(ruta)])
            .is_ok_and(|raw| String::from_utf8_lossy(&raw).trim().ends_with(": lfs"))
    }
}

/// Corre git con estas rutas, literales y por tandas: Windows no acepta más de 32 mil letras por
/// línea de comandos.
fn por_tandas(dir: &Path, args: &[&str], rutas: &[PathBuf]) -> Result<()> {
    const TOPE: usize = 20_000;
    let mut inicio = 0;
    while inicio < rutas.len() {
        let mut fin = inicio;
        let mut largo = 0;
        while fin < rutas.len() && (fin == inicio || largo + rutas[fin].as_os_str().len() < TOPE) {
            largo += rutas[fin].as_os_str().len() + 3;
            fin += 1;
        }
        let mut cmd = worktrees::git(dir);
        cmd.env("GIT_LITERAL_PATHSPECS", "1").args(args).arg("--").args(&rutas[inicio..fin]);
        worktrees::salida_cmd(&mut cmd)?;
        inicio = fin;
    }
    Ok(())
}

/// Deja en el índice todo lo del worktree menos lo frenado, y dice qué quedó fuera.
fn preparar(path: &Path) -> Result<Vec<Omitido>> {
    // A mitad de una fusión, lo agregado al índice viene de la otra rama: sacarlo la borraría.
    let fusionando = worktrees::merge_in_progress(path);
    let mut filtro = Filtro::new(path);
    let mut vistos = HashSet::new();
    let (mut fuera, mut sacar, mut agregar) = (Vec::new(), Vec::new(), Vec::new());
    for entrada in worktrees::entradas(path)? {
        let candidata = entrada.sin_seguimiento() || (entrada.agregada() && !fusionando);
        if let Some(omitido) = candidata.then(|| filtro.revisar(&entrada.path)).flatten() {
            if entrada.agregada() {
                sacar.push(entrada.path);
            }
            if vistos.insert(omitido.path.clone()) {
                fuera.push(omitido);
            }
        } else if entrada.en_carpeta() {
            agregar.push(entrada.path);
        }
    }
    if fuera.is_empty() {
        worktrees::salida(path, &["add", "-A"])?;
        return Ok(fuera);
    }
    // Solo del índice (--cached): en el disco no se toca nada.
    por_tandas(path, &["rm", "--cached", "-q", "-f"], &sacar)?;
    por_tandas(path, &["add", "-A"], &agregar)?;
    Ok(fuera)
}

/// Commitea lo del worktree como commit_all, pero sin lo regenerable, los .env ni lo enorme.
pub fn commit_safe(path: &Path, message: &str) -> Result<Guardado> {
    // Un proceso del hijo puede borrar un archivo justo entre el listado y el add: se relista una vez.
    let fuera = preparar(path).or_else(|_| preparar(path))?;
    if worktrees::salida(path, &["diff", "--cached", "--name-only"])?.is_empty() {
        return Ok(Guardado { hash: None, fuera });
    }
    Ok(Guardado { hash: Some(worktrees::commit_index(path, message)?), fuera })
}

/// Lo sin commitear de un worktree, separado en lo que es trabajo y lo que se puede botar.
pub struct Pendientes {
    pub trabajo: Vec<PathBuf>,
    desechable: Vec<PathBuf>,
}

pub fn pendientes(path: &Path) -> Result<Pendientes> {
    let mut filtro = Filtro::new(path);
    let mut vistos = HashSet::new();
    let mut salida = Pendientes { trabajo: Vec::new(), desechable: Vec::new() };
    for entrada in worktrees::entradas(path)? {
        let omitido = entrada.sin_seguimiento().then(|| filtro.revisar(&entrada.path)).flatten();
        match omitido.filter(|omitido| omitido.motivo.desechable()) {
            Some(omitido) => {
                if vistos.insert(omitido.path.clone()) {
                    salida.desechable.push(omitido.path);
                }
            }
            None => salida.trabajo.push(entrada.path),
        }
    }
    Ok(salida)
}

/// Los archivos nuevos de un worktree: los que entrarían en el commit automático y los frenados.
pub fn nuevos(path: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut filtro = Filtro::new(path);
    let entradas = worktrees::entradas(path)?;
    Ok(entradas
        .into_iter()
        .filter(|entrada| entrada.sin_seguimiento() || entrada.agregada())
        .map(|entrada| entrada.path)
        .partition(|ruta| filtro.revisar(ruta).is_none()))
}

/// Borra lo desechable sin seguimiento, para que git acepte quitar el worktree sin --force. Si
/// hay trabajo sin commitear no borra nada: el worktree se va a conservar.
pub fn purgar(path: &Path) {
    let Ok(pendientes) = pendientes(path) else {
        return;
    };
    if !pendientes.trabajo.is_empty() {
        return;
    }
    for ruta in pendientes.desechable {
        let completa = path.join(ruta);
        let Ok(meta) = std::fs::symlink_metadata(&completa) else {
            continue;
        };
        // Un enlace se quita él, nunca lo que enlaza (en Windows, el de carpeta va con remove_dir).
        let borrado = if meta.is_dir() {
            std::fs::remove_dir_all(&completa)
        } else {
            std::fs::remove_file(&completa).or_else(|_| std::fs::remove_dir(&completa))
        };
        if let Err(error) = borrado {
            tracing::warn!("atic code: no pude borrar «{}» antes de quitar su worktree: {error}", completa.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Un repo temporal con un commit y un worktree suyo; None sin git. Se borra al soltarlo.
    struct Caso {
        base: PathBuf,
        repo: PathBuf,
        wt: PathBuf,
    }

    impl Drop for Caso {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn gg(dir: &Path, args: &[&str]) -> String {
        String::from_utf8(worktrees::salida(dir, args).unwrap_or_else(|e| panic!("git {args:?}: {e}"))).unwrap()
    }

    fn poner(dir: &Path, ruta: &str, texto: &str) {
        let destino = dir.join(ruta);
        std::fs::create_dir_all(destino.parent().unwrap()).unwrap();
        std::fs::write(destino, texto).unwrap();
    }

    fn caso() -> Option<Caso> {
        static N: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!("atic-freno-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&base);
        let (repo, wt) = (base.join("repo"), base.join("wt"));
        std::fs::create_dir_all(&repo).ok()?;
        if worktrees::salida(&repo, &["init"]).is_err() {
            eprintln!("salta: git no está instalado");
            return None;
        }
        gg(&repo, &["config", "user.name", "Test"]);
        gg(&repo, &["config", "user.email", "test@localhost"]);
        poner(&repo, "base.txt", "base\n");
        gg(&repo, &["add", "-A"]);
        gg(&repo, &["commit", "-m", "base"]);
        gg(&repo, &["worktree", "add", "-b", "hijo", wt.to_str().unwrap()]);
        Some(Caso { base, repo, wt })
    }

    fn commiteados(wt: &Path) -> Vec<String> {
        gg(wt, &["show", "--name-only", "--format=", "HEAD"]).lines().map(str::to_string).collect()
    }

    fn fuera(guardado: &Guardado) -> Vec<String> {
        guardado.fuera.iter().map(|o| con_barras(&o.path)).collect()
    }

    const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# cargo\n";

    #[test]
    fn una_compilacion_con_otro_nombre_no_entra_al_commit() {
        let Some(c) = caso() else { return };
        // Como pasó de verdad: un --target-dir dentro del repo, que el .gitignore no conocía.
        poner(&c.wt, "target-subq-fixes/CACHEDIR.TAG", TAG);
        for n in 0..300 {
            poner(&c.wt, &format!("target-subq-fixes/debug/deps/pieza-{n}.o"), "x");
        }
        poner(&c.wt, "src/nuevo ñandú.rs", "fn a() {}\n");
        poner(&c.wt, "base.txt", "cambiado\n");
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert!(guardado.hash.is_some());
        assert_eq!(fuera(&guardado), ["target-subq-fixes"], "la carpeta sale una sola vez");
        let entraron = gg(&c.wt, &["-c", "core.quotepath=off", "show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(entraron.lines().collect::<Vec<_>>(), ["base.txt", "src/nuevo ñandú.rs"]);
        assert!(c.wt.join("target-subq-fixes/debug/deps/pieza-0.o").is_file(), "en el disco sigue");
        // No es trabajo pendiente, y no impide quitar el worktree sin --force.
        assert!(!worktrees::status(&c.wt, "HEAD").unwrap().dirty);
        worktrees::remove_worktree(&c.repo, &c.wt, false).unwrap();
        assert!(!c.wt.exists());
    }

    #[test]
    fn lo_que_el_hijo_ya_agrego_al_indice_tambien_se_frena() {
        let Some(c) = caso() else { return };
        poner(&c.wt, "node_modules/a/index.js", "a");
        // Windows no deja usar «*» en un nombre.
        let raro = if cfg!(windows) { "[raro].txt" } else { "[raro]*.txt" };
        poner(&c.wt, raro, "literal");
        poner(&c.wt, "se-va.txt", "x");
        gg(&c.wt, &["add", "-A"]);
        // Agregado y borrado después: no debe romper el add.
        std::fs::remove_file(c.wt.join("se-va.txt")).unwrap();
        std::fs::remove_file(c.wt.join("base.txt")).unwrap();
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert_eq!(fuera(&guardado), ["node_modules"]);
        assert_eq!(commiteados(&c.wt), [raro, "base.txt"]);
        assert!(c.wt.join("node_modules/a/index.js").is_file());
    }

    #[test]
    fn un_env_propio_no_entra_y_conserva_la_carpeta() {
        let Some(c) = caso() else { return };
        poner(&c.wt, "app/.env", "CLAVE=1\n");
        poner(&c.wt, ".env.example", "CLAVE=\n");
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert_eq!(guardado.fuera, [Omitido { path: "app/.env".into(), motivo: Motivo::Secreto { copia: false } }]);
        assert_eq!(commiteados(&c.wt), [".env.example"]);
        // Es lo único que hay de ese archivo: cuenta como pendiente y nada lo borra.
        assert_eq!(worktrees::status(&c.wt, "HEAD").unwrap().uncommitted, [PathBuf::from("app/.env")]);
        poner(&c.wt, "__pycache__/a.pyc", "x");
        assert!(worktrees::remove_worktree(&c.repo, &c.wt, false).is_err());
        assert!(c.wt.join("app/.env").is_file() && c.wt.join("__pycache__/a.pyc").is_file());
    }

    #[test]
    fn un_env_igual_al_del_principal_no_retiene_la_carpeta() {
        let Some(c) = caso() else { return };
        poner(&c.repo, ".env", "CLAVE=1\n");
        poner(&c.wt, ".env", "CLAVE=1\n");
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert_eq!((guardado.hash, guardado.fuera.len()), (None, 1));
        worktrees::remove_worktree(&c.repo, &c.wt, false).unwrap();
        assert!(c.repo.join(".env").is_file());
    }

    #[test]
    fn un_archivo_enorme_no_entra() {
        let Some(c) = caso() else { return };
        std::fs::File::create(c.wt.join("modelo.bin")).unwrap().set_len(ENORME + 1).unwrap();
        std::fs::File::create(c.wt.join("justo.bin")).unwrap().set_len(1024).unwrap();
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert_eq!(guardado.fuera, [Omitido { path: "modelo.bin".into(), motivo: Motivo::Enorme(ENORME + 1) }]);
        assert_eq!(commiteados(&c.wt), ["justo.bin"]);
        assert!(worktrees::status(&c.wt, "HEAD").unwrap().dirty);
    }

    #[test]
    fn lo_que_git_ya_sigue_se_commitea_siempre() {
        let Some(c) = caso() else { return };
        // Un repo que sí versiona sus dependencias y su .env.
        poner(&c.wt, "node_modules/a/index.js", "a");
        poner(&c.wt, ".env", "A=1\n");
        gg(&c.wt, &["add", "-A"]);
        gg(&c.wt, &["commit", "-m", "versionados"]);
        poner(&c.wt, "node_modules/a/index.js", "b");
        poner(&c.wt, "node_modules/b/index.js", "nuevo");
        poner(&c.wt, ".env", "A=2\n");
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert!(guardado.fuera.is_empty(), "{:?}", guardado.fuera);
        assert_eq!(commiteados(&c.wt), [".env", "node_modules/a/index.js", "node_modules/b/index.js"]);
    }

    #[test]
    fn una_fusion_a_medias_no_pierde_lo_de_la_otra_rama() {
        let Some(c) = caso() else { return };
        poner(&c.repo, ".env", "DE=otra\n");
        gg(&c.repo, &["add", "-A"]);
        gg(&c.repo, &["commit", "-m", "la otra trae .env"]);
        let otra = gg(&c.repo, &["rev-parse", "HEAD"]);
        poner(&c.wt, "propio.txt", "x");
        gg(&c.wt, &["add", "-A"]);
        gg(&c.wt, &["commit", "-m", "propio"]);
        gg(&c.wt, &["merge", "--no-ff", "--no-commit", otra.trim()]);
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert!(guardado.fuera.is_empty());
        assert_eq!(gg(&c.wt, &["ls-files", ".env"]).trim(), ".env");
    }

    #[test]
    fn un_target_de_codigo_no_se_confunde_con_una_compilacion() {
        let Some(c) = caso() else { return };
        poner(&c.wt, "target/mod.rs", "fn a() {}\n");
        poner(&c.wt, "app/Cargo.toml", "[package]\n");
        poner(&c.wt, "app/target/release/app", "bin");
        poner(&c.wt, "notas/CACHEDIR.TAG", "no es la firma, solo se llama igual y es larga de sobra\n");
        let guardado = commit_safe(&c.wt, "hijo").unwrap();
        assert_eq!(fuera(&guardado), ["app/target"]);
        assert_eq!(commiteados(&c.wt), ["app/Cargo.toml", "notas/CACHEDIR.TAG", "target/mod.rs"]);
    }

    #[cfg(unix)]
    #[test]
    fn un_enlace_se_quita_sin_tocar_lo_enlazado() {
        let Some(c) = caso() else { return };
        poner(&c.repo, "node_modules/a.js", "a");
        std::os::unix::fs::symlink(c.repo.join("node_modules"), c.wt.join("node_modules")).unwrap();
        assert_eq!(fuera(&commit_safe(&c.wt, "hijo").unwrap()), ["node_modules"]);
        worktrees::remove_worktree(&c.repo, &c.wt, false).unwrap();
        assert!(c.repo.join("node_modules/a.js").is_file());
    }

    #[test]
    fn cuales_env_se_frenan() {
        for si in [".env", ".env.local", ".env.production"] {
            assert!(es_env(si), "{si}");
        }
        for no in [".env.example", ".env.local.example", ".env.sample", ".envrc", "env", "a.env"] {
            assert!(!es_env(no), "{no}");
        }
    }
}
