//! «Por probar»: lo que un agente terminó y solo la persona puede comprobar. El agente lo
//! anota con `atic_request_test`; aquí van los límites, la lista (lo más nuevo primero) y su
//! guardado en `code-to-test.json`. Sin `gpui`: lo dibuja `to_test_panel`.
//!
//! El texto lo escribe el agente y no es de fiar: se limpia al entrar, se muestra como
//! texto plano y el comando solo se copia, nunca se ejecuta.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

const FILE: &str = "code-to-test.json";

const MAX_TITLE: usize = 120;
const MAX_STEPS: usize = 8;
const MAX_STEP: usize = 400;
const MAX_EXPECTED: usize = 600;
const MAX_COMMAND: usize = 500;
/// Como mucho estas por conversación y en total: se olvidan las más viejas.
const MAX_PER_CHAT: usize = 20;
const MAX_ITEMS: usize = 100;

/// Lo que pide el agente en `/v1/request-test`.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub title: String,
    pub steps: Vec<String>,
    pub expected: Option<String>,
    pub command: Option<String>,
}

/// La conversación que lo pidió, según Atic (no la declara el agente).
#[derive(Clone, Debug, Default)]
pub struct Origin {
    /// Su clave en esta ejecución.
    pub chat: String,
    /// Su sesión en el agente, para retomarla cuando la clave ya no vale.
    pub session: Option<String>,
    /// El CLI del agente ACP (`None` es Claude).
    pub agent: Option<String>,
    pub workspace: u64,
    pub cwd: PathBuf,
    pub chat_title: String,
    /// El nombre del proyecto al anotarlo (vacío si va suelta).
    pub project: String,
}

/// Una entrada de la lista.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub id: String,
    pub chat: String,
    pub session: Option<String>,
    pub agent: Option<String>,
    pub workspace: u64,
    pub cwd: PathBuf,
    pub chat_title: String,
    pub project: String,
    pub title: String,
    pub steps: Vec<String>,
    pub expected: Option<String>,
    pub command: Option<String>,
    /// Cuándo se anotó o se actualizó, en milisegundos desde 1970.
    pub updated_ms: u64,
}

/// Lo que pasó al anotar.
#[derive(Debug, PartialEq)]
pub struct Registered {
    pub id: String,
    /// Ya estaba (mismo título, misma conversación) y se puso al día.
    pub updated: bool,
    /// Los títulos que salieron por el tope.
    pub dropped: Vec<String>,
}

