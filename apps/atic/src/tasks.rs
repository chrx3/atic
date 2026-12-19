//! Tareas: la pestaña principal de Textos y lo primero de su vistazo.
//!
//! Se escriben a mano, o llegan solas desde los resúmenes de Reuniones: de
//! cada resumen se toman las viñetas de «Próximos pasos» o «Tareas» (las que
//! arman las plantillas de `crates/summarize`), sin «Ninguna», y quedan con la
//! reunión de la que salieron.
//!
//! Se guardan en `<datos de Atic>/pill/tasks.json`. De cada reunión se anota
//! el resumen ya leído (su fecha): un resumen nuevo de la misma reunión trae
//! sus tareas otra vez, pero una tarea borrada no vuelve con el mismo resumen.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub text: String,
    pub done: bool,
    pub created_ms: i64,
    /// La reunión de la que salió (id y título), si salió de una.
    #[serde(default)]
    pub meeting: Option<(String, String)>,
    /// Cuándo se marcó hecha: cuenta para «hechas hoy».
    #[serde(default)]
    pub done_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tasks {
    pub items: Vec<Task>,
    next: u64,
    /// Por reunión, la fecha del resumen del que ya se sacaron tareas.
    imported: HashMap<String, String>,
    /// Por reunión, las tareas que ya llegaron alguna vez: un resumen
    /// corregido a mano (que cambia de fecha) solo trae las nuevas.
    seen: HashMap<String, Vec<String>>,
}

