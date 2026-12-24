//! Las delegaciones en disco (`code-delegations.json`): quién es hijo de quién, para que no se
//! pierdan al pasar de un Atic a otro (la instalada y la de desarrollo) ni al reiniciar. Sin
//! esto la relación vivía solo en la memoria del proceso del agente de la app que las lanzó.
//!
//! El archivo lo comparten las dos apps: todo cambio se hace con un candado
//! (`code-delegations.lock`), se escribe entero y de una vez, y uno dañado se aparta. Guarda lo
//! mismo que el `tag` del proceso del agente (`Delegation::to_tag`), sin tokens ni secretos.
//!
//! Aquí van las reglas (sin `gpui`): quién atiende cada hijo y quién entrega su resultado, una
//! sola vez. El pegamento con la ventana es `recover.rs`.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, OnceLock};

use futures::channel::oneshot;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const FILE: &str = "code-delegations.json";
const LOCK: &str = "code-delegations.lock";
/// Donde el proceso del agente marca qué sesión de Claude tiene abierta (`sidecar/owners.mjs`).
const OWNERS: &str = "session-owners";

/// Como mucho estas entradas: se olvidan las más viejas que ya terminaron.
const MAX_ENTRIES: usize = 200;
/// Las que no se tocan hace un mes se olvidan.
const MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Antes de dar por borrada una sesión sin archivo: la recién abierta todavía no lo escribe.
pub const GONE_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// Un Atic con ventana de Atic Code: su proceso y el de su agente (0 si aún no se sabe).
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct App {
    pub pid: u32,
    pub daemon: u32,
}

/// Un subagente, por su sesión.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Entry {
    pub session: String,
    /// El CLI del agente ACP (`None` es Claude).
    pub cli: Option<String>,
    /// Su clave cuando se anotó: con ella lo conoce quien lo delegó.
    pub key: String,
    pub title: String,
    pub cwd: PathBuf,
    pub workspace: u64,
    pub account: Option<String>,
    pub parent_session: String,
    pub parent_cli: Option<String>,
    /// `Delegation::to_tag`.
    pub delegation: Value,
    /// Hay un turno suyo en curso (o guardándose).
    pub working: bool,
    /// Qué turno es (`Delegation::turn`).
    pub turn: u64,
    /// El resultado de ese turno todavía no le llega a quien lo delegó.
    pub owed: bool,
    /// El proceso del Atic que lo atiende; 0 si quedó suelto.
    pub app: u32,
    /// El proceso de su agente ACP.
    pub agent_pid: Option<u32>,
    pub updated_ms: u64,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Disk {
    pub apps: Vec<App>,
    pub entries: Vec<Entry>,
}

/// Lo que se pregunta al sistema, aparte para probar las reglas sin procesos de verdad.
pub struct World<'a> {
    /// ¿Vive ese proceso?
    pub alive: &'a dyn Fn(u32) -> bool,
    /// El proceso del agente que tiene abierta esa sesión de Claude.
    pub mark: &'a dyn Fn(&str) -> Option<u32>,
}

/// Dónde está un subagente, visto desde un Atic que no lo tiene andando.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Trabaja en otro Atic (o en su proceso del agente): aquí no se toca.
    Busy,
    /// Terminó y otro Atic abierto lo atiende: se puede leer, el resultado lo entrega él.
    Theirs,
    /// Suelto: aquí se puede retomar y entregar lo que deba.
    Free,
}

pub fn standing(entry: &Entry, me: App, world: &World) -> Standing {
    if entry.app != 0 && entry.app != me.pid && (world.alive)(entry.app) {
        return if entry.working { Standing::Busy } else { Standing::Theirs };
    }
    if entry.working {
        // Su app se fue: puede seguir andando en el proceso del agente, que la sobrevive.
        let running = match entry.cli {
            None => (world.mark)(&entry.session),
            Some(_) => entry.agent_pid,
        };
        if running.is_some_and(|pid| (world.alive)(pid)) {
            return Standing::Busy;
        }
    }
    Standing::Free
}

/// ¿Le toca a este Atic escribirle a la conversación `session`? No, si la tiene abierta el
/// proceso del agente de otro Atic con ventana: el mensaje quedaría esperando aquí.
pub fn parent_free(session: &str, apps: &[App], me: App, world: &World) -> bool {
    let Some(daemon) = (world.mark)(session) else {
        return true;
    };
    daemon == me.daemon || !(world.alive)(daemon) || !apps.iter().any(|app| app.daemon == daemon && app.pid != me.pid && (world.alive)(app.pid))
}

