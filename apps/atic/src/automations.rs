//! Automatizaciones simples: «cuando pase X, haz Y» sobre el registro de acciones.
//!
//! - **Reglas:** `automations.json` en la carpeta de datos de la pill, una lista de
//!   `{id, name, enabled, when, filter?, then: {action, input}}`. `when` es uno de los eventos
//!   de `events.rs`; `filter` pide que campos del evento contengan un texto; `then.input` es el
//!   `input` de la acción, con plantillas `{{payload.campo}}` que se llenan con el evento.
//! - **Motor:** `events::emit` deja el evento en un canal y `dispatch` (en su hilo) lo reparte.
//!   Cada regla corre su acción por `actions::run` con `Requester::Tool("automations")`, así que
//!   tiene los mismos permisos, confirmaciones y registro de uso que un agente. Una a la vez por
//!   regla: lo que llega mientras corre queda en cola (hasta `QUEUE_MAX`).
//! - **Anti-bucle:** una regla no se dispara con el evento que emite su propia acción, ni con
//!   lo que llega en los `ECHO` segundos siguientes a que terminó, ni más de
//!   `MAX_PER_MINUTE` veces por minuto (al pasarse, avisa una vez y las ignora).
//! - **Fallos:** se anotan (`last_runs`, el log de uso de las acciones) y se avisan con una
//!   notificación del sistema.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::actions::Requester;
use crate::events::{self, Event};

/// Lo que se espera tras terminar una regla antes de dejarla reaccionar a un evento: lo que
/// su acción provoca de forma asíncrona llega en ese rato.
const ECHO: Duration = Duration::from_secs(2);
const MAX_PER_MINUTE: usize = 10;
/// Eventos que esperan su turno por regla; los que sobran se descartan.
const QUEUE_MAX: usize = 10;
const MAX_RULES: usize = 50;
const NAME_MAX: usize = 80;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// El evento (`events::EVENTS`).
    pub when: String,
    /// Campo del evento → texto que debe contener (sin importar mayúsculas).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub filter: BTreeMap<String, String>,
    pub then: Then,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Then {
    /// El id de una acción del registro.
    pub action: String,
    /// Su entrada, con plantillas `{{payload.campo}}` en los textos.
    #[serde(default = "empty_object")]
    pub input: Value,
}

fn enabled_by_default() -> bool {
    true
}

fn empty_object() -> Value {
    json!({})
}

/// Lo que hace falta para crear una regla (el id y el estado los pone el almacén).
#[derive(Clone, Debug)]
pub struct NewRule {
    pub name: String,
    pub when: String,
    pub filter: BTreeMap<String, String>,
    pub action: String,
    pub input: Value,
}

// --- Plantillas y filtro (puros) ------------------------------------------------------

/// El texto con cada `{{payload.campo}}` (y `{{event}}`) reemplazado. Un campo que no existe
/// queda vacío; un `{{` que no cierra queda tal cual. Lo reemplazado no se vuelve a leer: un
/// aviso que traiga «{{payload.text}}» no se expande.
pub fn render_text(template: &str, event: &str, payload: &Value) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        out.push_str(&resolve(after[..end].trim(), event, payload));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn resolve(name: &str, event: &str, payload: &Value) -> String {
    if name == "event" {
        return event.to_string();
    }
    let Some(field) = name.strip_prefix("payload.") else {
        return String::new();
    };
    match payload.get(field) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// `template` con las plantillas de todos sus textos (también dentro de listas y objetos)
/// llenas. Los demás valores quedan igual.
pub fn render(template: &Value, event: &str, payload: &Value) -> Value {
    match template {
        Value::String(text) => Value::String(render_text(text, event, payload)),
        Value::Array(items) => Value::Array(items.iter().map(|item| render(item, event, payload)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(key, value)| (key.clone(), render(value, event, payload))).collect()),
        other => other.clone(),
    }
}

/// Las plantillas que usa `template`, sin las llaves (`payload.title`).
fn placeholders(template: &Value, found: &mut Vec<String>) {
    match template {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("{{") {
                let after = &rest[start + 2..];
                let Some(end) = after.find("}}") else { break };
                found.push(after[..end].trim().to_string());
                rest = &after[end + 2..];
            }
        }
        Value::Array(items) => items.iter().for_each(|item| placeholders(item, found)),
        Value::Object(map) => map.values().for_each(|value| placeholders(value, found)),
        _ => {}
    }
}

