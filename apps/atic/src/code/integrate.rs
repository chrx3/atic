//! La fusión de las ramas de los subagentes en una rama de integración (fase 3).
//!
//! Decisión y git, sin GPUI: `delegate.rs` reúne los worktrees terminados del
//! padre que pide y aquí se ordenan (orden de término), se fusionan con
//! `worktrees::merge_all` y se lleva el estado por hijo (`aislado`, `sucio`,
//! `fusionado`, `en conflicto`, `descartado`). La rama de integración y su
//! worktree viven bajo la carpeta administrada de Atic, nunca en el checkout
//! del usuario, que no se toca.
//!
//! El registro de cada integración (orden de término, qué se fusionó, qué
//! chocó, qué se descartó, si hay una fusión en curso) vive en memoria en este
//! módulo y además se guarda en `integration-registry.json` en los datos de
//! Atic: tras reiniciar la pill vuelven los conflictos y los descartes (lo
//! fusionado también se reconstruye mirando git). `en_curso` y `resolutor` no
//! se guardan: una fusión en curso se perdió con el proceso.
//!
//! Sirve para cualquier proyecto git y cualquier lenguaje: solo se corre `git`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use super::child_worktree::ChildWorktree;
use super::worktrees;

/// Cómo va el worktree de un hijo respecto de la integración.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Estado {
    /// Trabaja en su worktree, sin fusionar y limpio.
    Aislado,
    /// Terminó con cambios sin commitear (no entran en la fusión).
    Sucio,
    /// Su rama ya entró en la integración.
    Fusionado,
    /// Su última fusión chocó: se abortó y su rama quedó intacta.
    EnConflicto,
    /// Se sacó de la integración pendiente con `atic_discard`.
    Descartado,
    /// Va compartido en la carpeta del padre: no tiene worktree.
    Compartido,
    /// Git no respondió al mirarlo.
    Ilegible,
}

impl Estado {
    /// Como viaja en `/v1/worktrees`.
    pub fn nombre(self) -> &'static str {
        match self {
            Estado::Aislado => "aislado",
            Estado::Sucio => "sucio",
            Estado::Fusionado => "fusionado",
            Estado::EnConflicto => "en conflicto",
            Estado::Descartado => "descartado",
            Estado::Compartido => "compartido",
            Estado::Ilegible => "ilegible",
        }
    }
}

/// El estado con su precedencia: descartado > en conflicto > fusionado >
/// sucio > aislado.
pub fn estado_de(sucio: bool, fusionado: bool, en_conflicto: bool, descartado: bool) -> Estado {
    if descartado {
        Estado::Descartado
    } else if en_conflicto {
        Estado::EnConflicto
    } else if fusionado {
        Estado::Fusionado
    } else if sucio {
        Estado::Sucio
    } else {
        Estado::Aislado
    }
}

/// La rama de integración del padre: `atic/integration/<padre>`.
pub fn rama_integracion(padre: &str) -> String {
    format!("atic/integration/{}", worktrees::slug(padre))
}

/// Ocho hex de un texto, para distinguir carpetas sin alargarlas (igual que
/// en `child_worktree`, para que la integración viva junto a sus hijos).
fn hash_corto(texto: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut suma = std::collections::hash_map::DefaultHasher::new();
    texto.hash(&mut suma);
    format!("{:08x}", suma.finish() & 0xffff_ffff)
}

/// Dónde vive el worktree de integración del padre:
/// `<datos>/worktrees/<repo>-<hash>/integration-<padre>/`. `None` si no se
/// encuentra la carpeta de datos de Atic.
pub fn dir_integracion(repo: &Path, padre: &str) -> Option<PathBuf> {
    let managed = super::child_worktree::managed_root()?;
    let nombre = repo
        .file_name()
        .map(|nombre| nombre.to_string_lossy().into_owned())
        .filter(|nombre| !nombre.is_empty())
        .unwrap_or_else(|| "repo".to_string());
    Some(
        managed
            .join(format!("{}-{}", worktrees::slug(&nombre), hash_corto(&repo.to_string_lossy())))
            .join(format!("integration-{}", worktrees::slug(padre))),
    )
}

/// Un conflicto guardado de la última fusión: la sesión, su rama y los
/// archivos que chocan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflicto {
    pub session: String,
    pub branch: String,
    #[serde(default)]
    pub files: Vec<String>,
}

/// Lo que se recuerda de la integración de un padre (en memoria).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Registro {
    pub rama: String,
    pub ruta: PathBuf,
    pub repo: PathBuf,
    pub base: String,
    /// En qué orden terminaron sus hijos (los repetidos van al final).
    pub orden: Vec<String>,
    /// Sesiones cuya rama ya entró en la integración.
    pub fusionados: Vec<String>,
    /// Conflictos de la última fusión, por resolver o descartar.
    pub conflictos: Vec<Conflicto>,
    /// Sesiones sacadas de la integración pendiente.
    pub descartados: Vec<String>,
    /// Hay una fusión corriendo en segundo plano.
    #[serde(skip)]
    pub en_curso: bool,
    /// El agente que resuelve los conflictos de la última fusión, mientras trabaja.
    #[serde(skip)]
    pub resolutor: Option<String>,
    /// Cuándo se tocó por última vez, en milisegundos desde 1970: para
    /// quedarse en disco solo con los padres más recientes.
    pub updated_ms: u64,
}

static REGISTRO: LazyLock<Mutex<HashMap<String, Registro>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// El archivo del registro en disco.
const ARCHIVO: &str = "integration-registry.json";