fn file() -> Option<PathBuf> {
    crate::paths::file("tasks.json")
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Una escritura a la vez en todo el proceso: el panel de Textos escribe en
/// el hilo de la UI, la importación de Reuniones en el suyo y las acciones
/// (`tasks.*`) en el de la conexión del hub. Sin esto, dos «carga, cambia,
/// guarda» seguidos se pisaban: el segundo guardaba su copia vieja.
/// `update` toma este candado por toda la operación (releer, cambiar y
/// guardar), así que quien entra después relee lo que el otro dejó.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Cuántas veces este proceso guardó las tareas. El panel de Textos lo
/// compara con el suyo al dibujarse y relee de disco si cambió: así ve al
/// tiro lo que agregó una acción, sin que nadie tenga que despertarlo.
static VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// La versión de las tareas guardadas en este proceso (ver `VERSION`).
pub fn version() -> u64 {
    VERSION.load(std::sync::atomic::Ordering::Relaxed)
}

impl Tasks {
    pub fn load() -> Self {
        let Some(path) = file() else {
            return Self::default();
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        match serde_json::from_slice(&bytes) {
            Ok(tasks) => tasks,
            // El próximo guardado lo pisa: antes queda una copia (una vez por
            // sesión, para no pisarla con cada lectura).
            Err(error) => {
                static BAD_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !BAD_SAVED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::error!(%error, "tareas: tasks.json no se pudo leer; queda una copia en tasks.json.bad");
                    let _ = std::fs::copy(&path, path.with_extension("json.bad"));
                }
                Self::default()
            }
        }
    }

    fn save(&self) {
        // Las pruebas no tocan los datos de verdad.
        if cfg!(test) {
            return;
        }
        let Some(path) = file() else {
            return;
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            // Un corte a mitad de `fs::write` dejaba el archivo truncado, y
            // `load` lo leía como una lista vacía.
            if let Err(error) = atic_core::write_atomic(&path, &bytes) {
                tracing::warn!(%error, "tareas: no se pudo guardar tasks.json");
            }
        }
        VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Un cambio sobre lo que está en disco: un resumen recién hecho pudo
    /// traer tareas mientras Textos estaba abierto con su copia, y guardarla
    /// tal cual las borraba. El candado (`LOCK`) cubre releer, cambiar y
    /// guardar, para que ningún otro hilo se cruce en el medio.
    fn update<R>(&mut self, change: impl FnOnce(&mut Tasks) -> R) -> R {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !cfg!(test) {
            *self = Tasks::load();
        }
        let out = change(self);
        self.save();
        out
    }

    fn push(&mut self, text: String, meeting: Option<(String, String)>) -> u64 {
        self.next += 1;
        let task = Task { id: self.next, text, done: false, created_ms: now_ms(), meeting, done_ms: None };
        self.items.push(task);
        self.next
    }

    /// Una tarea escrita a mano: la devuelve tal como quedó; `None` si el
    /// texto venía vacío.
    pub fn add(&mut self, text: &str) -> Option<Task> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let id = self.update(|tasks| tasks.push(text.to_string(), None));
        self.items.iter().find(|t| t.id == id).cloned()
    }

    /// Marca o desmarca una tarea y la devuelve tal como quedó; `None` si
    /// no hay una tarea con ese id.
    pub fn toggle(&mut self, id: u64) -> Option<Task> {
        self.update(|tasks| {
            tasks.items.iter_mut().find(|t| t.id == id).map(|task| {
                task.done = !task.done;
                task.done_ms = task.done.then(now_ms);
                task.clone()
            })
        })
    }

    /// Borra una tarea: `true` si estaba y la borró.
    pub fn remove(&mut self, id: u64) -> bool {
        self.update(|tasks| {
            let before = tasks.items.len();
            tasks.items.retain(|t| t.id != id);
            tasks.items.len() != before
        })
    }

    /// Las pendientes primero (las más nuevas arriba) y después las hechas.
    pub fn ordered(&self) -> Vec<&Task> {
        let mut out: Vec<&Task> = self.items.iter().collect();
        out.sort_by_key(|t| (t.done, std::cmp::Reverse(t.created_ms), std::cmp::Reverse(t.id)));
        out
    }

    /// «Borrar hechas».
    pub fn clear_done(&mut self) {
        self.update(|tasks| tasks.items.retain(|t| !t.done));
    }

    pub fn pending(&self) -> usize {
        self.items.iter().filter(|t| !t.done).count()
    }

    /// Hechas hoy, y el total del día: esas más las pendientes.
    pub fn today(&self) -> (usize, usize) {
        let midnight = chrono::Local::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|start| start.and_local_timezone(chrono::Local).single())
            .map_or(0, |start| start.timestamp_millis());
        let done = self.items.iter().filter(|t| t.done && t.done_ms.is_some_and(|at| at >= midnight)).count();
        (done, done + self.pending())
    }

    /// Las tareas de un resumen, si no se leyó ya. `stamp` lo distingue de
    /// uno anterior de la misma reunión. `edited`: el resumen se corrigió a
    /// mano, y una tarea borrada no vuelve por arreglar una errata. Devuelve
    /// cuántas llegaron. Pasa por `update`: relee de disco bajo el candado
    /// antes de guardar, para no pisar lo que otro hilo haya agregado
    /// mientras se leía la base de Reuniones.
    pub fn import(&mut self, meeting: &str, title: &str, stamp: &str, body: &str, edited: bool) -> usize {
        self.update(|tasks| tasks.import_inner(meeting, title, stamp, body, edited))
    }

    /// El cuerpo de `import`, sin releer ni guardar: lo usa quien ya está
    /// dentro de un `update` (con el candado tomado).
    fn import_inner(&mut self, meeting: &str, title: &str, stamp: &str, body: &str, edited: bool) -> usize {
        if self.imported.get(meeting).is_some_and(|seen| seen == stamp) {
            return 0;
        }
        self.imported.insert(meeting.to_string(), stamp.to_string());
        let mut added = 0;
        for text in extract(body) {
            let repeated = self
                .items
                .iter()
                .any(|t| t.text == text && t.meeting.as_ref().is_some_and(|(id, _)| id == meeting));
            let seen = self.seen.entry(meeting.to_string()).or_default();
            let known = seen.contains(&text);
            if !known {
                seen.push(text.clone());
            }
            if !repeated && !(edited && known) {
                self.push(text, Some((meeting.to_string(), title.to_string())));
                added += 1;
            }
        }
        added
    }
}

/// Las tareas pendientes de un resumen: las mismas que Flip ve en él
/// (`meetings::digest`), que entiende los títulos en negrita, las listas
/// numeradas y «Acciones» o «Pendientes». Las marcadas como hechas no llegan.
pub fn extract(body: &str) -> Vec<String> {
    crate::meetings::digest::digest_summary(body)
        .1
        .into_iter()
        .filter(|(_, done)| !done)
        .map(|(text, _)| text)
        .collect()
}

/// Un resumen recién generado: sus tareas llegan al tiro (lo llama
/// `meetings::pipeline` apenas lo guarda, en su hilo).
pub fn import_summary(meeting: &str, title: &str, summary: &atic_core::Summary) -> usize {
    let mut tasks = Tasks::default();
    let stamp = summary.created_at.to_rfc3339();
    tasks.update(|tasks| tasks.import_inner(meeting, title, &stamp, &summary.body, summary.backend == "manual"))
}