/// Los que cambian el orden en que se lee un texto sin verse.
fn reorders(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Una sola línea, sin controles ni espacios repetidos.
fn line(text: &str) -> String {
    let plain: String = text.chars().filter(|c| !reorders(*c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Como [`line`], conservando los saltos de línea.
fn block(text: &str) -> String {
    text.lines().map(line).collect::<Vec<_>>().join("\n").trim().to_string()
}

fn within(text: &str, max: usize, what: &str) -> Result<(), String> {
    let length = text.chars().count();
    if length > max {
        return Err(format!("{what} tiene {length} caracteres y el máximo son {max}: acórtalo"));
    }
    Ok(())
}

/// Limpia el pedido y revisa sus largos. El error lo lee el agente.
pub fn validate(request: Request) -> Result<Request, String> {
    let title = line(&request.title);
    if title.is_empty() {
        return Err("`title` no puede ir vacío".into());
    }
    within(&title, MAX_TITLE, "`title`")?;
    let steps: Vec<String> = request.steps.iter().map(|step| line(step)).filter(|step| !step.is_empty()).collect();
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(format!("`steps` lleva de 1 a {MAX_STEPS} pasos (llegaron {})", steps.len()));
    }
    for step in &steps {
        within(step, MAX_STEP, "un paso de `steps`")?;
    }
    let expected = request.expected.as_deref().map(block).filter(|text| !text.is_empty());
    if let Some(expected) = &expected {
        within(expected, MAX_EXPECTED, "`expected`")?;
    }
    let command = request.command.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string);
    if let Some(command) = &command {
        // No se corrige: lo que se copia tiene que ser lo que se ve. Un salto de línea,
        // además, lo ejecutaría al pegarlo en la terminal.
        if command.chars().any(|c| c.is_control() || reorders(c)) {
            return Err("`command` va en una sola línea y sin caracteres de control".into());
        }
        within(command, MAX_COMMAND, "`command`")?;
    }
    Ok(Request { title, steps, expected, command })
}

/// ¿La anotó esa conversación? Por su clave o, tras reiniciar Atic, por su sesión.
fn same_chat(item: &Item, origin: &Origin) -> bool {
    item.chat == origin.chat || (item.session.is_some() && item.session == origin.session)
}

/// Anota un pedido ya validado: el mismo título desde la misma conversación pone al día la
/// entrada, que vuelve arriba.
pub fn register(items: &mut Vec<Item>, request: Request, origin: Origin, now_ms: u64) -> Registered {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let title = request.title.to_lowercase();
    let old = items.iter().position(|item| same_chat(item, &origin) && item.title.to_lowercase() == title);
    let updated = old.is_some();
    let id = match old {
        Some(at) => items.remove(at).id,
        None => format!("t{now_ms:x}-{}", SEQ.fetch_add(1, Ordering::Relaxed)),
    };
    let item = Item {
        id: id.clone(),
        chat: origin.chat.clone(),
        session: origin.session.clone(),
        agent: origin.agent.clone(),
        workspace: origin.workspace,
        cwd: origin.cwd.clone(),
        chat_title: origin.chat_title.clone(),
        project: origin.project.clone(),
        title: request.title,
        steps: request.steps,
        expected: request.expected,
        command: request.command,
        updated_ms: now_ms,
    };
    items.insert(0, item);
    let mut dropped = Vec::new();
    while items.iter().filter(|item| same_chat(item, &origin)).count() > MAX_PER_CHAT {
        let Some(at) = items.iter().rposition(|item| same_chat(item, &origin)) else { break };
        dropped.push(items.remove(at).title);
    }
    while items.len() > MAX_ITEMS {
        dropped.extend(items.pop().map(|item| item.title));
    }
    Registered { id, updated, dropped }
}

/// Saca la entrada `id` y la devuelve, para deshacerlo.
pub fn take(items: &mut Vec<Item>, id: &str) -> Option<Item> {
    let at = items.iter().position(|item| item.id == id)?;
    Some(items.remove(at))
}

/// «Deshacer»: la vuelve a su lugar por fecha. Si entre medio la anotaron otra vez, gana la nueva.
pub fn restore(items: &mut Vec<Item>, item: Item) {
    let title = item.title.to_lowercase();
    if items.iter().any(|other| other.id == item.id || (other.chat == item.chat && other.title.to_lowercase() == title)) {
        return;
    }
    let at = items.iter().position(|other| other.updated_ms < item.updated_ms).unwrap_or(items.len());
    items.insert(at, item);
    items.truncate(MAX_ITEMS);
}

/// La lista a la vista tras una operación. `rev` crece con cada lectura o cambio: una
/// respuesta que llega tarde no pisa a una más nueva.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub rev: u64,
    pub items: Vec<Item>,
    /// El archivo estaba dañado al leerlo: dónde quedó su copia.
    pub broken: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    /// Solo cuando no se escribe (ventana de capturas): lo cambiado en esta ejecución.
    unsaved: Option<Vec<Item>>,
    /// El orden de las lecturas y cambios: la respuesta más nueva lleva el mayor.
    rev: u64,
    broken: Option<PathBuf>,
}

/// El archivo. Todo pasa por aquí, en orden; es disco: nunca en el hilo de la interfaz.
pub struct Store {
    path: Option<PathBuf>,
    /// En falso no escribe nada.
    writes: bool,
    state: Mutex<State>,
}

impl Store {
    pub fn new(path: Option<PathBuf>) -> Self {
        // Una ventana abierta para capturas no guarda nada (como `acp_sessions`).
        Self { path, writes: std::env::var_os("CODE_OPEN").is_none(), state: Mutex::default() }
    }

    /// Lee el archivo cada vez: otra Atic abierta (la instalada y la de desarrollo) escribe en
    /// el mismo. Uno dañado se copia al lado antes de partir de cero; si no se puede leer o
    /// copiar, falla (y no se escribe encima).
    fn load(&self, state: &mut State) -> Result<Vec<Item>, String> {
        if let Some(items) = &state.unsaved {
            return Ok(items.clone());
        }
        let path = self.path.as_deref().ok_or("no hay carpeta de datos donde guardar")?;
        let items = match std::fs::read(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(format!("no se pudo leer {}: {error}", path.display())),
            Ok(bytes) => match serde_json::from_slice::<Vec<Item>>(&bytes) {
                Ok(items) => items,
                Err(error) => {
                    let copy = atic_core::keep_broken(path).ok_or_else(|| format!("{} está dañado y no se pudo copiar: {error}", path.display()))?;
                    if state.broken.as_ref() != Some(&copy) {
                        tracing::warn!(%error, copia = %copy.display(), "atic code: la lista «Por probar» estaba dañada");
                        state.broken = Some(copy);
                    }
                    Vec::new()
                }
            },
        };
        Ok(items)
    }

    fn view(state: &State, items: Vec<Item>) -> Snapshot {
        Snapshot { rev: state.rev, items, broken: state.broken.clone() }
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let items = self.load(&mut state)?;
        state.rev += 1;
        Ok(Self::view(&state, items))
    }

    /// Cambia la lista y la guarda. Si no se puede guardar, queda como estaba.
    pub fn update<R>(&self, change: impl FnOnce(&mut Vec<Item>) -> R) -> Result<(Snapshot, R), String> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items = self.load(&mut state)?;
        let result = change(&mut items);
        if self.writes {
            self.save(&items)?;
        } else {
            state.unsaved = Some(items.clone());
        }
        state.rev += 1;
        Ok((Self::view(&state, items), result))
    }

    fn save(&self, items: &[Item]) -> Result<(), String> {
        let path: &Path = self.path.as_deref().ok_or("no hay carpeta de datos donde guardar")?;
        let text = serde_json::to_string(items).map_err(|error| error.to_string())?;
        atic_core::write_atomic_str(path, &text).map_err(|error| format!("no se pudo guardar {}: {error}", path.display()))
    }
}