/// ¿Le toca a este Atic cerrar o entregar ya el turno anotado? El resultado lo entrega quien
/// tenga libre a la conversación principal, aunque al hijo lo atienda otro Atic abierto: si
/// cedió la entrega y después volvió a anotarlo, sigue figurando como suyo (`claim` evita que
/// vaya dos veces).
pub fn due(entry: &Entry, standing: Standing, parent_free: bool) -> bool {
    standing != Standing::Busy && parent_free && (entry.owed || entry.working)
}

/// Anota o pone al día un subagente. No pisa lo que atiende otro Atic abierto, ni lo de un turno
/// posterior; y de un mismo turno no vuelve a deber un resultado ya entregado.
pub fn upsert(disk: &mut Disk, mut entry: Entry, world: &World) -> bool {
    // Un revisor no se anota ni se rearma: su carpeta es una copia temporal y entrega de otra
    // forma (`review.rs`).
    if super::review::review_of_cwd(&entry.cwd).is_some() {
        return false;
    }
    let Some(old) = disk.entries.iter_mut().find(|old| old.session == entry.session) else {
        disk.entries.push(entry);
        return true;
    };
    if old.turn > entry.turn {
        return false;
    }
    if old.turn == entry.turn {
        if old.app != 0 && old.app != entry.app && (world.alive)(old.app) {
            return false;
        }
        entry.owed = old.owed;
        // Sin cambios no se escribe (`updated_ms` cambia en cada anotación).
        let same = Entry { updated_ms: old.updated_ms, ..entry.clone() };
        if *old == same {
            return false;
        }
    }
    *old = entry;
    true
}

/// Quién entrega el resultado de un turno.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// Quien pregunta: queda dado por entregado.
    Deliver,
    /// Ya se entregó (o hay un turno posterior).
    Done,
    /// La conversación que lo delegó la tiene otro Atic: queda suelto para que lo entregue él.
    Elsewhere,
}

pub fn claim(disk: &mut Disk, session: &str, turn: u64, parent_session: &str, me: App, world: &World) -> Claim {
    let apps = disk.apps.clone();
    let Some(entry) = disk.entries.iter_mut().find(|entry| entry.session == session) else {
        // Sin anotar (un `tag` de antes): manda quien pregunta, como siempre.
        return Claim::Deliver;
    };
    if entry.turn > turn || (entry.turn == turn && !entry.owed) {
        return Claim::Done;
    }
    entry.turn = turn;
    if !parent_free(parent_session, &apps, me, world) {
        entry.owed = true;
        entry.app = 0;
        return Claim::Elsewhere;
    }
    entry.owed = false;
    Claim::Deliver
}

/// Nadie tiene que recibir ese turno (lo recibió quien esperaba, o lo cortaron).
pub fn settle(disk: &mut Disk, session: &str, turn: u64) {
    if let Some(entry) = disk.entries.iter_mut().find(|entry| entry.session == session && entry.turn <= turn) {
        entry.turn = turn;
        entry.owed = false;
    }
}

/// No se pudo entregar (la conversación que delegó no está abierta): se sigue debiendo y queda
/// para el Atic que la tenga.
pub fn unclaim(disk: &mut Disk, session: &str, turn: u64) {
    if let Some(entry) = disk.entries.iter_mut().find(|entry| entry.session == session && entry.turn == turn) {
        entry.owed = true;
        entry.app = 0;
    }
}

/// Este Atic cierra Atic Code: lo que atendía queda suelto.
pub fn release(disk: &mut Disk, pid: u32) {
    disk.apps.retain(|app| app.pid != pid);
    for entry in disk.entries.iter_mut().filter(|entry| entry.app == pid) {
        entry.app = 0;
    }
}

/// Se anota este Atic y se olvidan los que ya no están.
pub fn beat(disk: &mut Disk, me: App, world: &World) {
    disk.apps.retain(|app| app.pid != me.pid && (world.alive)(app.pid));
    disk.apps.push(me);
    disk.apps.sort_by_key(|app| app.pid);
}

/// Las que sobran por viejas o por el tope. Las que trabajan se conservan.
pub fn bound(disk: &mut Disk, now_ms: u64) {
    disk.entries.retain(|entry| entry.working || now_ms.saturating_sub(entry.updated_ms) <= MAX_AGE_MS);
    while disk.entries.len() > MAX_ENTRIES {
        let oldest = disk.entries.iter().enumerate().min_by_key(|(_, entry)| (entry.working, entry.updated_ms)).map(|(at, _)| at);
        let Some(at) = oldest else { break };
        disk.entries.remove(at);
    }
}

