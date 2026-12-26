//! Las consolas abiertas: de quién son, quién las mira, lo que se les teclea y cómo se cierran.
//!
//! Hay una tarea por consola ([`pump`]) que duerme en los avisos del PTY. Sin nadie mirando, no
//! lee la pantalla: el primer aviso queda sin consumir y el PTY deja de avisar.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use atic_core::MutexExt;
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};

use super::super::{OpError, OpResult};
use super::input::{self, Input, Queue};
use super::process;
use super::screen::{self, Screen};
use crate::i18n::{t, tf};
use crate::kit::console::{Console, GridSize, Launch};

/// Cuántas puede tener abiertas cada celular.
pub const MAX_PER_DEVICE: usize = 6;
/// Sin que nadie la mire en este rato, se cierra sola.
const IDLE_MS: i64 = 12 * 60 * 60 * 1000;
const SWEEP_EVERY: Duration = Duration::from_secs(5 * 60);
/// Con más avisos que estos sin `terminal.ack`, se espera.
const MAX_UNACKED: u64 = 30;
/// El tamaño de una celda en píxeles (algunos programas lo preguntan).
const CELL: (u16, u16) = (8, 16);
/// Cuánto se espera a que un programa salga solo al cerrar su consola.
const GRACE: Duration = Duration::from_millis(800);
/// Cuántos `clientId` se recuerdan para no abrir dos veces.
const REMEMBERED: usize = 64;
/// Una página de historia, en bytes y en líneas.
const PAGE_BYTES: usize = 1 << 20;
const PAGE_LINES: usize = 1000;

/// Por dónde salen las pantallas: `(celular, cuerpo)`. `false` si no salió. Se llama con las
/// consolas tomadas: no puede volver a este módulo.
pub type Sink = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// Lo que hace falta para abrir una.
pub struct Open {
    pub device: String,
    pub client_id: String,
    pub folder: PathBuf,
    pub agent_id: Option<String>,
    pub project_id: Option<String>,
    pub launch: Launch,
    pub size: GridSize,
    /// El de [`Registry::generation`] de antes de revisar el permiso: si entretanto se cerró
    /// todo, la nueva no queda viva.
    pub generation: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Listed<'a> {
    id: &'a str,
    title: String,
    folder: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<&'a str>,
    running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    opened_at_ms: i64,
}

/// Lo que lleva mirada una consola.
struct Watch {
    /// El último `rev` que el celular dijo haber recibido.
    acked: u64,
    /// Lo último mandado, para mandar solo lo distinto.
    sent: Screen,
    sent_at: Instant,
    /// La respuesta de `terminal.watch` ya salió: un aviso antes llegaría con un `rev` de más.
    armed: bool,
}

struct Entry {
    device: String,
    console: Console,
    folder: PathBuf,
    agent_id: Option<String>,
    project_id: Option<String>,
    opened_at_ms: i64,
    seen_ms: i64,
    input: Queue,
    /// El `seq` que falta y por el que ya corre el plazo.
    gap: Option<u64>,
    /// Sube cuando las coordenadas dejan de valer (otro tamaño, historia borrada).
    epoch: u64,
    rev: u64,
    size: GridSize,
    history: usize,
    watch: Option<Watch>,
    poke: UnboundedSender<()>,
}

impl Entry {
    /// Cambia el `epoch` si la pantalla cambió de tamaño o se borró historia. La pantalla
    /// alternativa no tiene historia y no cuenta.
    fn track(&mut self, history: usize, alt: bool) -> bool {
        let resized = self.size != self.console.size;
        let cleared = !alt && history < self.history;
        self.size = self.console.size;
        if resized || !alt {
            self.history = history;
        }
        if resized || cleared {
            self.epoch += 1;
        }
        resized || cleared
    }

    fn payload(&self, id: &str, screen: &Screen, reset: bool, rows: &[usize]) -> String {
        screen::patch(screen, id, self.epoch, self.rev, reset, rows, atic_sync::MAX_CODE_RESULT)
    }