/// La lista de esta instalación.
pub fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| Store::new(crate::paths::file(FILE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(title: &str) -> Request {
        Request { title: title.into(), steps: vec!["Abre la ventana".into()], ..Default::default() }
    }

    fn origin(chat: &str, session: Option<&str>) -> Origin {
        Origin { chat: chat.into(), session: session.map(str::to_string), ..Default::default() }
    }

    fn folder() -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("atic-to-test-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn se_limpia_y_se_acota_lo_que_manda_el_agente() {
        let clean = validate(Request {
            title: "  Arrastrar\n una \u{202E}ficha ".into(),
            steps: vec!["uno".into(), "  ".into(), "dos\ttres".into()],
            expected: Some(" queda\nfija ".into()),
            command: Some("  cargo run  ".into()),
        })
        .unwrap();
        assert_eq!(clean.title, "Arrastrar una ficha");
        assert_eq!(clean.steps, ["uno", "dos tres"]);
        assert_eq!(clean.expected.as_deref(), Some("queda\nfija"));
        assert_eq!(clean.command.as_deref(), Some("cargo run"));

        assert!(validate(request(" ")).is_err());
        assert!(validate(request(&"a".repeat(MAX_TITLE + 1))).is_err());
        assert!(validate(request(&"ñ".repeat(MAX_TITLE))).is_ok(), "se cuentan caracteres, no bytes");
        assert!(validate(Request { steps: Vec::new(), ..request("t") }).is_err());
        assert!(validate(Request { steps: vec!["p".into(); MAX_STEPS + 1], ..request("t") }).is_err());
        assert!(validate(Request { steps: vec!["p".repeat(MAX_STEP + 1)], ..request("t") }).is_err());
        assert!(validate(Request { expected: Some("e".repeat(MAX_EXPECTED + 1)), ..request("t") }).is_err());
        assert!(validate(Request { command: Some("c".repeat(MAX_COMMAND + 1)), ..request("t") }).is_err());
        assert!(validate(Request { command: Some("ls\nrm -rf x".into()), ..request("t") }).is_err());
    }

    #[test]
    fn el_mismo_titulo_de_la_misma_conversacion_actualiza() {
        let mut items = Vec::new();
        let first = register(&mut items, request("Arrastre"), origin("c1", Some("s1")), 10);
        register(&mut items, request("Otra cosa"), origin("c1", Some("s1")), 20);
        let again = register(&mut items, Request { steps: vec!["nuevo".into()], ..request("arrastre") }, origin("c1", Some("s1")), 30);
        assert!(again.updated && !first.updated);
        assert_eq!(again.id, first.id);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].steps[0].as_str(), items[0].updated_ms), ("nuevo", 30));
        // Tras reiniciar, la misma sesión vuelve con otra clave.
        assert!(register(&mut items, request("Arrastre"), origin("c9", Some("s1")), 40).updated);
        // Otra conversación con el mismo título es otra entrada, y sin sesión no se confunden.
        assert!(!register(&mut items, request("Arrastre"), origin("c2", None), 50).updated);
        assert!(!register(&mut items, request("Arrastre"), origin("c3", None), 60).updated);
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn el_tope_olvida_las_mas_viejas() {
        let mut items = Vec::new();
        register(&mut items, request("ajena"), origin("otra", None), 1);
        let mut dropped = Vec::new();
        for n in 0..=MAX_PER_CHAT {
            dropped = register(&mut items, request(&format!("p{n}")), origin("c1", None), 10 + n as u64).dropped;
        }
        assert_eq!(dropped, ["p0"]);
        assert!(items.iter().any(|item| item.title == "ajena"), "una conversación no echa lo de otra");
        for n in 0..MAX_ITEMS {
            register(&mut items, request("t"), origin(&format!("x{n}"), None), 100 + n as u64);
        }
        assert_eq!(items.len(), MAX_ITEMS);
        assert!(!items.iter().any(|item| item.title == "ajena"));
    }

    #[test]
    fn deshacer_la_vuelve_a_su_lugar_sin_duplicar() {
        let mut items = Vec::new();
        for (at, title) in [(10, "a"), (20, "b"), (30, "c")] {
            register(&mut items, request(title), origin("c1", None), at);
        }
        let id = items[1].id.clone();
        let gone = take(&mut items, &id).unwrap();
        assert!(take(&mut items, &id).is_none());
        restore(&mut items, gone.clone());
        assert_eq!(items.iter().map(|item| item.title.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
        take(&mut items, &id);
        register(&mut items, request("B"), origin("c1", None), 40);
        restore(&mut items, gone);
        assert_eq!(items.len(), 3, "la anotada de nuevo gana");
    }

    #[test]
    fn sobrevive_a_cerrar_la_app() {
        let path = folder().join(FILE);
        let store = Store::new(Some(path.clone()));
        let before = store.snapshot().unwrap();
        assert!(before.items.is_empty());
        let (after, _) = store.update(|items| register(items, request("Arrastre"), origin("c1", Some("s1")), 10)).unwrap();
        assert!(after.rev > before.rev);
        let again = Store::new(Some(path)).snapshot().unwrap();
        assert_eq!(again.items, after.items);
    }

    #[test]
    fn dos_atic_abiertas_no_se_pisan() {
        let path = folder().join(FILE);
        let (a, b) = (Store::new(Some(path.clone())), Store::new(Some(path.clone())));
        assert!(a.snapshot().unwrap().items.is_empty());
        b.update(|items| register(items, request("De B"), origin("c1", None), 10)).unwrap();
        assert_eq!(a.snapshot().unwrap().items.len(), 1);
        b.update(|items| register(items, request("Otra de B"), origin("c1", None), 20)).unwrap();
        a.update(|items| register(items, request("De A"), origin("c2", None), 30)).unwrap();
        let saved = Store::new(Some(path)).snapshot().unwrap().items;
        assert_eq!(saved.iter().map(|item| item.title.as_str()).collect::<Vec<_>>(), ["De A", "Otra de B", "De B"]);
    }

    #[test]
    fn sin_escribir_lo_cambiado_se_sigue_viendo() {
        let path = folder().join(FILE);
        let store = Store { writes: false, ..Store::new(Some(path.clone())) };
        store.update(|items| register(items, request("Arrastre"), origin("c1", None), 10)).unwrap();
        assert_eq!(store.snapshot().unwrap().items.len(), 1);
        assert!(!path.exists());
    }

    #[test]
    fn un_archivo_roto_se_aparta_antes_de_escribir_encima() {
        let dir = folder();
        let path = dir.join(FILE);
        std::fs::write(&path, "[{\"title\":").unwrap();
        let store = Store::new(Some(path.clone()));
        let read = store.snapshot().unwrap();
        assert!(read.items.is_empty());
        let copy = read.broken.expect("queda una copia");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "[{\"title\":");
        store.update(|items| register(items, request("Nueva"), origin("c1", None), 1)).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "[{\"title\":");
        assert_eq!(Store::new(Some(path)).snapshot().unwrap().items.len(), 1);
    }

    #[test]
    fn sin_poder_leerlo_no_se_escribe() {
        // Una carpeta donde va el archivo: ni se lee ni se pisa.
        let path = folder().join(FILE);
        std::fs::create_dir_all(&path).unwrap();
        let store = Store::new(Some(path.clone()));
        assert!(store.snapshot().is_err());
        assert!(store.update(|items| items.clear()).is_err());
        assert!(path.is_dir());
    }
}