/// El archivo. Es disco: nunca en el hilo de la interfaz (`background`).
pub struct Store {
    /// La carpeta de datos, la misma para las dos apps.
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// El proceso del agente que tiene abierta la sesión `session`, según su marca.
    pub fn mark(&self, session: &str) -> Option<u32> {
        let name: String = session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
        let bytes = std::fs::read(self.dir.join(OWNERS).join(format!("{name}.json"))).ok()?;
        serde_json::from_slice::<Value>(&bytes).ok()?.get("pid")?.as_u64()?.try_into().ok()
    }

    /// Lee, cambia y guarda con el candado puesto. Un archivo dañado se copia al lado antes de
    /// partir de cero; si no se puede leer o copiar, no se escribe encima.
    pub fn update<R>(&self, change: impl FnOnce(&mut Disk) -> R) -> std::io::Result<R> {
        std::fs::create_dir_all(&self.dir)?;
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(self.dir.join(LOCK))?;
        lock.lock()?;
        let path = self.path();
        let old = Self::load(&path)?;
        let mut disk = old.clone();
        let result = change(&mut disk);
        if disk != old {
            let text = serde_json::to_string(&disk)?;
            atic_core::write_atomic_str(&path, &text)?;
        }
        Ok(result)
        // El candado se suelta al cerrar el archivo.
    }

    fn load(path: &Path) -> std::io::Result<Disk> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Disk::default()),
            Err(error) => return Err(error),
        };
        match serde_json::from_slice(&bytes) {
            Ok(disk) => Ok(disk),
            Err(error) => {
                let copy = atic_core::keep_broken(path).ok_or_else(|| std::io::Error::other(format!("está dañado y no se pudo copiar: {error}")))?;
                tracing::warn!(%error, copia = %copy.display(), "atic code: el registro de subagentes estaba dañado");
                Ok(Disk::default())
            }
        }
    }
}

/// Cambia el registro en su hilo, con lo que se sabe del sistema. `None` si no hay registro o
/// no se pudo leer o guardar: manda entonces lo que se sabía antes (el `tag`).
pub fn change<R: Send + 'static>(job: impl FnOnce(&mut Disk, &World) -> R + Send + 'static) -> oneshot::Receiver<Option<R>> {
    background(move |store| {
        let store = store?;
        let mark = |session: &str| store.mark(session);
        let world = World { alive: &alive, mark: &mark };
        store.update(|disk| job(disk, &world)).inspect_err(|error| tracing::warn!(%error, "atic code: no se pudo guardar el registro de subagentes")).ok()
    })
}

/// ¿Vive el proceso `pid`?
pub fn alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
        // SAFETY: la señal 0 no le manda nada: solo pregunta si existe.
        let there = unsafe { libc::kill(pid, 0) } == 0;
        there || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // Lo que contesta `GetExitCodeProcess` de uno que sigue andando.
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: el identificador se usa solo aquí y se cierra; `code` vive hasta el final.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let mut code = 0u32;
            let read = GetExitCodeProcess(process, &mut code);
            CloseHandle(process);
            read != 0 && code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
}

type Job = Box<dyn FnOnce(Option<&Store>) + Send>;