    /// El aviso de que terminó, para quien la mira cuando se cierra desde el PC.
    fn farewell(&mut self, id: &str, sink: &Sink) {
        let Some(watch) = self.watch.take().filter(|watch| watch.armed) else {
            return;
        };
        self.rev += 1;
        let screen = Screen { running: false, ..watch.sent };
        sink(&self.device, &self.payload(id, &screen, false, &[]));
    }
}

#[derive(Default)]
struct Inner {
    consoles: HashMap<String, Entry>,
    /// Qué consola mira cada celular (una a la vez).
    watching: HashMap<String, String>,
    /// `(celular, clientId, id)` de las últimas abiertas.
    clients: VecDeque<(String, String, String)>,
    /// Sube con cada cierre en bloque.
    generation: u64,
    opened: u64,
    sweeping: bool,
}

impl Inner {
    fn owned(&mut self, device: &str, id: &str) -> Result<&mut Entry, OpError> {
        // La de otro celular no existe para este.
        self.consoles
            .get_mut(id)
            .filter(|entry| entry.device == device)
            .ok_or_else(|| OpError::not_found(t("pill.phone.op.terminal.gone")))
    }

    fn unwatch(&mut self, device: &str) {
        if let Some(entry) = self.watching.remove(device).and_then(|id| self.consoles.get_mut(&id)) {
            entry.watch = None;
            entry.seen_ms = now_ms();
        }
    }

    /// Saca las que calzan y las termina aparte.
    fn close_where(&mut self, sink: &Sink, which: impl Fn(&str, &Entry) -> bool) -> std::thread::JoinHandle<()> {
        let ids: Vec<String> = self.consoles.iter().filter(|(id, entry)| which(id, entry)).map(|(id, _)| id.clone()).collect();
        let consoles: Vec<Console> = ids
            .iter()
            .filter_map(|id| {
                let mut entry = self.consoles.remove(id)?;
                entry.farewell(id, sink);
                Some(entry.console)
            })
            .collect();
        self.watching.retain(|_, id| !ids.contains(id));
        std::thread::spawn(move || process::end(consoles, GRACE))
    }
}

pub struct Registry {
    inner: Mutex<Inner>,
    sink: Sink,
    /// Las aperturas van de a una: así dos reintentos no abren dos y el tope se respeta.
    opening: tokio::sync::Mutex<()>,
    /// Lo mínimo entre dos avisos (~15 por segundo).
    frame: Duration,
    /// Cuánto se espera una entrada que falta.
    gap: Duration,
}

enum Step {
    Idle,
    Wait(Duration),
    Gone,
}

impl Registry {
    pub fn new(sink: Sink) -> Self {
        Self::timed(sink, Duration::from_millis(67), Duration::from_secs(2))
    }

    pub fn timed(sink: Sink, frame: Duration, gap: Duration) -> Self {
        Self { inner: Mutex::default(), sink, opening: tokio::sync::Mutex::new(()), frame, gap }
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock_or_recover().generation
    }

    pub fn count(&self) -> usize {
        self.inner.lock_or_recover().consoles.len()
    }

