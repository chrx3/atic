//! Lo de la cuota que va a disco, en la carpeta de datos que comparten los Atic abiertos (la
//! instalada y la de desarrollo): lo medido y los lanzamientos que esperan.
//!
//! Cada ejecución mantiene un candado sobre su propio archivo, que el sistema suelta cuando el
//! proceso muere: así se sabe quién sigue vivo sin fiarse de un pid, que se reutiliza. Todo
//! cambio se hace además con un candado común entre procesos.
//!
//! Todo aquí bloquea: nunca en el hilo de la interfaz.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::child_spend::History;

const LOCK_FILE: &str = "quota.lock";
const RUN_PREFIX: &str = "quota-run-";
const RUN_SUFFIX: &str = ".lock";
const HISTORY_FILE: &str = "child-spend.json";
const WAITING_FILE: &str = "quota-waiting.json";
/// Margen tras la hora de renovación antes de arrancar.
const AFTER_RESET_MS: i64 = 60_000;

/// Un lanzamiento que espera a que se renueve la cuota. Se guarda con su encargo para que
/// sobreviva a reiniciar Atic; se borra al arrancar o al cancelarlo.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waiting {
    pub id: String,
    pub body: Value,
    pub parent: String,
    pub session: Option<String>,
    pub workspace: u64,
    pub agent: Option<String>,
    pub until_ms: i64,
    pub task: String,
    /// La ejecución de Atic Code que se hace cargo.
    pub run: String,
    /// Viene de una ejecución que ya no existe: `parent` no vale aquí.
    pub inherited: bool,
    /// No se pudo volver a su conversación: no se reintenta solo, lo decide la persona.
    pub stuck: bool,
}

impl Waiting {
    /// ¿Le toca partir solo?
    pub fn due(&self, now_ms: i64) -> bool {
        !self.stuck && now_ms >= self.until_ms.saturating_add(AFTER_RESET_MS)
    }
}

/// Una ejecución de Atic Code: dueña de lo que dejó esperando mientras viva.
pub struct Run {
    id: String,
    dir: PathBuf,
    alive: Mutex<Option<File>>,
}

impl Run {
    pub fn new(dir: PathBuf, id: String) -> Self {
        Self { id, dir, alive: Mutex::new(None) }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Toma su candado, si no lo tiene. Siempre con el candado común puesto.
    fn hold(&self) {
        let mut alive = self.alive.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if alive.is_none() {
            *alive = open_lock(&run_lock(&self.dir, &self.id)).filter(|file| file.try_lock().is_ok());
        }
    }
}

impl Drop for Run {
    /// Se suelta a propósito: un proceso que se esté lanzando hereda el archivo hasta su
    /// `exec`, y cerrarlo solo aquí dejaría el candado tomado ese rato.
    fn drop(&mut self) {
        if let Some(file) = self.alive.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            let _ = file.unlock();
        }
    }
}

fn run_lock(dir: &Path, run: &str) -> PathBuf {
    dir.join(format!("{RUN_PREFIX}{run}{RUN_SUFFIX}"))
}

fn open_lock(path: &Path) -> Option<File> {
    OpenOptions::new().create(true).truncate(false).write(true).open(path).ok()
}

/// ¿La ejecución `run` sigue viva? Ante la duda, sí: más vale no tocar lo suyo.
fn alive(dir: &Path, run: &str) -> bool {
    match OpenOptions::new().write(true).open(run_lock(dir, run)) {
        Ok(file) => match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(_) => true,
        },
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Hace `work` con el candado común puesto. `None`: no se pudo tomar y no se hizo nada.
fn locked<R>(dir: &Path, work: impl FnOnce() -> R) -> Option<R> {
    let _ = std::fs::create_dir_all(dir);
    let file = open_lock(&dir.join(LOCK_FILE))?;
    if let Err(error) = file.lock() {
        tracing::warn!(%error, "atic code: no se pudo tomar el candado de la cuota");
        return None;
    }
    let out = work();
    let _ = file.unlock();
    Some(out)
}

fn read_json<T: Default + for<'de> Deserialize<'de>>(dir: &Path, name: &str) -> T {
    let text = std::fs::read_to_string(dir.join(name)).ok();
    text.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn write_json(dir: &Path, name: &str, value: &impl Serialize) -> bool {
    let Ok(text) = serde_json::to_string(value) else {
        return false;
    };
    match atic_core::write_atomic_str(&dir.join(name), &text) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, name, "atic code: no se pudo guardar lo de la cuota");
            false
        }
    }
}

/// Anota un lanzamiento que espera, o cambia el que ya estaba con ese id.
pub fn put(run: &Run, entry: Waiting) {
    locked(&run.dir, || {
        run.hold();
        let mut list: Vec<Waiting> = read_json(&run.dir, WAITING_FILE);
        match list.iter_mut().find(|w| w.id == entry.id) {
            Some(known) => *known = entry,
            None => list.push(entry),
        }
        write_json(&run.dir, WAITING_FILE, &list);
    });
}

/// Los lanzamientos de los que se hace cargo esta ejecución. Se queda con los de ejecuciones
/// que ya no existen; los de otro Atic abierto no se ven.
pub fn mine(run: &Run) -> Vec<Waiting> {
    locked(&run.dir, || {
        run.hold();
        let mut list: Vec<Waiting> = read_json(&run.dir, WAITING_FILE);
        let mut adopted = false;
        for entry in list.iter_mut().filter(|w| w.run != run.id) {
            if !alive(&run.dir, &entry.run) {
                entry.run = run.id.clone();
                entry.inherited = true;
                adopted = true;
            }
        }
        // Sin guardarlo, otro también se los quedaría.
        if adopted && !write_json(&run.dir, WAITING_FILE, &list) {
            return Vec::new();
        }
        sweep(run);
        list.retain(|w| w.run == run.id);
        list
    })
    .unwrap_or_default()
}