/// Corre `job` en el hilo del registro, en el orden en que se pidió, y devuelve lo que dé. Sin
/// carpeta de datos (o en una ventana para capturas) recibe `None`. Se puede soltar la
/// respuesta: el trabajo se hace igual.
pub fn background<R: Send + 'static>(job: impl FnOnce(Option<&Store>) -> R + Send + 'static) -> oneshot::Receiver<R> {
    static JOBS: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Job>();
        // Una ventana para capturas no anota nada, y las pruebas no tocan los datos de verdad.
        let writes = !cfg!(test) && std::env::var_os("CODE_OPEN").is_none();
        let dir = writes.then(|| atic_core::AppDirs::new().ok()).flatten().and_then(|dirs| dirs.hub_path().parent().map(Path::to_path_buf));
        let store = dir.map(Store::new);
        std::thread::Builder::new()
            .name("code-delegations".into())
            .spawn(move || {
                for job in receive {
                    job(store.as_ref());
                }
            })
            .ok()
            .map(|_| send)
    });
    let (answer, receiver) = oneshot::channel();
    if let Some(jobs) = jobs {
        let _ = jobs.send(Box::new(move |store| {
            let _ = answer.send(job(store));
        }));
    }
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const INSTALLED: App = App { pid: 10, daemon: 11 };
    const DEV: App = App { pid: 20, daemon: 21 };

    fn entry(session: &str, app: u32) -> Entry {
        Entry { session: session.into(), key: "c2".into(), parent_session: "madre".into(), turn: 100, owed: true, working: true, app, updated_ms: 1, ..Entry::default() }
    }

    /// Un sistema de mentira: los procesos vivos y las marcas de sesión.
    fn with_world<R>(alive: &[u32], marks: &[(&str, u32)], then: impl FnOnce(&World) -> R) -> R {
        let alive = |pid: u32| alive.contains(&pid);
        let mark = |session: &str| marks.iter().find(|(known, _)| *known == session).map(|(_, pid)| *pid);
        then(&World { alive: &alive, mark: &mark })
    }

    #[test]
    fn lo_de_otro_atic_abierto_no_se_toca() {
        with_world(&[10, 11, 20, 21], &[], |world| {
            let mut child = entry("hijo", INSTALLED.pid);
            assert_eq!(standing(&child, DEV, world), Standing::Busy);
            child.working = false;
            assert_eq!(standing(&child, DEV, world), Standing::Theirs);
        });
    }

    #[test]
    fn si_su_app_se_fue_sigue_ocupado_mientras_su_agente_lo_tenga() {
        with_world(&[11, 20, 21], &[("hijo", 11)], |world| {
            assert_eq!(standing(&entry("hijo", INSTALLED.pid), DEV, world), Standing::Busy);
        });
        // Su proceso del agente lo soltó (o se fue): queda libre.
        with_world(&[11, 20, 21], &[], |world| {
            assert_eq!(standing(&entry("hijo", INSTALLED.pid), DEV, world), Standing::Free);
        });
        with_world(&[20, 21], &[("hijo", 11)], |world| {
            assert_eq!(standing(&entry("hijo", INSTALLED.pid), DEV, world), Standing::Free);
        });
        // Un agente ACP no tiene marca: se mira su proceso.
        with_world(&[20, 21, 30], &[], |world| {
            let child = Entry { cli: Some("codex".into()), agent_pid: Some(30), ..entry("hijo", INSTALLED.pid) };
            assert_eq!(standing(&child, DEV, world), Standing::Busy);
        });
    }

    #[test]
    fn un_resultado_se_entrega_una_sola_vez() {
        with_world(&[10, 11, 20, 21], &[], |world| {
            let mut disk = Disk { apps: vec![INSTALLED, DEV], entries: vec![entry("hijo", INSTALLED.pid)] };
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", INSTALLED, world), Claim::Deliver);
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", DEV, world), Claim::Done);
            // Un turno nuevo vuelve a deber; el aviso atrasado del anterior no.
            assert!(upsert(&mut disk, Entry { turn: 200, ..entry("hijo", DEV.pid) }, world));
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", INSTALLED, world), Claim::Done);
            assert_eq!(claim(&mut disk, "hijo", 200, "madre", DEV, world), Claim::Deliver);
        });
    }

    #[test]
    fn anotar_de_nuevo_no_vuelve_a_deber_lo_entregado() {
        with_world(&[10, 20], &[], |world| {
            let mut disk = Disk { apps: vec![], entries: vec![entry("hijo", INSTALLED.pid)] };
            settle(&mut disk, "hijo", 100);
            assert!(upsert(&mut disk, Entry { working: false, ..entry("hijo", INSTALLED.pid) }, world));
            assert!(!disk.entries[0].owed);
            assert!(!upsert(&mut disk, Entry { working: false, updated_ms: 9, ..entry("hijo", INSTALLED.pid) }, world), "igual que antes: no se escribe");
        });
    }

    #[test]
    fn un_revisor_no_se_anota_como_hijo() {
        with_world(&[10], &[], |world| {
            let mut disk = Disk::default();
            let copy = super::super::review::copy_dir("r1").expect("carpeta de datos de prueba");
            assert!(!upsert(&mut disk, Entry { cwd: copy, ..entry("revisor", INSTALLED.pid) }, world));
            assert!(disk.entries.is_empty());
            assert!(upsert(&mut disk, Entry { cwd: PathBuf::from("/repo"), ..entry("hijo", INSTALLED.pid) }, world));
        });
    }

    #[test]
    fn la_madre_que_tiene_otro_atic_se_la_entrega_el() {
        // La conversación principal pasó a la de desarrollo; la instalada termina al hijo.
        with_world(&[10, 11, 20, 21], &[("madre", 21)], |world| {
            let mut disk = Disk { apps: vec![INSTALLED, DEV], entries: vec![entry("hijo", INSTALLED.pid)] };
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", INSTALLED, world), Claim::Elsewhere);
            assert_eq!((disk.entries[0].app, disk.entries[0].owed), (0, true));
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", DEV, world), Claim::Deliver);
        });
        // Si solo queda el proceso del agente de la que se cerró, le toca a quien está.
        with_world(&[11, 20, 21], &[("madre", 11)], |world| {
            assert!(parent_free("madre", &[INSTALLED, DEV], DEV, world));
        });
    }

    #[test]
    fn quien_cede_la_entrega_y_vuelve_a_anotar_no_la_bloquea() {
        with_world(&[10, 11, 20, 21], &[("madre", 21)], |world| {
            let mut disk = Disk { apps: vec![INSTALLED, DEV], entries: vec![entry("hijo", INSTALLED.pid)] };
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", INSTALLED, world), Claim::Elsewhere);
            upsert(&mut disk, Entry { working: false, owed: false, ..entry("hijo", INSTALLED.pid) }, world);
            let child = &disk.entries[0];
            assert!(child.owed, "sigue debiéndose");
            assert!(due(child, standing(child, DEV, world), parent_free("madre", &disk.apps, DEV, world)));
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", DEV, world), Claim::Deliver);
        });
    }

    #[test]
    fn sin_anotar_manda_el_tag() {
        with_world(&[], &[], |world| {
            assert_eq!(claim(&mut Disk::default(), "hijo", 0, "madre", DEV, world), Claim::Deliver);
        });
    }

    #[test]
    fn lo_que_no_se_pudo_entregar_queda_suelto() {
        with_world(&[10], &[], |world| {
            let mut disk = Disk { apps: vec![], entries: vec![entry("hijo", INSTALLED.pid)] };
            assert_eq!(claim(&mut disk, "hijo", 100, "madre", INSTALLED, world), Claim::Deliver);
            unclaim(&mut disk, "hijo", 100);
            assert_eq!((disk.entries[0].app, disk.entries[0].owed), (0, true));
        });
    }

    #[test]
    fn cerrar_atic_code_suelta_lo_suyo() {
        let mut disk = Disk { apps: vec![INSTALLED, DEV], entries: vec![entry("a", INSTALLED.pid), entry("b", DEV.pid)] };
        release(&mut disk, INSTALLED.pid);
        assert_eq!(disk.apps, vec![DEV]);
        assert_eq!((disk.entries[0].app, disk.entries[1].app), (0, DEV.pid));
    }

    #[test]
    fn el_archivo_queda_acotado() {
        let mut disk = Disk::default();
        for n in 0..(MAX_ENTRIES + 5) {
            disk.entries.push(Entry { session: format!("s{n}"), updated_ms: MAX_AGE_MS + n as u64, ..Entry::default() });
        }
        disk.entries.push(Entry { session: "vieja".into(), updated_ms: 0, ..Entry::default() });
        disk.entries.push(Entry { session: "trabajando".into(), working: true, ..Entry::default() });
        bound(&mut disk, MAX_AGE_MS + 1000);
        assert_eq!(disk.entries.len(), MAX_ENTRIES);
        assert!(disk.entries.iter().all(|entry| entry.session != "vieja" && entry.session != "s0"));
        assert!(disk.entries.iter().any(|entry| entry.session == "trabajando"));
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-delegaciones-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dos_escribiendo_a_la_vez_no_se_pisan() {
        let dir = temp("paralelo");
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let store = Store::new(dir);
                    for n in 0..10 {
                        store.update(|disk| disk.entries.push(Entry { session: format!("{writer}-{n}"), ..Entry::default() })).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_eq!(Store::new(dir.clone()).update(|disk| disk.entries.len()).unwrap(), 40);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn un_archivo_danado_se_aparta_y_las_marcas_se_leen() {
        let dir = temp("danado");
        let store = Store::new(dir.clone());
        std::fs::write(store.path(), "{ a medias").unwrap();
        store.update(|disk| disk.entries.push(entry("hijo", 1))).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(format!("{FILE}.invalido"))).unwrap(), "{ a medias");
        assert_eq!(store.update(|disk| disk.entries.len()).unwrap(), 1);
        std::fs::create_dir_all(dir.join(OWNERS)).unwrap();
        std::fs::write(dir.join(OWNERS).join("abc-1.json"), json!({ "pid": 77 }).to_string()).unwrap();
        assert_eq!(store.mark("abc-1"), Some(77));
        assert_eq!(store.mark("otra"), None);
        assert!(alive(std::process::id()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