    /// Abre una consola y devuelve su id, y si es nueva.
    pub async fn open(self: &Arc<Self>, open: Open) -> Result<(String, bool), OpError> {
        let _one_at_a_time = self.opening.lock().await;
        {
            let inner = self.inner.lock_or_recover();
            let same = |(device, client, _): &&(String, String, String)| *device == open.device && *client == open.client_id;
            if let Some((_, _, id)) = inner.clients.iter().find(same) {
                return Ok((id.clone(), false));
            }
            if inner.consoles.values().filter(|entry| entry.device == open.device).count() >= MAX_PER_DEVICE {
                return Err(OpError::not_allowed(t("pill.phone.op.terminal.limit")));
            }
        }
        let (poke, woken) = unbounded();
        let (launch, size, wake) = (open.launch, open.size, poke.clone());
        // Releer el PATH puede tardar: fuera de los hilos que atienden al celular.
        let spawned = tokio::task::spawn_blocking(move || Console::spawn(launch, size, CELL, wake)).await;
        let failed = |error: String| OpError::failed(tf("pill.phone.op.terminal.openFailed", &[("error", &error)]));
        let console = spawned.map_err(|error| failed(error.to_string()))?.map_err(|error| failed(error.to_string()))?;

        let mut inner = self.inner.lock_or_recover();
        if inner.generation != open.generation {
            std::thread::spawn(move || process::end(vec![console], GRACE));
            return Err(OpError::not_allowed(t("pill.phone.op.terminal.off")));
        }
        inner.opened += 1;
        let now = now_ms();
        // Con la hora: tras reiniciar la pill, un id viejo del celular no cae en otra consola.
        let id = format!("t{now:x}-{}", inner.opened);
        inner.clients.push_back((open.device.clone(), open.client_id, id.clone()));
        if inner.clients.len() > REMEMBERED {
            inner.clients.pop_front();
        }
        inner.consoles.insert(
            id.clone(),
            Entry {
                device: open.device,
                console,
                folder: open.folder,
                agent_id: open.agent_id,
                project_id: open.project_id,
                opened_at_ms: now,
                seen_ms: now,
                input: Queue::default(),
                gap: None,
                epoch: 1,
                rev: 0,
                size,
                history: 0,
                watch: None,
                poke,
            },
        );
        tokio::spawn(pump(Arc::downgrade(self), id.clone(), woken));
        if !std::mem::replace(&mut inner.sweeping, true) {
            tokio::spawn(sweeper(Arc::downgrade(self)));
        }
        Ok((id, true))
    }

    pub fn list(&self, device: &str) -> Value {
        let mut inner = self.inner.lock_or_recover();
        let mut mine: Vec<(&String, &mut Entry)> = inner.consoles.iter_mut().filter(|(_, entry)| entry.device == device).collect();
        mine.sort_by_key(|(id, entry)| (entry.opened_at_ms, (*id).clone()));
        let terminals: Vec<Listed> = mine
            .into_iter()
            .map(|(id, entry)| {
                // Pide la lista al entrar: puede que la app haya partido de nuevo.
                entry.input.fresh = true;
                let folder_name = entry.folder.file_name().map(|name| name.to_string_lossy().into_owned());
                Listed {
                    id,
                    title: screen::title_of(&entry.console).or(folder_name).unwrap_or_else(|| entry.folder.display().to_string()),
                    folder: entry.folder.display().to_string(),
                    agent_id: entry.agent_id.as_deref(),
                    project_id: entry.project_id.as_deref(),
                    running: !entry.console.exited(),
                    exit_code: entry.console.exit_code(),
                    opened_at_ms: entry.opened_at_ms,
                }
            })
            .collect();
        json!({ "terminals": terminals })
    }

    /// Mira una consola (la pantalla entera) o, sin `id`, deja de mirar. Los avisos parten con
    /// [`Registry::arm`], una vez que esta respuesta salió.
    pub fn watch(&self, device: &str, id: Option<&str>, size: Option<GridSize>) -> OpResult {
        let mut inner = self.inner.lock_or_recover();
        inner.unwatch(device);
        let Some(id) = id else {
            return Ok(json!({}));
        };
        let entry = inner.owned(device, id)?;
        if let Some(size) = size {
            entry.console.resize(size, CELL);
        }
        entry.console.take_dirty();
        let screen = Screen::read(&entry.console);
        entry.track(screen.history, screen.alt);
        entry.rev += 1;
        entry.seen_ms = now_ms();
        let all: Vec<usize> = (0..screen.rows.len()).collect();
        let body = entry.payload(id, &screen, true, &all);
        entry.watch = Some(Watch { acked: entry.rev, sent: screen, sent_at: Instant::now(), armed: false });
        inner.watching.insert(device.to_string(), id.to_string());
        serde_json::from_str(&body).map_err(|error| OpError::failed(error.to_string()))
    }