/// En disco caben como mucho estos padres: los más viejos se olvidan.
const MAX_PADRES: usize = 50;

/// Dónde se guarda el registro: `integration-registry.json` en los datos de
/// Atic. `None` si no se encuentra esa carpeta.
fn ruta_registro() -> Option<PathBuf> {
    crate::paths::atic_data_dir().map(|datos| datos.join(ARCHIVO))
}

/// Milisegundos desde 1970, para ordenar qué entrada es más reciente.
fn ahora_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|duracion| duracion.as_millis() as u64).unwrap_or(0)
}

/// Lee el registro de `ruta`: ausente, vacío o corrupto es registro vacío.
/// Lo corrupto se renombra a `.bad` para no perderlo; las entradas cuyo `repo`
/// ya no existe en disco se descartan. La `ruta` de integración que ya no
/// exista se deja en la entrada: quien la usa la trata como ausente.
fn cargar(ruta: &Path) -> HashMap<String, Registro> {
    let texto = match std::fs::read_to_string(ruta) {
        Ok(texto) => texto,
        Err(_) => return HashMap::new(),
    };
    if texto.trim().is_empty() {
        return HashMap::new();
    }
    match serde_json::from_str::<HashMap<String, Registro>>(&texto) {
        Ok(mut todo) => {
            todo.retain(|_, entrada| entrada.repo.as_os_str().is_empty() || entrada.repo.is_dir());
            todo
        }
        Err(_) => {
            let mala = PathBuf::from(format!("{}.bad", ruta.display()));
            let _ = std::fs::rename(ruta, &mala);
            HashMap::new()
        }
    }
}

/// Guarda el registro en `ruta`, de forma atómica: solo los `MAX_PADRES` más
/// recientes. Un fallo se avisa y no rompe nada.
fn guardar(ruta: &Path, todo: &HashMap<String, Registro>) {
    let mut entradas: Vec<(&String, &Registro)> = todo.iter().collect();
    entradas.sort_by(|a, b| b.1.updated_ms.cmp(&a.1.updated_ms).then_with(|| a.0.cmp(b.0)));
    entradas.truncate(MAX_PADRES);
    let recorte: std::collections::BTreeMap<&String, &Registro> = entradas.into_iter().collect();
    let texto = serde_json::to_string(&recorte).unwrap_or_default();
    if let Err(error) = atic_core::write_atomic_str(ruta, &texto) {
        tracing::warn!(%error, "atic code: no se guardó el registro de integración");
    }
}

/// La primera vez que se usa el registro, trae lo guardado en disco (si lo
/// hay): conflictos y descartes sobreviven al reinicio.
fn asegurar_cargado() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let Some(ruta) = ruta_registro() else { return };
        let traido = cargar(&ruta);
        if traido.is_empty() {
            return;
        }
        let mut todo = REGISTRO.lock().unwrap_or_else(|envenenado| envenenado.into_inner());
        for (padre, entrada) in traido {
            todo.entry(padre).or_insert(entrada);
        }
    });
}

fn registro() -> std::sync::MutexGuard<'static, HashMap<String, Registro>> {
    asegurar_cargado();
    REGISTRO.lock().unwrap_or_else(|envenenado| envenenado.into_inner())
}

/// Guarda una foto del registro en disco, fuera del candado: quien llama ya
/// clonó lo que cambió. Un fallo se avisa y no rompe nada.
fn persistir(foto: HashMap<String, Registro>) {
    let Some(ruta) = ruta_registro() else { return };
    guardar(&ruta, &foto);
}

/// Apunta el término de un hijo, para fusionar en orden de término.
pub fn note_finished(padre: &str, hijo: &str) {
    let foto = {
        let mut todo = registro();
        let entrada = todo.entry(padre.to_string()).or_default();
        entrada.orden.retain(|conocido| conocido != hijo);
        entrada.orden.push(hijo.to_string());
        entrada.updated_ms = ahora_ms();
        todo.clone()
    };
    persistir(foto);
}

/// En qué orden terminaron los hijos conocidos del padre.
pub fn finish_order(padre: &str) -> Vec<String> {
    registro().get(padre).map(|entrada| entrada.orden.clone()).unwrap_or_default()
}

/// Marca la fusión en curso; `false` si ya había una (quien pide espera su aviso).
pub fn try_start(padre: &str) -> bool {
    let mut todo = registro();
    let entrada = todo.entry(padre.to_string()).or_default();
    if entrada.en_curso {
        return false;
    }
    entrada.en_curso = true;
    true
}

/// Cierra la fusión en curso, haya ido bien o mal.
pub fn end_run(padre: &str) {
    if let Some(entrada) = registro().get_mut(padre) {
        entrada.en_curso = false;
    }
}

/// Guarda dónde quedó la integración y qué entró en ella. Lo fusionado sale de
/// descartados y de conflictos; lo que chocó reemplaza su conflicto anterior.
/// Además cierra la fusión en curso.
pub fn remember_run(
    padre: &str,
    rama: &str,
    ruta: &Path,
    repo: &Path,
    base: &str,
    fusionados: &[String],
    conflictos: Vec<Conflicto>,
) {
    let foto = {
        let mut todo = registro();
        let entrada = todo.entry(padre.to_string()).or_default();
        entrada.rama = rama.to_string();
        entrada.ruta = ruta.to_path_buf();
        entrada.repo = repo.to_path_buf();
        entrada.base = base.to_string();
        for sesion in fusionados {
            if !entrada.fusionados.contains(sesion) {
                entrada.fusionados.push(sesion.clone());
            }
            entrada.descartados.retain(|descartado| descartado != sesion);
            entrada.conflictos.retain(|conflicto| conflicto.session != *sesion);
        }
        for conflicto in conflictos {
            entrada.conflictos.retain(|anterior| anterior.session != conflicto.session);
            entrada.conflictos.push(conflicto);
        }
        entrada.en_curso = false;
        entrada.updated_ms = ahora_ms();
        todo.clone()
    };
    persistir(foto);
}