/// ¿Cada campo del filtro contiene su texto? Sin filtro, sí. Un campo que el evento no trae
/// no calza.
pub fn matches_filter(filter: &BTreeMap<String, String>, payload: &Value) -> bool {
    filter.iter().all(|(field, needle)| {
        let haystack = match payload.get(field) {
            Some(Value::String(text)) => text.to_lowercase(),
            Some(Value::Null) | None => return false,
            Some(other) => other.to_string().to_lowercase(),
        };
        haystack.contains(&needle.trim().to_lowercase())
    })
}

// --- Validación ------------------------------------------------------------------------

/// Revisa una regla antes de guardarla. `action_known` dice si existe la acción en el registro.
pub fn validate(rule: &Rule, action_known: &dyn Fn(&str) -> bool) -> Result<(), String> {
    let name = rule.name.trim();
    if name.is_empty() {
        return Err("El nombre de la regla está vacío: ponle uno corto, como «Resumen al celular».".to_string());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("El nombre de la regla es demasiado largo (hasta {NAME_MAX} caracteres)."));
    }
    let Some(spec) = events::spec(&rule.when) else {
        return Err(format!("No existe el evento «{}»: los que hay son {}.", rule.when, events::names().join(", ")));
    };
    for (field, needle) in &rule.filter {
        if !spec.has_field(field) {
            return Err(format!("El evento {} no trae el campo «{field}» para filtrar: trae {}.", spec.name, field_names(spec)));
        }
        if needle.trim().is_empty() {
            return Err(format!("El filtro de «{field}» está vacío: escribe el texto que debe contener."));
        }
    }
    let action = rule.then.action.as_str();
    if action.starts_with("automations.") {
        return Err("Una automatización no puede manejar automatizaciones.".to_string());
    }
    if !action_known(action) {
        return Err(format!("No existe la acción «{action}»: lista las que hay con el catálogo de acciones."));
    }
    if !rule.then.input.is_object() {
        return Err("«input» debe ser un objeto con la entrada de la acción.".to_string());
    }
    let mut used = Vec::new();
    placeholders(&rule.then.input, &mut used);
    for name in used {
        let known = name == "event" || name.strip_prefix("payload.").is_some_and(|field| spec.has_field(field));
        if !known {
            return Err(format!("La plantilla {{{{{name}}}}} no existe en {}: usa {{{{payload.campo}}}} con uno de {}.", spec.name, field_names(spec)));
        }
    }
    Ok(())
}

fn field_names(spec: &events::EventSpec) -> String {
    spec.fields.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ")
}

// --- El archivo -------------------------------------------------------------------------

fn file() -> Option<PathBuf> {
    crate::paths::file("automations.json")
}

/// Si hay dónde guardar las reglas.
pub fn storage_ready() -> Result<(), String> {
    file().map(|_| ()).ok_or_else(|| "Atic no encuentra su carpeta de datos en este equipo, así que no puede guardar las automatizaciones.".to_string())
}

/// Las reglas del archivo. Sin archivo, ninguna. `Err` si no se puede leer.
pub fn read_rules(path: &Path) -> Result<Vec<Rule>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

/// Guarda las reglas de una vez: un corte a mitad no deja el archivo a medias.
pub fn write_rules(path: &Path, rules: &[Rule]) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(rules).map_err(|error| error.to_string())?;
    atic_core::write_atomic(path, &bytes).map_err(|error| error.to_string())
}

/// Las reglas guardadas. Si el archivo no se puede leer, queda una copia en
/// `automations.json.bad` (una vez por sesión) y se sigue sin reglas.
pub fn list() -> Vec<Rule> {
    let Some(path) = file() else {
        return Vec::new();
    };
    match read_rules(&path) {
        Ok(rules) => rules,
        Err(error) => {
            static BAD_SAVED: AtomicBool = AtomicBool::new(false);
            if !BAD_SAVED.swap(true, Ordering::Relaxed) {
                tracing::error!(%error, "automatizaciones: automations.json no se pudo leer; queda una copia en automations.json.bad");
                let _ = std::fs::copy(&path, path.with_extension("json.bad"));
            }
            Vec::new()
        }
    }
}