    /// La respuesta de `terminal.watch` ya salió: de aquí en adelante van los avisos.
    pub fn arm(&self, device: &str) {
        let mut inner = self.inner.lock_or_recover();
        let Some(id) = inner.watching.get(device).cloned() else {
            return;
        };
        if let Some(entry) = inner.consoles.get_mut(&id) {
            if let Some(watch) = &mut entry.watch {
                watch.armed = true;
                let _ = entry.poke.unbounded_send(());
            }
        }
    }

    /// Se cortó la conexión: se deja de mirar y las consolas siguen vivas.
    pub fn disconnected(&self, device: &str) {
        let mut inner = self.inner.lock_or_recover();
        inner.unwatch(device);
        for entry in inner.consoles.values_mut().filter(|entry| entry.device == device) {
            entry.input.fresh = true;
        }
    }

    pub fn ack(&self, device: &str, id: &str, rev: u64) -> Result<(), OpError> {
        let mut inner = self.inner.lock_or_recover();
        let entry = inner.owned(device, id)?;
        entry.seen_ms = now_ms();
        let current = entry.rev;
        if let Some(watch) = &mut entry.watch {
            watch.acked = watch.acked.max(rev.min(current));
            let _ = entry.poke.unbounded_send(());
        }
        Ok(())
    }

    pub fn resize(&self, device: &str, id: &str, size: GridSize) -> Result<(), OpError> {
        let mut inner = self.inner.lock_or_recover();
        let entry = inner.owned(device, id)?;
        entry.console.resize(size, CELL);
        entry.seen_ms = now_ms();
        // Un programa quieto no escribe nada al cambiar de tamaño: igual hay que mandarlo.
        let _ = entry.poke.unbounded_send(());
        Ok(())
    }

    /// Escribe en orden de `seq`. Una que se adelantó espera a las anteriores.
    pub fn input(self: &Arc<Self>, device: &str, id: &str, seq: u64, input: Input) -> Result<(), OpError> {
        let mut inner = self.inner.lock_or_recover();
        let entry = inner.owned(device, id)?;
        entry.seen_ms = now_ms();
        let ready = entry.input.push(seq, input);
        write(&entry.console, ready);
        self.arm_gap(id, entry);
        Ok(())
    }