/// Saca sesiones de la integración pendiente (y de sus conflictos: lo
/// descartado no se fusiona). Idempotente.
pub fn mark_discarded(padre: &str, sesiones: &[String]) {
    let foto = {
        let mut todo = registro();
        let entrada = todo.entry(padre.to_string()).or_default();
        for sesion in sesiones {
            if !entrada.descartados.contains(sesion) {
                entrada.descartados.push(sesion.clone());
            }
            entrada.conflictos.retain(|conflicto| conflicto.session != *sesion);
        }
        entrada.updated_ms = ahora_ms();
        todo.clone()
    };
    persistir(foto);
}

/// ¿Está la sesión descartada de la integración del padre?
pub fn is_discarded(padre: &str, sesion: &str) -> bool {
    registro().get(padre).is_some_and(|entrada| entrada.descartados.iter().any(|descartado| descartado == sesion))
}

/// El conflicto guardado de la sesión, si chocó en la última fusión.
pub fn conflicto_de(padre: &str, sesion: &str) -> Option<Conflicto> {
    registro().get(padre)?.conflictos.iter().find(|conflicto| conflicto.session == sesion).cloned()
}

/// Apunta quién resuelve los conflictos de la integración del padre.
pub fn set_resolver(padre: &str, sesion: &str) {
    let foto = {
        let mut todo = registro();
        let entrada = todo.entry(padre.to_string()).or_default();
        entrada.resolutor = Some(sesion.to_string());
        entrada.updated_ms = ahora_ms();
        todo.clone()
    };
    persistir(foto);
}

/// ¿Es `sesion` quien resuelve los conflictos de ese padre? Sin git.
pub fn es_resolutor(padre: &str, sesion: &str) -> bool {
    registro().get(padre).is_some_and(|entrada| entrada.resolutor.as_deref() == Some(sesion))
}

/// Las sesiones en conflicto cuya rama ya quedó dentro de la integración, si `sesion` es el
/// resolutor de ese padre. Mira git por cada una: córrelo fuera del hilo de la interfaz.
pub fn resueltos_por(padre: &str, sesion: &str) -> Vec<String> {
    let (repo, rama, conflictos) = {
        let todo = registro();
        let Some(entrada) = todo.get(padre) else {
            return Vec::new();
        };
        if entrada.resolutor.as_deref() != Some(sesion) {
            return Vec::new();
        }
        (entrada.repo.clone(), entrada.rama.clone(), entrada.conflictos.clone())
    };
    conflictos
        .into_iter()
        .filter(|conflicto| worktrees::is_ancestor(&repo, &conflicto.branch, &rama).unwrap_or(false))
        .map(|conflicto| conflicto.session)
        .collect()
}

/// Da por terminado al resolutor `sesion` y pasa a fusionados lo que resolvió. Sin git; si
/// entre medio otra fusión encargó un resolutor nuevo, no toca nada.
pub fn cerrar_resolutor(padre: &str, sesion: &str, resueltas: &[String]) {
    let foto = {
        let mut todo = registro();
        let Some(entrada) = todo.get_mut(padre).filter(|entrada| entrada.resolutor.as_deref() == Some(sesion)) else {
            return;
        };
        entrada.resolutor = None;
        for resuelta in resueltas {
            entrada.conflictos.retain(|c| c.session != *resuelta);
            if !entrada.fusionados.contains(resuelta) {
                entrada.fusionados.push(resuelta.clone());
            }
        }
        entrada.updated_ms = ahora_ms();
        todo.clone()
    };
    persistir(foto);
}

/// Los dos pasos seguidos, como los prueba el test.
#[cfg(test)]
pub fn resolver_finished(padre: &str, sesion: &str) -> Vec<String> {
    let resueltas = resueltos_por(padre, sesion);
    cerrar_resolutor(padre, sesion, &resueltas);
    resueltas
}

/// Una foto del registro para `/v1/integration`; `None` si ese padre nunca fusionó.
pub fn foto(padre: &str) -> Option<Registro> {
    registro().get(padre).cloned()
}

/// Una rama a fusionar: la sesión y su rama.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RamaHijo {
    pub session: String,
    pub branch: String,
}

/// Lo necesario para fusionar (todo propio: corre en segundo plano).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mezcla {
    pub repo: PathBuf,
    pub base: String,
    pub rama: String,
    pub ruta: PathBuf,
    pub ramas: Vec<RamaHijo>,
}