fn corrupt_message() -> String {
    "automations.json está dañado: Atic dejó una copia en automations.json.bad. Arréglalo o bórralo antes de cambiar las automatizaciones.".to_string()
}

/// El motivo si `automations.json` existe pero no se puede leer (Ajustes lo muestra).
pub fn load_error() -> Option<String> {
    let path = file()?;
    read_rules(&path).err().map(|_| corrupt_message())
}

/// Una escritura a la vez: la interfaz, las acciones (`automations.*`) y el motor leen el archivo
/// desde hilos distintos.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// Cuántas veces cambiaron las reglas o sus últimos resultados en este proceso: Ajustes lo mira
/// para releer.
static VERSION: AtomicU64 = AtomicU64::new(0);

pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Un cambio sobre lo que está en disco: relee, cambia y guarda bajo el candado.
fn update<R>(change: impl FnOnce(&mut Vec<Rule>) -> Result<R, String>) -> Result<R, String> {
    let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = file().ok_or_else(|| storage_ready().unwrap_err())?;
    // Directo del archivo y no de `list()`: si está dañado, mejor fallar que
    // pisarlo con solo la regla nueva.
    let mut rules = read_rules(&path).map_err(|_| corrupt_message())?;
    let out = change(&mut rules)?;
    write_rules(&path, &rules).map_err(|error| format!("No se pudieron guardar las automatizaciones: {error}"))?;
    VERSION.fetch_add(1, Ordering::Relaxed);
    Ok(out)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("a{:x}{:x}", now_ms(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// El título de una acción del registro, si existe.
pub fn action_title(id: &str) -> Option<String> {
    crate::actions::registry().title(id).map(str::to_string)
}

fn action_exists(id: &str) -> bool {
    action_title(id).is_some()
}

/// Agrega una regla (encendida) tras revisarla.
pub fn add(new: NewRule) -> Result<Rule, String> {
    let rule = Rule {
        id: new_id(),
        name: new.name.trim().to_string(),
        enabled: true,
        when: new.when.trim().to_string(),
        filter: new.filter.into_iter().map(|(field, text)| (field.trim().to_string(), text.trim().to_string())).collect(),
        then: Then { action: new.action.trim().to_string(), input: if new.input.is_null() { empty_object() } else { new.input } },
    };
    validate(&rule, &action_exists)?;
    update(|rules| {
        if rules.len() >= MAX_RULES {
            return Err(format!("Ya hay {MAX_RULES} automatizaciones: borra alguna antes de agregar otra."));
        }
        rules.push(rule.clone());
        Ok(rule)
    })
}

fn not_found(id: &str) -> String {
    format!("No hay una automatización con id «{id}»: pide automations.list para ver las que hay y sus ids.")
}

pub fn set_enabled(id: &str, enabled: bool) -> Result<Rule, String> {
    update(|rules| {
        let rule = rules.iter_mut().find(|rule| rule.id == id).ok_or_else(|| not_found(id))?;
        rule.enabled = enabled;
        Ok(rule.clone())
    })
}

pub fn remove(id: &str) -> Result<Rule, String> {
    update(|rules| {
        let at = rules.iter().position(|rule| rule.id == id).ok_or_else(|| not_found(id))?;
        Ok(rules.remove(at))
    })
}

// --- Recetas ------------------------------------------------------------------------------

/// «Cuando termine el resumen de una reunión, mandarlo al celular».
pub fn recipe_meeting_to_phone(name: &str) -> NewRule {
    NewRule {
        name: name.to_string(),
        when: "meeting.summarized".to_string(),
        filter: BTreeMap::new(),
        action: "phone.send_text".to_string(),
        input: json!({ "text": "{{payload.title}}\n\n{{payload.summary}}" }),
    }
}

/// «Cuando guardes una captura, mandarla al celular».
pub fn recipe_capture_to_phone(name: &str) -> NewRule {
    NewRule {
        name: name.to_string(),
        when: "capture.saved".to_string(),
        filter: BTreeMap::new(),
        action: "phone.send_file".to_string(),
        input: json!({ "path": "{{payload.path}}" }),
    }
}

/// «Cuando llegue un aviso del celular que diga `keyword`, agregar una tarea».
pub fn recipe_notice_to_task(name: &str, keyword: &str) -> NewRule {
    NewRule {
        name: name.to_string(),
        when: "phone.notice".to_string(),
        filter: BTreeMap::from([("text".to_string(), keyword.trim().to_string())]),
        action: "tasks.add".to_string(),
        input: json!({ "text": "{{payload.app}}: {{payload.title}} {{payload.text}}" }),
    }
}

// --- Anti-bucle (puro) ----------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Admit {
    Go,
    /// Llegó justo después de que la regla terminó: es el eco de su propia acción.
    Echo,
    /// Se pasó del tope por minuto; `first` si es la primera vez en este minuto.
    TooMany { first: bool },
}

#[derive(Default)]
struct Guard {
    last_end: Option<Instant>,
    /// Cuándo se aceptaron los últimos eventos (el último minuto).
    accepted: VecDeque<Instant>,
    tripped_at: Option<Instant>,
}

impl Guard {
    fn admit(&mut self, now: Instant) -> Admit {
        if self.last_end.is_some_and(|end| now.saturating_duration_since(end) < ECHO) {
            return Admit::Echo;
        }
        let minute = Duration::from_secs(60);
        while self.accepted.front().is_some_and(|oldest| now.saturating_duration_since(*oldest) >= minute) {
            self.accepted.pop_front();
        }
        if self.accepted.len() >= MAX_PER_MINUTE {
            let first = self.tripped_at.map_or(true, |at| now.saturating_duration_since(at) >= minute);
            if first {
                self.tripped_at = Some(now);
            }
            return Admit::TooMany { first };
        }
        self.accepted.push_back(now);
        Admit::Go
    }

    fn finished(&mut self, now: Instant) {
        self.last_end = Some(now);
    }
}

// --- El motor ----------------------------------------------------------------------------------

#[derive(Default)]
struct RuleState {
    guard: Guard,
    running: bool,
    queue: VecDeque<Event>,
}

static STATES: Mutex<Option<HashMap<String, RuleState>>> = Mutex::new(None);

fn with_states<R>(f: impl FnOnce(&mut HashMap<String, RuleState>) -> R) -> R {
    let mut guard = STATES.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

thread_local! {
    /// La regla cuya acción corre en este hilo: lo que emita durante ella no la vuelve a disparar.
    static CAUSE: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn current_cause() -> Option<String> {
    CAUSE.with(|cause| cause.borrow().clone())
}

struct CauseGuard;

impl CauseGuard {
    fn enter(rule_id: &str) -> Self {
        CAUSE.with(|cause| *cause.borrow_mut() = Some(rule_id.to_string()));
        CauseGuard
    }
}

impl Drop for CauseGuard {
    fn drop(&mut self) {
        CAUSE.with(|cause| *cause.borrow_mut() = None);
    }
}

/// Reparte un evento a las reglas activas que lo escuchan (corre en el hilo de `events`).
pub fn dispatch(event: &Event) {
    for rule in list().into_iter().filter(|rule| rule.enabled && rule.when == event.name) {
        if event.cause.as_deref() == Some(rule.id.as_str()) || !matches_filter(&rule.filter, &event.payload) {
            continue;
        }
        enqueue(rule, event.clone());
    }
}

fn enqueue(rule: Rule, event: Event) {
    let now = Instant::now();
    let start_worker = with_states(|states| {
        let state = states.entry(rule.id.clone()).or_default();
        match state.guard.admit(now) {
            Admit::Go => {}
            Admit::Echo => {
                tracing::debug!(regla = %rule.id, "automatizaciones: se ignora el eco de la propia acción");
                return Err(false);
            }
            Admit::TooMany { first } => return Err(first),
        }
        if state.queue.len() >= QUEUE_MAX {
            return Err(false);
        }
        state.queue.push_back(event);
        let start = !state.running;
        state.running = true;
        Ok(start)
    });
    match start_worker {
        Ok(true) => {
            let id = rule.id.clone();
            if let Err(error) = std::thread::Builder::new().name("atic-automation".into()).spawn(move || work(&id)) {
                tracing::warn!(%error, "automatizaciones: no se pudo iniciar el hilo de la regla");
                with_states(|states| states.entry(rule.id.clone()).or_default().running = false);
            }
        }
        Ok(false) => {}
        Err(true) => notify(
            crate::i18n::t("pill.automations.limitTitle"),
            &crate::i18n::tf("pill.automations.limitBody", &[("name", &rule.name)]),
            false,
        ),
        Err(false) => {}
    }
}

/// Atiende la cola de una regla, un evento a la vez, hasta vaciarla.
fn work(rule_id: &str) {
    loop {
        let next = with_states(|states| {
            let state = states.entry(rule_id.to_string()).or_default();
            let event = state.queue.pop_front();
            if event.is_none() {
                state.running = false;
            }
            event
        });
        let Some(event) = next else { return };
        // La regla pudo cambiar o apagarse mientras esperaba.
        if let Some(rule) = list().into_iter().find(|rule| rule.id == rule_id && rule.enabled) {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_once(&rule, &event)));
            if ran.is_err() {
                record(&rule, Err("la automatización falló de forma inesperada".to_string()));
            }
            with_states(|states| states.entry(rule_id.to_string()).or_default().guard.finished(Instant::now()));
        }
    }
}

fn run_once(rule: &Rule, event: &Event) {
    let input = render(&rule.then.input, event.name, &event.payload);
    let outcome = {
        let _cause = CauseGuard::enter(&rule.id);
        crate::actions::run(&rule.then.action, input, &Requester::Tool("automations"))
    };
    record(rule, outcome.map(|_| ()).map_err(|fault| fault.message));
}

// --- Resultados -------------------------------------------------------------------------------

/// Cómo le fue a una regla la última vez que corrió.
#[derive(Clone, Debug, PartialEq)]
pub struct RunNote {
    pub at_ms: i64,
    pub ok: bool,
    /// El motivo, si falló.
    pub message: String,
}

static NOTES: Mutex<Option<HashMap<String, RunNote>>> = Mutex::new(None);

pub fn last_runs() -> HashMap<String, RunNote> {
    NOTES.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

/// Anota el resultado y, si falló, lo avisa.
fn record(rule: &Rule, outcome: Result<(), String>) {
    let note = match &outcome {
        Ok(()) => RunNote { at_ms: now_ms(), ok: true, message: String::new() },
        Err(message) => RunNote { at_ms: now_ms(), ok: false, message: message.clone() },
    };
    NOTES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(rule.id.clone(), note);
    VERSION.fetch_add(1, Ordering::Relaxed);
    if let Err(message) = outcome {
        tracing::warn!(regla = %rule.id, accion = %rule.then.action, error = %message, "automatizaciones: la regla falló");
        notify(
            crate::i18n::t("pill.automations.failedTitle"),
            &crate::i18n::tf("pill.automations.failedBody", &[("name", &rule.name), ("error", &message)]),
            true,
        );
    }
}

fn notify(title: &str, body: &str, error: bool) {
    #[cfg(any(windows, target_os = "macos"))]
    crate::platform::tray_icon::notify(title, body, error, None);
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (title, body, error);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(when: &str, action: &str, input: Value) -> Rule {
        Rule {
            id: "r1".into(),
            name: "Una regla".into(),
            enabled: true,
            when: when.into(),
            filter: BTreeMap::new(),
            then: Then { action: action.into(), input },
        }
    }

    fn known(id: &str) -> bool {
        matches!(id, "phone.send_text" | "tasks.add")
    }

    #[test]
    fn las_plantillas_se_llenan_con_el_payload() {
        let payload = json!({ "title": "Planificación", "summary": "Se acordó X", "n": 3 });
        assert_eq!(render_text("{{payload.title}}: {{ payload.summary }}", "meeting.summarized", &payload), "Planificación: Se acordó X");
        assert_eq!(render_text("evento {{event}}", "capture.saved", &payload), "evento capture.saved");
        // Un campo que no existe, o algo que no es del payload, queda vacío.
        assert_eq!(render_text("[{{payload.nada}}][{{otra}}]", "x", &payload), "[][]");
        // Lo que no es texto se escribe como JSON.
        assert_eq!(render_text("{{payload.n}}", "x", &payload), "3");
        // Una llave sin cerrar queda tal cual.
        assert_eq!(render_text("hola {{payload.title", "x", &payload), "hola {{payload.title");
        assert_eq!(render_text("sin plantillas", "x", &payload), "sin plantillas");
    }

    #[test]
    fn lo_reemplazado_no_se_vuelve_a_expandir() {
        let payload = json!({ "text": "{{payload.secret}}", "secret": "no debe salir" });
        assert_eq!(render_text("{{payload.text}}", "x", &payload), "{{payload.secret}}");
    }

    #[test]
    fn render_recorre_objetos_y_listas() {
        let payload = json!({ "path": "/tmp/a.png" });
        let template = json!({ "path": "{{payload.path}}", "tags": ["x", "{{payload.path}}"], "n": 2, "ok": true, "nada": null });
        assert_eq!(
            render(&template, "capture.saved", &payload),
            json!({ "path": "/tmp/a.png", "tags": ["x", "/tmp/a.png"], "n": 2, "ok": true, "nada": null })
        );
    }

    #[test]
    fn el_filtro_pide_que_cada_campo_contenga_su_texto() {
        let payload = json!({ "app": "WhatsApp", "text": "Llegó el Código de verificación" });
        let filter = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        assert!(matches_filter(&BTreeMap::new(), &payload));
        assert!(matches_filter(&filter(&[("text", "código")]), &payload));
        assert!(matches_filter(&filter(&[("text", "verificación"), ("app", "whats")]), &payload));
        assert!(!matches_filter(&filter(&[("text", "factura")]), &payload));
        assert!(!matches_filter(&filter(&[("text", "código"), ("app", "telegram")]), &payload));
        // Un campo que el evento no trae no calza.
        assert!(!matches_filter(&filter(&[("device", "x")]), &payload));
    }

    #[test]
    fn valida_el_evento_el_filtro_la_accion_y_las_plantillas() {
        let ok = rule("meeting.summarized", "phone.send_text", json!({ "text": "{{payload.summary}}" }));
        assert!(validate(&ok, &known).is_ok());

        let mut bad = ok.clone();
        bad.name = "  ".into();
        assert!(validate(&bad, &known).is_err());
        bad.name = "x".repeat(NAME_MAX + 1);
        assert!(validate(&bad, &known).is_err());

        assert!(validate(&rule("no.existe", "phone.send_text", json!({})), &known).is_err());
        assert!(validate(&rule("meeting.summarized", "no.existe", json!({})), &known).is_err());
        assert!(validate(&rule("meeting.summarized", "phone.send_text", json!("texto")), &known).is_err());
        // Plantillas con un campo que el evento no trae.
        assert!(validate(&rule("meeting.summarized", "phone.send_text", json!({ "text": "{{payload.texto}}" })), &known).is_err());
        assert!(validate(&rule("capture.saved", "phone.send_text", json!({ "text": "{{payload.summary}}" })), &known).is_err());
        assert!(validate(&rule("capture.saved", "phone.send_text", json!({ "text": "{{event}} {{payload.path}}" })), &known).is_ok());

        let mut with_filter = ok.clone();
        with_filter.filter.insert("summary".into(), "plazo".into());
        assert!(validate(&with_filter, &known).is_ok());
        with_filter.filter.insert("texto".into(), "plazo".into());
        assert!(validate(&with_filter, &known).is_err());
        with_filter.filter.remove("texto");
        with_filter.filter.insert("title".into(), "  ".into());
        assert!(validate(&with_filter, &known).is_err());
    }

    #[test]
    fn una_regla_no_puede_manejar_automatizaciones() {
        let all = |_: &str| true;
        assert!(validate(&rule("capture.saved", "automations.remove", json!({})), &all).is_err());
    }

    #[test]
    fn las_recetas_son_reglas_validas() {
        let ok = |new: NewRule| {
            let rule = Rule {
                id: "r".into(),
                name: new.name,
                enabled: true,
                when: new.when,
                filter: new.filter,
                then: Then { action: new.action, input: new.input },
            };
            validate(&rule, &|id| matches!(id, "phone.send_text" | "phone.send_file" | "tasks.add"))
        };
        assert_eq!(ok(recipe_meeting_to_phone("a")), Ok(()));
        assert_eq!(ok(recipe_capture_to_phone("b")), Ok(()));
        assert_eq!(ok(recipe_notice_to_task("c", "urgente")), Ok(()));
        assert_eq!(recipe_notice_to_task("c", " urgente ").filter["text"], "urgente");
    }

    #[test]
    fn el_archivo_se_escribe_y_se_lee_igual() {
        let dir = std::env::temp_dir().join(format!("atic-automations-{}-{}", std::process::id(), now_ms()));
        let path = dir.join("automations.json");
        // Sin archivo, ninguna regla.
        assert_eq!(read_rules(&path), Ok(Vec::new()));

        let mut first = rule("phone.notice", "tasks.add", json!({ "text": "{{payload.title}}" }));
        first.filter.insert("text".into(), "urgente".into());
        let mut second = rule("capture.saved", "phone.send_text", json!({}));
        second.id = "r2".into();
        second.enabled = false;
        write_rules(&path, &[first.clone(), second.clone()]).unwrap();
        assert_eq!(read_rules(&path), Ok(vec![first, second]));

        // Un archivo vacío o con espacios es una lista vacía; uno roto, un error.
        std::fs::write(&path, "  \n").unwrap();
        assert_eq!(read_rules(&path), Ok(Vec::new()));
        std::fs::write(&path, "{ no es json").unwrap();
        assert!(read_rules(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn una_regla_sin_estado_ni_filtro_se_lee_con_sus_valores_por_defecto() {
        let rules: Vec<Rule> = serde_json::from_str(r#"[{"id":"x","name":"N","when":"capture.saved","then":{"action":"phone.send_file"}}]"#).unwrap();
        assert!(rules[0].enabled);
        assert!(rules[0].filter.is_empty());
        assert_eq!(rules[0].then.input, json!({}));
    }

    #[test]
    fn el_anti_bucle_ignora_el_eco_y_corta_el_exceso() {
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut guard = Guard::default();
        assert_eq!(guard.admit(at(0)), Admit::Go);
        guard.finished(at(1));
        // Menos de 2 s tras terminar: es el eco de su propia acción.
        assert_eq!(guard.admit(at(2)), Admit::Echo);
        // Pasada la ventana, vuelve a reaccionar.
        assert_eq!(guard.admit(at(4)), Admit::Go);
    }

    #[test]
    fn el_tope_por_minuto_avisa_una_vez_y_se_libera() {
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut guard = Guard::default();
        for _ in 0..MAX_PER_MINUTE {
            assert_eq!(guard.admit(at(10)), Admit::Go);
        }
        assert_eq!(guard.admit(at(11)), Admit::TooMany { first: true });
        assert_eq!(guard.admit(at(12)), Admit::TooMany { first: false });
        // Un minuto después de los primeros, hay lugar otra vez.
        assert_eq!(guard.admit(at(71)), Admit::Go);
    }

    #[test]
    fn los_ids_nuevos_no_se_repiten() {
        let ids: std::collections::HashSet<String> = (0..100).map(|_| new_id()).collect();
        assert_eq!(ids.len(), 100);
    }

    #[test]
    fn la_causa_vive_solo_durante_la_accion() {
        assert_eq!(current_cause(), None);
        {
            let _cause = CauseGuard::enter("r1");
            assert_eq!(current_cause().as_deref(), Some("r1"));
        }
        assert_eq!(current_cause(), None);
    }
}