/// Saca un lanzamiento (partió o se canceló). `false` si es de otra ejecución o no se pudo.
pub fn remove(run: &Run, id: &str) -> bool {
    locked(&run.dir, || {
        let mut list: Vec<Waiting> = read_json(&run.dir, WAITING_FILE);
        if list.iter().any(|w| w.id == id && w.run != run.id) {
            return false;
        }
        list.retain(|w| w.id != id);
        write_json(&run.dir, WAITING_FILE, &list)
    })
    .unwrap_or(false)
}

/// Borra los candados de las ejecuciones que ya no existen.
fn sweep(run: &Run) {
    let Ok(entries) = std::fs::read_dir(&run.dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(other) = name.to_str().and_then(|n| n.strip_prefix(RUN_PREFIX)?.strip_suffix(RUN_SUFFIX)) else {
            continue;
        };
        if other != run.id && !alive(&run.dir, other) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn load_history(dir: &Path) -> History {
    locked(dir, || read_json(dir, HISTORY_FILE)).unwrap_or_default()
}

/// Guarda lo medido sin pisar lo que anotó otro Atic: relee, une y escribe con el candado
/// puesto. Devuelve la unión.
pub fn save_history(dir: &Path, history: &History) -> Option<History> {
    locked(dir, || {
        let mut all: History = read_json(dir, HISTORY_FILE);
        all.merge(history);
        write_json(dir, HISTORY_FILE, &all);
        all
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::child_spend::Sample;

    /// Una carpeta de datos propia de cada prueba.
    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-quota-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn entry(run: &Run, id: &str) -> Waiting {
        Waiting { id: id.into(), parent: "c1".into(), run: run.id().into(), until_ms: 5, ..Default::default() }
    }

    fn ids(list: &[Waiting]) -> Vec<&str> {
        list.iter().map(|w| w.id.as_str()).collect()
    }

    #[test]
    fn lo_de_un_atic_abierto_no_se_ve_ni_se_toca() {
        let dir = dir("abierto");
        let (a, b) = (Run::new(dir.clone(), "a".into()), Run::new(dir.clone(), "b".into()));
        put(&a, entry(&a, "uno"));
        assert!(mine(&b).is_empty());
        assert!(!remove(&b, "uno"));
        assert_eq!(ids(&mine(&a)), ["uno"]);
        assert!(remove(&a, "uno"));
        assert!(mine(&a).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn al_cerrarse_el_dueno_se_lo_queda_uno_solo() {
        let dir = dir("huerfano");
        let a = Run::new(dir.clone(), "a".into());
        let (b, c) = (Run::new(dir.clone(), "b".into()), Run::new(dir.clone(), "c".into()));
        put(&a, entry(&a, "uno"));
        // `b` ya estaba abierto cuando `a` se cierra: lo ve en la vuelta siguiente.
        assert!(mine(&b).is_empty());
        drop(a);
        let adopted = mine(&b);
        assert_eq!(ids(&adopted), ["uno"]);
        assert!(adopted[0].inherited && adopted[0].run == "b");
        assert!(mine(&c).is_empty());
        assert!(!run_lock(&dir, "a").exists(), "el candado de quien ya no está se borra");
        assert!(run_lock(&dir, "b").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn un_candado_que_quedo_de_un_proceso_muerto_no_cuenta_como_vivo() {
        let dir = dir("muerto");
        let a = Run::new(dir.clone(), "a".into());
        put(&a, entry(&a, "uno"));
        drop(a);
        // El archivo sigue ahí, como tras un corte, pero nadie tiene el candado.
        assert!(run_lock(&dir, "a").exists());
        assert!(!alive(&dir, "a"));
        assert_eq!(ids(&mine(&Run::new(dir.clone(), "b".into()))), ["uno"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn el_que_no_encuentra_su_conversacion_queda_guardado_y_no_parte_solo() {
        let dir = dir("pegado");
        let a = Run::new(dir.clone(), "a".into());
        let mut waiting = entry(&a, "uno");
        put(&a, waiting.clone());
        assert!(!waiting.due(AFTER_RESET_MS + 4) && waiting.due(AFTER_RESET_MS + 5));
        waiting.stuck = true;
        put(&a, waiting);
        let saved = mine(&a);
        assert_eq!(ids(&saved), ["uno"]);
        assert!(saved[0].stuck && !saved[0].due(i64::MAX));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn guardar_lo_medido_no_pisa_lo_del_otro_ni_lo_repite() {
        let dir = dir("historial");
        let sample = |id: &str, at_ms| Sample { id: id.into(), at_ms, provider: "claude".into(), ..Default::default() };
        let known = |history: &History| history.samples.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        let mut a = History { samples: vec![sample("a-1", 1)] };
        let b = History { samples: vec![sample("b-1", 2)] };
        save_history(&dir, &a);
        save_history(&dir, &b);
        a.push(sample("a-2", 3));
        let merged = save_history(&dir, &a).unwrap();
        assert_eq!(known(&merged), ["a-1", "b-1", "a-2"]);
        assert_eq!(known(&load_history(&dir)), ["a-1", "b-1", "a-2"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