/// Fusiona en orden con `worktrees::merge_all` (secuencial, `--no-ff`): crea
/// el worktree de integración si no existe, fusiona una por una y la que choca
/// la aborta y la sigue con las demás. Bloqueante: córrelo fuera del hilo de
/// la interfaz.
pub fn mezclar(trabajo: &Mezcla) -> worktrees::Result<worktrees::MergeReport> {
    let ramas: Vec<String> = trabajo.ramas.iter().map(|rama| rama.branch.clone()).collect();
    // Que un cierre o un descarte no borre una rama a media fusión.
    let lock = super::child_worktree::repo_lock(&trabajo.repo);
    let _guard = lock.lock().unwrap_or_else(|envenenado| envenenado.into_inner());
    let ruta = super::worktree_siblings::integration_dir(&trabajo.repo, &trabajo.ruta, &trabajo.rama, &ramas)
        .map_err(worktrees::GitError::Fallo)?;
    let mut report = worktrees::merge_all(&trabajo.repo, &trabajo.base, &trabajo.rama, &ruta, &ramas)?;
    // Tras fusionar: una rama puede haber cambiado el commit que pide de un vecino.
    report.notes = super::worktree_siblings::link(&trabajo.repo, &report.integration_path).warnings;
    Ok(report)
}

/// Lo que el hijo tiene sin fusionar, para decidir un descarte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinFusionar {
    /// Cambios sin commitear en su worktree.
    pub sucio: bool,
    /// Commits por encima de su base.
    pub por_delante: usize,
    /// Su rama ya entró en la integración.
    pub fusionado: bool,
}

/// ¿Tiene el hijo trabajo sin fusionar? Lo sucio y los commits por encima de
/// su base que todavía no entraron en la integración.
pub fn sin_fusionar(repo: &Path, trabajo: &ChildWorktree, integracion: Option<&str>) -> Result<SinFusionar, String> {
    let estado = worktrees::status(&trabajo.path, &trabajo.base_commit)
        .map_err(|error| format!("no pude leer su worktree «{}»: {error}", trabajo.path.display()))?;
    let fusionado = match integracion {
        Some(rama) if worktrees::branch_exists(repo, rama).unwrap_or(false) => {
            worktrees::is_ancestor(repo, &trabajo.branch, rama).unwrap_or(false)
        }
        _ => false,
    };
    Ok(SinFusionar { sucio: estado.dirty, por_delante: estado.ahead, fusionado })
}

/// Si se puede descartar ya o falta confirmación explícita (`force`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Descarte {
    /// Se puede: no hay trabajo sin fusionar, o ya vino `force`.
    Ya,
    /// Hay trabajo sin fusionar y no vino `force`: el motivo, en español.
    FaltaConfirmacion(String),
}

/// Conservador: con cambios sin commitear o commits sin fusionar, solo con
/// `force`. Lo ya fusionado no frena nada.
pub fn puede_descartar(sucio: bool, por_delante: usize, fusionado: bool, fuerza: bool) -> Descarte {
    if !(sucio || (por_delante > 0 && !fusionado)) || fuerza {
        return Descarte::Ya;
    }
    let mut partes = Vec::new();
    if sucio {
        partes.push("cambios sin commitear".to_string());
    }
    if por_delante > 0 && !fusionado {
        partes.push(if por_delante == 1 { "1 commit sin fusionar".to_string() } else { format!("{por_delante} commits sin fusionar") });
    }
    Descarte::FaltaConfirmacion(partes.join(" y "))
}

/// El encargo del agente que resuelve los choques. Atic abortó cada fusión que
/// chocó, así que en la carpeta no quedan marcadores: las tiene que correr él.
pub fn encargo_resolvedor(ruta: &Path, rama: &str, conflictos: &[Conflicto]) -> String {
    let fusiones: Vec<String> = conflictos.iter().map(|conflicto| format!("`git merge --no-ff --no-edit {}`", conflicto.branch)).collect();
    let mut archivos: Vec<&str> = conflictos.iter().flat_map(|conflicto| conflicto.files.iter().map(String::as_str)).collect();
    archivos.sort_unstable();
    archivos.dedup();
    let archivos = if archivos.is_empty() { "archivos sin listar".to_string() } else { archivos.join(", ") };
    format!(
        "Resuelve los conflictos de la integración en «{}» (rama {rama}). Atic intentó fusionar y abortó lo que chocó: la carpeta está limpia y todavía no hay marcadores. Ya trabajas en esa carpeta y en esa rama: corre tú, una por una y en este orden, {}. Se esperan choques en: {archivos}. En cada fusión resuelve los marcadores (<<<<<<<, ======= y >>>>>>>) quedándote con lo correcto de ambos lados y commitéala antes de pasar a la siguiente. Si encuentras una fusión a medias de antes, termínala primero. No hagas push, no cambies de rama ni modifiques otras ramas. Tu última respuesta lista qué archivos resolviste y qué decidiste en cada uno.",
        ruta.display(),
        fusiones.join(", después "),
    )
}