/// Lee los resúmenes de Reuniones y trae sus tareas (en un hilo aparte: abre
/// la base de datos de las grabaciones).
pub fn import_meetings(tasks: &mut Tasks) -> usize {
    let Ok(source) = crate::meetings::data::Source::open() else {
        return 0;
    };
    let Ok(recordings) = source.list() else {
        return 0;
    };
    let mut added = 0;
    for recording in recordings {
        let Ok(Some(summary)) = source.summary(&recording.id) else {
            continue;
        };
        let stamp = summary.created_at.to_rfc3339();
        // Ya leído según esta copia: se salta sin pasar por `import`, que
        // relee y guarda; así repetir «Traer» no reescribe el archivo una
        // vez por reunión. Si la copia quedó vieja, `import` relee y se
        // entera solo de que ese resumen ya llegó.
        if tasks.imported.get(&recording.id).is_some_and(|seen| seen == &stamp) {
            continue;
        }
        added += tasks.import(&recording.id, &recording.title, &stamp, &summary.body, summary.backend == "manual");
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saca_las_tareas_de_los_resumenes() {
        let minutes = "## Resumen\nHablamos.\n\n## Decisiones\n- Usar Rust\n\n## Próximos pasos\n- Carlos — revisar el build — viernes\n- **Probar en Windows**\n";
        assert_eq!(extract(minutes), ["Carlos — revisar el build — viernes", "Probar en Windows"]);
        let items = "## Acuerdos\n- Nada\n## Tareas\n- [ ] Ana — enviar el informe\n- [ ] Por definir — llamar al proveedor\n";
        assert_eq!(extract(items), ["Ana — enviar el informe", "Por definir — llamar al proveedor"]);
        assert!(extract("## Tareas\n- Ninguna\n").is_empty());
        assert!(extract("## Next steps\n- None.\n").is_empty());
        // Como lo escriben algunos modelos: título en negrita y lista numerada.
        assert_eq!(extract("**Tareas**\n1. Llamar a Ana\n2. [x] Enviar el acta\n"), ["Llamar a Ana"]);
    }

    #[test]
    fn el_mismo_resumen_no_las_trae_dos_veces() {
        let mut tasks = Tasks::default();
        let body = "## Tareas\n- [ ] Ana — enviar el informe\n";
        assert_eq!(tasks.import("r1", "Semanal", "2026-10-25", body, false), 1);
        assert_eq!(tasks.import("r1", "Semanal", "2026-10-25", body, false), 0);
        // Borrada, no vuelve con el mismo resumen; un resumen nuevo sí la trae.
        let id = tasks.items[0].id;
        tasks.remove(id);
        assert_eq!(tasks.import("r1", "Semanal", "2026-10-25", body, false), 0);
        assert_eq!(tasks.import("r1", "Semanal", "2026-10-26", body, false), 1);
        assert_eq!(tasks.items[0].meeting.as_ref().map(|(_, t)| t.as_str()), Some("Semanal"));
    }

    #[test]
    fn corregir_el_resumen_no_revive_las_borradas() {
        let mut tasks = Tasks::default();
        assert_eq!(tasks.import("r1", "Semanal", "1", "## Tareas\n- Llamar a Ana\n", false), 1);
        let id = tasks.items[0].id;
        tasks.remove(id);
        // Corregido a mano (nueva fecha): solo llega la tarea que se agregó.
        let edited = "## Tareas\n- Llamar a Ana\n- Enviar el acta\n";
        assert_eq!(tasks.import("r1", "Semanal", "2", edited, true), 1);
        assert_eq!(tasks.items.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["Enviar el acta"]);
    }

    #[test]
    fn pendientes_primero() {
        let mut tasks = Tasks::default();
        let una = tasks.add("una").unwrap();
        let dos = tasks.add("dos").unwrap();
        assert!(tasks.add("  ").is_none());
        let first = una.id;
        let toggled = tasks.toggle(first).unwrap();
        assert!(toggled.done);
        assert!(tasks.toggle(9999).is_none());
        assert_eq!(dos.text, "dos");
        let order: Vec<&str> = tasks.ordered().iter().map(|t| t.text.as_str()).collect();
        assert_eq!(order, ["dos", "una"]);
        assert_eq!(tasks.pending(), 1);
        assert!(tasks.remove(first));
        assert!(!tasks.remove(first));
    }
}