    fn arm_gap(self: &Arc<Self>, id: &str, entry: &mut Entry) {
        let missing = entry.input.missing();
        if missing == entry.gap {
            return;
        }
        entry.gap = missing;
        let Some(expected) = missing else {
            return;
        };
        let (registry, id, wait) = (Arc::downgrade(self), id.to_string(), self.gap);
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let mut inner = registry.inner.lock_or_recover();
            if let Some(entry) = inner.consoles.get_mut(&id) {
                let ready = entry.input.skip(expected);
                write(&entry.console, ready);
                registry.arm_gap(&id, entry);
            }
        });
    }

    pub fn scroll(&self, device: &str, id: &str, epoch: u64, before: usize, limit: usize) -> OpResult {
        let mut inner = self.inner.lock_or_recover();
        let entry = inner.owned(device, id)?;
        entry.seen_ms = now_ms();
        let (history, alt) = {
            let (_, history, _) = entry.console.scroll_state();
            let alt = entry.console.term.lock().mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN);
            (history, alt)
        };
        entry.track(history, alt);
        if epoch != entry.epoch {
            return Err(OpError::new("conflict", t("pill.phone.op.terminal.changed")));
        }
        let (lines, next) = screen::history(&entry.console, before, limit.clamp(1, PAGE_LINES), PAGE_BYTES);
        Ok(json!({ "lines": lines, "next": next }))
    }

    pub fn close(&self, device: &str, id: &str) -> Result<std::thread::JoinHandle<()>, OpError> {
        let mut inner = self.inner.lock_or_recover();
        let entry = inner.owned(device, id)?;
        // La cerró quien la mira: no hace falta avisarle.
        entry.watch = None;
        Ok(inner.close_where(&self.sink, |other, _| other == id))
    }

    /// Las de un celular que se desvinculó.
    pub fn close_device(&self, device: &str) -> std::thread::JoinHandle<()> {
        let mut inner = self.inner.lock_or_recover();
        inner.generation += 1;
        inner.clients.retain(|(owner, _, _)| owner != device);
        inner.close_where(&self.sink, |_, entry| entry.device == device)
    }

    /// Todas: se apagó el permiso, «Cerrar todas» o la pill sale.
    pub fn close_all(&self) -> std::thread::JoinHandle<()> {
        let mut inner = self.inner.lock_or_recover();
        inner.generation += 1;
        inner.close_where(&self.sink, |_, _| true)
    }

    /// Cierra las que nadie mira hace rato. `false` si ya no queda ninguna.
    pub(super) fn sweep(&self, now: i64) -> bool {
        let mut inner = self.inner.lock_or_recover();
        if inner.consoles.values().any(|entry| entry.watch.is_none() && now - entry.seen_ms >= IDLE_MS) {
            inner.close_where(&self.sink, |_, entry| entry.watch.is_none() && now - entry.seen_ms >= IDLE_MS);
        }
        inner.sweeping = !inner.consoles.is_empty();
        inner.sweeping
    }

    /// Manda lo que cambió en una consola mirada, si toca.
    fn step(&self, id: &str) -> Step {
        let mut inner = self.inner.lock_or_recover();
        let Some(entry) = inner.consoles.get_mut(id) else {
            return Step::Gone;
        };
        let Some(watch) = &entry.watch else {
            return Step::Idle;
        };
        // Sin confirmar lo anterior no se lee nada: al llegar el `ack` sale cómo quedó.
        if !watch.armed || entry.rev - watch.acked > MAX_UNACKED {
            return Step::Idle;
        }
        let since = watch.sent_at.elapsed();
        if since < self.frame {
            return Step::Wait(self.frame - since);
        }
        entry.console.take_dirty();
        let screen = Screen::read(&entry.console);
        let reset = entry.track(screen.history, screen.alt);
        let Some(watch) = &entry.watch else {
            return Step::Idle;
        };
        let rows: Vec<usize> = if reset { (0..screen.rows.len()).collect() } else { screen.changed_rows(&watch.sent) };
        if !reset && rows.is_empty() && !screen.meta_changed(&watch.sent) {
            return Step::Idle;
        }
        entry.rev += 1;
        let body = entry.payload(id, &screen, reset, &rows);
        if !(self.sink)(&entry.device, &body) {
            entry.watch = None;
            return Step::Idle;
        }
        if let Some(watch) = &mut entry.watch {
            watch.sent = screen;
            watch.sent_at = Instant::now();
        }
        Step::Idle
    }
}

fn write(console: &Console, ready: Vec<Input>) {
    for input in ready {
        match input {
            Input::Text(text) if !text.is_empty() => console.write(text.into_bytes()),
            Input::Paste(text) if !text.is_empty() => console.paste(&text),
            Input::Text(_) | Input::Paste(_) => {}
            Input::Key(key) => {
                let app_cursor = console.term.lock().mode().contains(alacritty_terminal::term::TermMode::APP_CURSOR);
                if let Some(bytes) = input::key_input(&key, app_cursor) {
                    console.write(bytes);
                }
            }
        }
    }
}

/// La tarea de una consola: termina cuando la consola ya no está.
async fn pump(registry: Weak<Registry>, id: String, mut woken: UnboundedReceiver<()>) {
    while woken.next().await.is_some() {
        loop {
            let Some(step) = registry.upgrade().map(|registry| registry.step(&id)) else {
                return;
            };
            match step {
                Step::Idle => break,
                Step::Wait(wait) => tokio::time::sleep(wait).await,
                Step::Gone => return,
            }
            // Lo que avisó mientras se esperaba ya va en la próxima lectura.
            while woken.try_recv().is_ok() {}
        }
    }
}

/// Mira cada tanto las que nadie usa. Sin consolas, se va.
async fn sweeper(registry: Weak<Registry>) {
    loop {
        tokio::time::sleep(SWEEP_EVERY).await;
        if !registry.upgrade().is_some_and(|registry| registry.sweep(now_ms())) {
            return;
        }
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