/// El informe que despierta al padre tras fusionar, en español con tuteo: qué
/// entró, qué chocó (con sus archivos y si hay resolvedor) y qué se omitió.
/// El checkout del padre no se toca nunca: el conjunto queda en `ruta`.
pub fn aviso_fusion(
    rama: &str,
    ruta: &Path,
    fusionadas: &[String],
    conflictos: &[Conflicto],
    omitidas: &[(String, String)],
    resolvedor: Option<&str>,
) -> String {
    let mut lineas = Vec::new();
    if fusionadas.is_empty() {
        lineas.push(format!("No fusioné ninguna rama en `{rama}`: tu checkout no se tocó."));
    } else {
        let cuantas = if fusionadas.len() == 1 { "1 rama".to_string() } else { format!("{} ramas", fusionadas.len()) };
        lineas.push(format!(
            "Fusioné {cuantas} ({}) en `{rama}`: el conjunto quedó en «{}» y tu checkout no se tocó.",
            fusionadas.join(", "),
            ruta.display()
        ));
    }
    for conflicto in conflictos {
        let quien = if conflicto.session.is_empty() { conflicto.branch.clone() } else { conflicto.session.clone() };
        let archivos = if conflicto.files.is_empty() { "archivos sin listar".to_string() } else { conflicto.files.join(", ") };
        lineas.push(format!("Conflicto en {quien} ({archivos}): aborté esa fusión y su rama quedó intacta."));
    }
    if let Some(resolvedor) = resolvedor {
        lineas.push(format!("{resolvedor} está resolviéndolo en el worktree de integración."));
    } else if !conflictos.is_empty() {
        lineas.push(format!(
            "Para resolverlos, en «{}» corre `git merge --no-ff` de cada rama que chocó y resuelve ahí, o descarta con atic_discard.",
            ruta.display()
        ));
    }
    for (rama, motivo) in omitidas {
        let motivo = match motivo.as_str() {
            "already_merged" => "ya estaba fusionada",
            "no_existe" => "su rama ya no existe",
            "sin_cambios" => "sin commits nuevos",
            _ => motivo.as_str(),
        };
        lineas.push(format!("Omití {rama}: {motivo}."));
    }
    lineas.join("\n")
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

    /// Un repo git temporal con un commit. Quien lo pide lo borra con
    /// `limpiar_repo`: nunca se toca un repo real ni los datos del usuario.
    fn repo_temporal() -> Option<PathBuf> {
        if !git_ok() {
            return None;
        }
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("atic-int-repo-{}-{n}", std::process::id()));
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

    /// Una carpeta hermana bajo el temporal, con nombre único.
    fn hermano(nombre: &str) -> PathBuf {
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("atic-int-{nombre}-{pid}-{n}", pid = std::process::id()))
    }

    /// Borra el temporal del test y sus worktrees registrados (con `--force`).
    fn limpiar_repo(dir: &Path) {
        if let Ok(lista) = worktrees::list_worktrees(dir) {
            let raiz = worktrees::repo_root(dir).unwrap_or_else(|_| dir.to_path_buf());
            for info in lista {
                let misma = super::worktrees::canonical(&info.path).unwrap_or_else(|_| info.path.clone())
                    == super::worktrees::canonical(&raiz).unwrap_or_else(|_| raiz.clone());
                if !misma {
                    let _ = worktrees::remove_worktree(dir, &info.path, true);
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Una rama con un archivo propio, desde `base`.
    fn rama_con_archivo(dir: &Path, base: &str, rama: &str, archivo: &str, contenido: &str) {
        gg(dir, &["checkout", "-b", rama]);
        std::fs::write(dir.join(archivo), contenido).unwrap();
        gg(dir, &["add", "-A"]);
        gg(dir, &["commit", "-m", rama]);
        gg(dir, &["checkout", base]);
    }

    /// Un trabajo para fusionar `ramas`, en ese orden, con nombres únicos.
    fn trabajo(dir: &Path, base: &str, ramas: &[&str]) -> Mezcla {
        let n = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        Mezcla {
            repo: dir.to_path_buf(),
            base: base.to_string(),
            rama: format!("atic/integration/prueba-{n}"),
            ruta: hermano("integracion"),
            ramas: ramas.iter().map(|rama| RamaHijo { session: format!("s-{rama}"), branch: rama.to_string() }).collect(),
        }
    }

    #[test]
    fn el_estado_sigue_su_precedencia() {
        assert_eq!(estado_de(false, false, false, false), Estado::Aislado);
        assert_eq!(estado_de(true, false, false, false), Estado::Sucio);
        assert_eq!(estado_de(true, true, false, false), Estado::Fusionado);
        assert_eq!(estado_de(false, false, true, false), Estado::EnConflicto);
        assert_eq!(estado_de(false, true, true, true), Estado::Descartado);
        assert_eq!(Estado::EnConflicto.nombre(), "en conflicto");
        assert_eq!(Estado::Descartado.nombre(), "descartado");
    }

    #[test]
    fn la_rama_y_la_carpeta_de_integracion() {
        assert_eq!(rama_integracion("c12"), "atic/integration/c12");
        assert_eq!(rama_integracion("Padre Loco!"), "atic/integration/padre-loco");
        let repo = PathBuf::from("/proyectos/atic");
        let dir = dir_integracion(&repo, "c12").expect("carpeta de datos en tests");
        let managed = super::super::child_worktree::managed_root().expect("carpeta de datos en tests");
        assert!(dir.starts_with(&managed), "{}", dir.display());
        assert!(dir.ends_with(Path::new("integration-c12")), "{}", dir.display());
        // Junto a los hijos del mismo repo: misma carpeta madre.
        let hijo = super::super::child_worktree::worktree_dir(&repo, "c34").expect("dir del hijo");
        assert_eq!(dir.parent(), hijo.parent(), "{} frente a {}", dir.display(), hijo.display());
    }

    #[test]
    fn dos_ramas_sin_choque_se_fusionan_en_orden() {
        let Some(dir) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let base = worktrees::current_branch(&dir).unwrap().expect("rama base");
        rama_con_archivo(&dir, &base, "rama-a", "a.txt", "a\n");
        rama_con_archivo(&dir, &base, "rama-b", "b.txt", "b\n");
        // Se pide b antes que a: el orden de término manda.
        let mezcla = trabajo(&dir, &base, &["rama-b", "rama-a"]);
        let informe = mezclar(&mezcla).unwrap();
        assert_eq!(informe.merged, vec!["rama-b".to_string(), "rama-a".to_string()]);
        assert!(informe.conflicts.is_empty());
        assert!(informe.skipped.is_empty());
        assert!(mezcla.ruta.join("a.txt").is_file());
        assert!(mezcla.ruta.join("b.txt").is_file());
        // `--no-ff`: un commit de merge por rama.
        assert_eq!(gg(&mezcla.ruta, &["rev-list", "--merges", "--count", "HEAD"]), "2");
        // Idempotente: lo ya fusionado se salta como `already_merged`.
        let otra = mezclar(&mezcla).unwrap();
        assert!(otra.merged.is_empty() && otra.conflicts.is_empty());
        assert_eq!(otra.skipped.len(), 2);
        assert!(otra.skipped.iter().all(|(_, motivo)| motivo == "already_merged"));
        limpiar_repo(&dir);
        let _ = std::fs::remove_dir_all(&mezcla.ruta);
    }

    #[test]
    fn dos_ramas_que_chocan_se_abortan_y_se_reportan() {
        let Some(dir) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let base = worktrees::current_branch(&dir).unwrap().expect("rama base");
        rama_con_archivo(&dir, &base, "rama-buena", "buena.txt", "buena\n");
        gg(&dir, &["checkout", "-b", "rama-mala"]);
        std::fs::write(dir.join("buena.txt"), "otra cosa\n").unwrap();
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "mala"]);
        let hash_mala = worktrees::head_commit(&dir).unwrap();
        gg(&dir, &["checkout", base.as_str()]);
        let mezcla = trabajo(&dir, &base, &["rama-buena", "rama-mala"]);
        let informe = mezclar(&mezcla).unwrap();
        assert_eq!(informe.merged, vec!["rama-buena".to_string()]);
        assert_eq!(informe.conflicts.len(), 1);
        assert_eq!(informe.conflicts[0].branch, "rama-mala");
        assert!(informe.conflicts[0].files.contains(&PathBuf::from("buena.txt")));
        // La integración trae lo bueno, queda limpia y sin fusión a medias.
        assert_eq!(std::fs::read_to_string(mezcla.ruta.join("buena.txt")).unwrap().replace("\r\n", "\n"), "buena\n");
        assert!(!worktrees::is_dirty(&mezcla.ruta).unwrap());
        let a_medias = std::process::Command::new("git")
            .arg("-C")
            .arg(&mezcla.ruta)
            .args(["rev-parse", "--verify", "MERGE_HEAD"])
            .output()
            .map(|salida| salida.status.success())
            .unwrap_or(false);
        assert!(!a_medias, "quedó una fusión a medias");
        // La rama que chocó quedó intacta.
        assert!(worktrees::branch_exists(&dir, "rama-mala").unwrap());
        gg(&dir, &["checkout", "rama-mala"]);
        assert_eq!(worktrees::head_commit(&dir).unwrap(), hash_mala);
        gg(&dir, &["checkout", base.as_str()]);
        limpiar_repo(&dir);
        let _ = std::fs::remove_dir_all(&mezcla.ruta);
    }

    #[test]
    fn lo_sin_fusionar_lo_mide_git_y_lo_decide_puede_descartar() {
        let Some(dir) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let base = worktrees::current_branch(&dir).unwrap().expect("rama base");
        let destino = hermano("hijo");
        let creado = worktrees::create_worktree(&dir, &base, &destino, "rama-hija").unwrap();
        let trabajo = ChildWorktree {
            repo_root: dir.clone(),
            path: creado.path.clone(),
            branch: "rama-hija".into(),
            base_commit: worktrees::head_commit(&dir).unwrap(),
            owns: Vec::new(),
            keep: false,
            integrate: super::super::child_worktree::Integrate::Manual,
            env_extra: Vec::new(),
            setup_note: String::new(),
            setup_skipped: Vec::new(),
        };
        // Limpio e igual a la base: se puede descartar sin fuerza.
        let limpio = sin_fusionar(&dir, &trabajo, None).unwrap();
        assert!(!limpio.sucio && limpio.por_delante == 0 && !limpio.fusionado);
        assert_eq!(puede_descartar(limpio.sucio, limpio.por_delante, limpio.fusionado, false), Descarte::Ya);
        // Un commit propio: sin fuerza se niega y se explica; con fuerza pasa.
        std::fs::write(destino.join("nuevo.txt"), "nuevo\n").unwrap();
        worktrees::commit_all(&destino, "cambio del hijo").unwrap();
        let con_commit = sin_fusionar(&dir, &trabajo, None).unwrap();
        assert_eq!(con_commit.por_delante, 1);
        match puede_descartar(con_commit.sucio, con_commit.por_delante, con_commit.fusionado, false) {
            Descarte::FaltaConfirmacion(motivo) => assert!(motivo.contains("1 commit sin fusionar"), "{motivo}"),
            otro => panic!("con un commit propio se niega sin fuerza: {otro:?}"),
        }
        assert_eq!(puede_descartar(con_commit.sucio, con_commit.por_delante, con_commit.fusionado, true), Descarte::Ya);
        // Sucio también se niega, y el motivo lo dice.
        std::fs::write(destino.join("otro.txt"), "otro\n").unwrap();
        let sucio = sin_fusionar(&dir, &trabajo, None).unwrap();
        assert!(sucio.sucio);
        match puede_descartar(sucio.sucio, sucio.por_delante, sucio.fusionado, false) {
            Descarte::FaltaConfirmacion(motivo) => assert!(motivo.contains("sin commitear"), "{motivo}"),
            otro => panic!("sucio se niega sin fuerza: {otro:?}"),
        }
        let _ = worktrees::remove_worktree(&dir, &destino, true);
        let _ = worktrees::delete_branch(&dir, "rama-hija", true);
        limpiar_repo(&dir);
    }

    #[test]
    fn el_orden_de_fusion_es_el_de_termino() {
        let padre = format!("padre-{}-{}", std::process::id(), SIGUIENTE.fetch_add(1, Ordering::Relaxed));
        note_finished(&padre, "c1");
        note_finished(&padre, "c2");
        assert_eq!(finish_order(&padre), vec!["c1".to_string(), "c2".to_string()]);
        // El que termina de nuevo va al final.
        note_finished(&padre, "c1");
        assert_eq!(finish_order(&padre), vec!["c2".to_string(), "c1".to_string()]);
        // Solo corre una fusión a la vez por padre.
        assert!(try_start(&padre));
        assert!(!try_start(&padre));
        end_run(&padre);
        assert!(try_start(&padre));
        end_run(&padre);
    }

    #[test]
    fn al_terminar_el_resolutor_lo_ya_fusionado_deja_de_estar_en_conflicto() {
        let Some(dir) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let base = worktrees::current_branch(&dir).unwrap().expect("rama base");
        // Una rama hija que ya entró en la integración y otra que no.
        gg(&dir, &["checkout", "-q", "-b", "hija-resuelta"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "a"]);
        gg(&dir, &["checkout", "-q", &base]);
        gg(&dir, &["checkout", "-q", "-b", "hija-pendiente"]);
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        gg(&dir, &["add", "-A"]);
        gg(&dir, &["commit", "-m", "b"]);
        gg(&dir, &["checkout", "-q", &base]);
        gg(&dir, &["checkout", "-q", "-b", "integra"]);
        gg(&dir, &["merge", "--no-ff", "-m", "Fusionar hija-resuelta", "hija-resuelta"]);
        let padre = format!("padre-{}-{}", std::process::id(), SIGUIENTE.fetch_add(1, Ordering::Relaxed));
        remember_run(
            &padre,
            "integra",
            Path::new("/tmp/int"),
            &dir,
            "base",
            &[],
            vec![
                Conflicto { session: "c1".to_string(), branch: "hija-resuelta".to_string(), files: vec!["a.txt".to_string()] },
                Conflicto { session: "c2".to_string(), branch: "hija-pendiente".to_string(), files: vec!["b.txt".to_string()] },
            ],
        );
        set_resolver(&padre, "c9");
        // Otro agente que termina no toca nada.
        assert!(resolver_finished(&padre, "c8").is_empty());
        assert!(conflicto_de(&padre, "c1").is_some());
        // El resolutor termina: solo la rama que ya está dentro deja de estar en conflicto.
        assert_eq!(resolver_finished(&padre, "c9"), vec!["c1".to_string()]);
        assert!(conflicto_de(&padre, "c1").is_none());
        assert!(conflicto_de(&padre, "c2").is_some());
        assert!(foto(&padre).unwrap().fusionados.contains(&"c1".to_string()));
        limpiar_repo(&dir);
    }

    #[test]
    fn el_registro_guarda_fusion_conflicto_y_descarte() {
        let padre = format!("padre-{}-{}", std::process::id(), SIGUIENTE.fetch_add(1, Ordering::Relaxed));
        assert!(foto(&padre).is_none());
        assert!(!is_discarded(&padre, "c1"));
        mark_discarded(&padre, &["c1".to_string()]);
        assert!(is_discarded(&padre, "c1"));
        remember_run(
            &padre,
            "atic/integration/x",
            Path::new("/tmp/int-x"),
            Path::new("/tmp/repo"),
            "abc123",
            &["c1".to_string()],
            vec![Conflicto { session: "c2".to_string(), branch: "rama-c2".to_string(), files: vec!["a.txt".to_string()] }],
        );
        let foto = foto(&padre).expect("registro");
        assert_eq!(foto.rama, "atic/integration/x");
        assert_eq!(foto.fusionados, vec!["c1".to_string()]);
        // Lo fusionado sale de descartados; el conflicto queda guardado.
        assert!(!is_discarded(&padre, "c1"));
        assert_eq!(conflicto_de(&padre, "c2").expect("conflicto").files, vec!["a.txt".to_string()]);
        // Descartar un conflicto lo saca de conflictos.
        mark_discarded(&padre, &["c2".to_string()]);
        assert!(conflicto_de(&padre, "c2").is_none());
        assert!(!foto.en_curso);
    }

    #[test]
    fn guardar_y_recargar_preserva_conflictos_y_descartes() {
        let dir = hermano("registro");
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("integration-registry.json");
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let mut todo = HashMap::new();
        todo.insert("padre-x".to_string(), Registro {
            rama: "atic/integration/padre-x".to_string(),
            // La carpeta de integración puede no existir: se deja igual.
            ruta: dir.join("integration-padre-x"),
            repo: repo.clone(),
            base: "abc123".to_string(),
            orden: vec!["c1".to_string(), "c2".to_string()],
            fusionados: vec!["c1".to_string()],
            conflictos: vec![Conflicto { session: "c2".to_string(), branch: "rama-c2".to_string(), files: vec!["a.txt".to_string()] }],
            descartados: vec!["c3".to_string()],
            en_curso: true,
            resolutor: Some("c9".to_string()),
            updated_ms: 7,
        });
        guardar(&ruta, &todo);
        assert!(ruta.is_file());
        let traido = cargar(&ruta);
        let entrada = traido.get("padre-x").expect("vuelve del disco");
        assert_eq!(entrada.rama, "atic/integration/padre-x");
        assert_eq!(entrada.orden, vec!["c1".to_string(), "c2".to_string()]);
        assert_eq!(entrada.fusionados, vec!["c1".to_string()]);
        assert_eq!(entrada.descartados, vec!["c3".to_string()]);
        assert_eq!(entrada.conflictos.len(), 1);
        assert_eq!(entrada.conflictos[0].files, vec!["a.txt".to_string()]);
        // Lo transitorio no viaja a disco.
        assert!(!entrada.en_curso);
        assert!(entrada.resolutor.is_none());
        limpiar_repo(&repo);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lo_ausente_lo_vacio_y_lo_corrupto_es_registro_vacio() {
        let dir = hermano("registro-malo");
        std::fs::create_dir_all(&dir).unwrap();
        // Ausente: vacío, sin crear nada.
        assert!(cargar(&dir.join("no-existe.json")).is_empty());
        // Vacío: vacío, sin renombrar nada.
        let vacia = dir.join("vacia.json");
        std::fs::write(&vacia, "  \n").unwrap();
        assert!(cargar(&vacia).is_empty());
        assert!(vacia.is_file(), "lo vacío no se renombra");
        // Corrupto: vacío y el original queda como `.bad`.
        let ruta = dir.join("integration-registry.json");
        std::fs::write(&ruta, "{esto no es json").unwrap();
        assert!(cargar(&ruta).is_empty());
        assert!(!ruta.exists());
        assert!(PathBuf::from(format!("{}.bad", ruta.display())).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn las_entradas_cuyo_repo_ya_no_existe_se_descartan() {
        let dir = hermano("registro-repos");
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("integration-registry.json");
        let Some(repo) = repo_temporal() else {
            eprintln!("salta: git no está instalado");
            return;
        };
        let muerto = dir.join("repo-borrado");
        std::fs::create_dir_all(&muerto).unwrap();
        let mut todo = HashMap::new();
        todo.insert("vive".to_string(), Registro { repo: repo.clone(), updated_ms: 2, ..Registro::default() });
        todo.insert("muerto".to_string(), Registro { repo: muerto.clone(), updated_ms: 3, ..Registro::default() });
        guardar(&ruta, &todo);
        let _ = std::fs::remove_dir_all(&muerto);
        let traido = cargar(&ruta);
        assert!(traido.contains_key("vive"));
        assert!(!traido.contains_key("muerto"), "el repo borrado no vuelve");
        limpiar_repo(&repo);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn el_registro_en_disco_guarda_como_mucho_50_padres() {
        let dir = hermano("registro-tope");
        std::fs::create_dir_all(&dir).unwrap();
        let ruta = dir.join("integration-registry.json");
        let mut todo = HashMap::new();
        for n in 0..60u64 {
            todo.insert(format!("padre-{n:02}"), Registro { updated_ms: n, ..Registro::default() });
        }
        guardar(&ruta, &todo);
        let traido = cargar(&ruta);
        assert_eq!(traido.len(), 50);
        assert!(!traido.contains_key("padre-00"), "la más vieja se olvidó");
        assert!(traido.contains_key("padre-59"), "la más nueva queda");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn el_aviso_cuenta_lo_fusionado_lo_chocado_y_lo_omitido() {
        let conflictos = vec![Conflicto { session: "c5".to_string(), branch: "rama-c5".to_string(), files: vec!["a.txt".to_string()] }];
        let aviso = aviso_fusion(
            "atic/integration/c1",
            Path::new("/datos/integration-c1"),
            &["c3".to_string(), "c4".to_string()],
            &conflictos,
            &[("rama-vieja".to_string(), "already_merged".to_string())],
            Some("c9"),
        );
        assert!(aviso.contains("atic/integration/c1"), "{aviso}");
        assert!(aviso.contains("c3") && aviso.contains("c4"), "{aviso}");
        assert!(aviso.contains("c5") && aviso.contains("a.txt"), "{aviso}");
        assert!(aviso.contains("c9"), "{aviso}");
        assert!(aviso.contains("ya estaba fusionada"), "{aviso}");
        assert!(aviso.contains("checkout no se tocó"), "{aviso}");
        let vacio = aviso_fusion("atic/integration/c1", Path::new("/x"), &[], &[], &[], None);
        assert!(vacio.contains("No fusioné ninguna rama"), "{vacio}");
    }

    #[test]
    fn el_resolvedor_recibe_las_fusiones_en_orden() {
        let chocada = |rama: &str| Conflicto { session: String::new(), branch: rama.to_string(), files: vec!["a.txt".to_string()] };
        let texto = encargo_resolvedor(Path::new("/x/integration-c1"), "atic/integration/c1", &[chocada("atic/c1/c3-b"), chocada("atic/c1/c2-a")]);
        let primera = texto.find("git merge --no-ff --no-edit atic/c1/c3-b").expect("corre la primera");
        let segunda = texto.find("git merge --no-ff --no-edit atic/c1/c2-a").expect("y la segunda");
        assert!(primera < segunda, "{texto}");
        assert!(texto.contains("choques en: a.txt."), "{texto}");
    }
}
