//! Lo que el celular mira con `feature::CHAT_PATCH`: una foto de la conversación (las partes
//! con su clave y la cola), y después solo lo que cambia de una foto a la siguiente. También
//! las páginas de lo anterior (`ChatHistory`) y la salida completa de una herramienta.
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.
//!
//! La foto sale de la conversación que Atic Code tiene en memoria (con lo que va escribiendo) y,
//! si no la tiene, de su registro en disco. Las claves: en disco, el desplazamiento de la línea;
//! en memoria, `MEM_BASE` más el índice del mensaje, que así quedan después de cualquier
//! desplazamiento y lo que la ventana no carga (lo anterior a una compactación) se sigue en disco.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::MutexExt;
use atic_sync::{feature, AgentEntry, ChatPatch, EntryKey, EntryKind, KeyedEntry, QueuedPrompt, TextAppend, ToolCall, ToolStatus};
use serde_json::Value;

use super::{chat_paths, ChatWatchGuard, CHAT_WAIT, CHAT_WATCH, RUNNING};
use crate::agents::{ChatEntries, Record};

/// Donde empiezan las claves de lo que está en memoria: más que cualquier registro en disco.
pub(crate) const MEM_BASE: u64 = 1 << 40;
/// Cuántas partes lleva la foto del comienzo (las mismas que antes).
const WINDOW: usize = super::CODE_WATCH_ENTRIES;
/// En cuántas de las últimas van las imágenes del registro (achicarlas cuesta).
const IMAGE_TAIL: usize = super::WATCH_ENTRIES;
/// Un texto más largo va en varias partes: el canal corta las de más de 32 KB.
const TEXT_PART: usize = 24 * 1024;
/// El número de una parte dentro de su línea (o su mensaje): `índice * PART_STEP + trozo`.
const PART_STEP: u32 = 1000;
/// De cuánto en cuánto se lee el registro hacia atrás.
const CHUNK: u64 = 1024 * 1024;
/// Hasta dónde se busca hacia adelante el resultado de una llamada que quedó en el borde.
const RESULT_AHEAD: u64 = 4 * 1024 * 1024;
/// Cada cuánto se mira si hay algo nuevo en memoria y, menos seguido, en disco.
const TICK: Duration = Duration::from_millis(250);
const DISK_EVERY: Duration = Duration::from_millis(700);
const LOOK_AGAIN: Duration = Duration::from_secs(3);
/// La ventana puede callar un momento (el archivo de `Atic Code.app` atrasado): recién
/// entonces se cambia al registro, para no reiniciar la conversación en el celular.
const GONE_AFTER: Duration = Duration::from_secs(5);
/// Lo que cabe en un parche, por debajo de los topes del canal.
const BATCH_TEXT: usize = 700 * 1024;
const BATCH_IMAGES: usize = 3 << 20;

// --- La foto y la diferencia --------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    /// De dónde salen las claves: con otra fuente, lo de antes no calza.
    pub source: String,
    pub entries: Vec<KeyedEntry>,
    pub queued: Vec<QueuedPrompt>,
    /// Queda algo antes de la primera parte.
    pub older: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Delta {
    pub entries: Vec<KeyedEntry>,
    pub appends: Vec<TextAppend>,
    pub removed: Vec<EntryKey>,
    pub queued: Option<Vec<QueuedPrompt>>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Change {
    Nothing,
    Delta(Delta),
    /// Lo que tiene el celular ya no calza: va todo de nuevo, con otro `epoch`.
    Reset,
}

/// Lo que hay que mandar para que el celular, que tiene `sent`, quede con `now`. Solo cuenta
/// desde la primera parte que tiene: lo anterior lo pide por páginas.
pub(crate) fn diff(sent: &Snapshot, now: &Snapshot) -> Change {
    if sent.source != now.source {
        return Change::Reset;
    }
    let floor = sent.entries.first().map(|e| e.key);
    let first_now = now.entries.first().map(|e| e.key);
    let now_by_key: BTreeMap<EntryKey, &AgentEntry> = now.entries.iter().map(|e| (e.key, &e.entry)).collect();
    if let Some(floor) = floor {
        // La ventana se corre (lo de abajo ya no viene) y eso no es borrar; que falte la
        // primera sin que se haya corrido sí (un Rewind, otra conversación).
        let slid = first_now.is_some_and(|first| first > floor);
        if first_now.is_none() || (!slid && !now_by_key.contains_key(&floor)) {
            return Change::Reset;
        }
    }
    let sent_by_key: HashMap<EntryKey, &AgentEntry> = sent.entries.iter().map(|e| (e.key, &e.entry)).collect();
    let mut delta = Delta {
        removed: sent.entries.iter().map(|e| e.key).filter(|key| first_now.is_none_or(|first| *key >= first) && !now_by_key.contains_key(key)).collect(),
        ..Delta::default()
    };
    for keyed in now.entries.iter().filter(|e| floor.is_none_or(|floor| e.key >= floor)) {
        match sent_by_key.get(&keyed.key) {
            None => delta.entries.push(keyed.clone()),
            Some(old) if **old == keyed.entry => {}
            Some(old) if shifted(old, &keyed.entry) => return Change::Reset,
            Some(old) => match appended(old, &keyed.entry) {
                Some(text) => delta.appends.push(TextAppend { key: keyed.key, text }),
                None => delta.entries.push(keyed.clone()),
            },
        }
    }
    delta.queued = (sent.queued != now.queued).then(|| now.queued.clone());
    if delta == Delta::default() {
        Change::Nothing
    } else {
        Change::Delta(delta)
    }
}

/// Lo que queda teniendo el celular después de una diferencia: `now` desde donde ya tenía.
fn known(sent: &Snapshot, now: Snapshot) -> Snapshot {
    let Some(floor) = sent.entries.first().map(|e| e.key) else {
        return now;
    };
    Snapshot { entries: now.entries.into_iter().filter(|e| e.key >= floor).collect(), ..now }
}

/// Bajo la misma clave ya no está lo mismo (se cargó historial o se volvió atrás): reemplazar
/// no basta, porque lo que el celular pidió por páginas también se corrió.
fn shifted(old: &AgentEntry, new: &AgentEntry) -> bool {
    if old.kind != new.kind {
        return true;
    }
    match (&old.tool, &new.tool) {
        (Some(a), Some(b)) => !a.id.is_empty() && !b.id.is_empty() && a.id != b.id,
        _ => old.kind == EntryKind::User && old.text != new.text,
    }
}

/// Lo que se sumó al final de un texto que ya estaba, si eso es lo único que cambió.
fn appended(old: &AgentEntry, new: &AgentEntry) -> Option<String> {
    let same = old.kind == new.kind && old.tool == new.tool && old.images == new.images;
    let rest = new.text.strip_prefix(old.text.as_str())?;
    (same && !rest.is_empty()).then(|| rest.to_string())
}

fn weight(entry: &AgentEntry) -> (usize, usize) {
    let tool = entry.tool.as_ref().map_or(0, |t| {
        t.verb.len() + t.target.len() + t.id.len() + t.detail.as_ref().map_or(0, String::len) + t.diff.as_ref().map_or(0, String::len) + 64
    });
    (entry.text.len() + tool + 16, entry.images.iter().map(|i| i.data.len()).sum())
}

/// Parte una diferencia en las que caben en un mensaje cada una, sin perder nada.
fn batches(delta: Delta) -> Vec<Delta> {
    let mut out = vec![Delta { removed: delta.removed, queued: delta.queued, ..Delta::default() }];
    let (mut text, mut images) = (0, 0);
    let mut room = |out: &mut Vec<Delta>, add: (usize, usize)| {
        let last = out.last().expect("siempre hay una");
        if (!last.entries.is_empty() || !last.appends.is_empty()) && (text + add.0 > BATCH_TEXT || images + add.1 > BATCH_IMAGES) {
            out.push(Delta::default());
            (text, images) = (0, 0);
        }
        text += add.0;
        images += add.1;
    };
    for entry in delta.entries {
        room(&mut out, weight(&entry.entry));
        out.last_mut().expect("siempre hay una").entries.push(entry);
    }
    for append in delta.appends {
        room(&mut out, (append.text.len() + 32, 0));
        out.last_mut().expect("siempre hay una").appends.push(append);
    }
    out
}

/// Deja las últimas que caben en un mensaje. Dice si cortó alguna.
fn newest_that_fit(entries: &mut Vec<KeyedEntry>) -> bool {
    let (mut text, mut images, mut kept) = (0, 0, 0);
    for keyed in entries.iter().rev() {
        let (t, i) = weight(&keyed.entry);
        if kept > 0 && (text + t > BATCH_TEXT || images + i > BATCH_IMAGES) {
            break;
        }
        text += t;
        images += i;
        kept += 1;
    }
    let cut = kept < entries.len();
    entries.drain(..entries.len() - kept);
    cut
}

// --- Partes con clave ----------------------------------------------------------

/// Un texto largo en trozos de hasta `max`, cortando entre párrafos (o líneas) y sin dejar
/// bloques de código abiertos. El corte de un trozo depende solo de lo que ya se escribió,
/// así que al crecer el texto solo crece el último.
fn split_text(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    // El bloque de código en que quedó el corte anterior.
    let mut fence: Option<String> = None;
    loop {
        let prefix = fence.as_ref().map_or_else(String::new, |lang| format!("```{lang}\n"));
        if prefix.len() + rest.len() <= max {
            if !rest.is_empty() || out.is_empty() {
                out.push(format!("{prefix}{rest}"));
            }
            return out;
        }
        let mut limit = max.saturating_sub(prefix.len() + 4).max(1);
        while !rest.is_char_boundary(limit) {
            limit -= 1;
        }
        let window = &rest[..limit];
        // Un corte muy arriba dejaría trozos chicos: se prefiere cortar la línea.
        let far = |at: &usize| *at > limit / 4;
        let cut = window
            .match_indices("\n\n")
            .map(|(at, _)| at)
            .filter(|at| far(at) && fence_after(fence.clone(), &rest[..*at]).is_none())
            .last()
            .or_else(|| window.rfind('\n').filter(far))
            .unwrap_or(limit)
            .max(1);
        let mut cut = cut;
        while !rest.is_char_boundary(cut) {
            cut += 1;
        }
        let chunk = &rest[..cut];
        fence = fence_after(fence, chunk);
        let close = if fence.is_some() { "\n```" } else { "" };
        out.push(format!("{prefix}{}{close}", chunk.trim_end()));
        rest = rest[cut..].trim_start_matches('\n');
    }
}

/// El bloque de código (con su lenguaje) en que se está después de `text`, partiendo de `open`.
fn fence_after(mut open: Option<String>, text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(lang) = line.trim_start().strip_prefix("```") {
            open = match open {
                Some(_) => None,
                None => Some(lang.trim().to_string()),
            };
        }
    }
    open
}

/// Las partes con clave de una entrada: la línea o el mensaje `seq` y su posición en él.
fn keyed(seq: u64, index: usize, mut entry: AgentEntry) -> Vec<KeyedEntry> {
    let base = index as u32 * PART_STEP;
    if let Some(tool) = &mut entry.tool {
        tool.cap();
    }
    if entry.tool.is_some() || entry.text.len() <= TEXT_PART {
        return vec![KeyedEntry { key: EntryKey { seq, part: base }, entry }];
    }
    let images = std::mem::take(&mut entry.images);
    split_text(&entry.text, TEXT_PART)
        .into_iter()
        .take(PART_STEP as usize)
        .enumerate()
        .map(|(chunk, text)| {
            let images = if chunk == 0 { images.clone() } else { Vec::new() };
            KeyedEntry { key: EntryKey { seq, part: base + chunk as u32 }, entry: AgentEntry { text, images, ..entry.clone() } }
        })
        .collect()
}

/// El resultado de una herramienta, que llega aparte de su llamada (`tool_result`).
fn is_result(entry: &AgentEntry) -> bool {
    entry.kind == EntryKind::Tool && entry.text.is_empty() && entry.tool.as_ref().is_some_and(|t| t.verb.is_empty())
}

/// El resultado completa la llamada (misma clave), no va como una parte aparte. Si la llamada
/// no está (quedó antes), se bota: la trae la página donde esté.
fn merge_result(entries: &mut [KeyedEntry], result: AgentEntry) {
    let Some(result) = result.tool else {
        return;
    };
    let Some(call) = entries.iter_mut().rev().find_map(|e| e.entry.tool.as_mut().filter(|t| t.id == result.id)) else {
        return;
    };
    call.status = result.status;
    // Lo que se escondió por tocar un archivo con claves no vuelve con la salida.
    if call.detail.as_deref() != Some(crate::agents::hidden()) && result.detail.is_some() {
        call.detail = result.detail;
    }
    call.cap();
}

/// Las líneas del registro como partes; las imágenes, desde la línea `images_from`.
fn apply_lines(entries: &mut Vec<KeyedEntry>, record: &Record, lines: &[(u64, Value)], images_from: usize) {
    for (at, (offset, value)) in lines.iter().enumerate() {
        for (index, entry) in record.entries(value, at >= images_from).into_iter().enumerate() {
            if is_result(&entry) {
                merge_result(entries, entry);
            } else {
                entries.extend(keyed(*offset, index, entry));
            }
        }
    }
}

/// Cuántas partes trae una línea, sin imágenes ni resultados (barato).
fn count_lines(record: &Record, value: &Value) -> usize {
    record.entries(value, false).iter().filter(|e| !is_result(e)).count()
}

// --- El registro en disco -----------------------------------------------------

struct DiskPage {
    entries: Vec<KeyedEntry>,
    older: bool,
    /// Hasta dónde se leyó: de ahí en adelante sigue quien mira.
    end: u64,
}

/// La página anterior a `before` (sin él, lo último): hasta `limit` partes, con imágenes solo
/// en las últimas `images`. Lee hacia atrás de a tramos de `chunk`: nunca el archivo entero.
fn disk_page(record: &Record, before: Option<EntryKey>, limit: usize, images: usize, chunk: u64) -> DiskPage {
    let len = record.len();
    let end = before.map_or(len, |key| key.seq.min(len));
    let mut lines: Vec<(u64, Value)> = Vec::new();
    let (mut count, mut edge, mut size) = (0, end, chunk.max(16));
    let mut read_to = None;
    while count < limit && edge > 0 {
        let from = edge.saturating_sub(size);
        let Some(found) = record.chunk(from, edge) else {
            break;
        };
        // Ninguna línea entera: es más larga que el tramo.
        if found.start >= edge && from > 0 {
            size = size.saturating_mul(2);
            continue;
        }
        read_to.get_or_insert(found.end);
        count += found.lines.iter().map(|(_, v)| count_lines(record, v)).sum::<usize>();
        lines.splice(0..0, found.lines);
        edge = if from == 0 { 0 } else { found.start };
    }
    // Si `before` corta una línea, sus partes anteriores también van.
    if let Some(key) = before.filter(|key| key.part > 0) {
        if let Some(value) = record.line_at(key.seq) {
            lines.push((key.seq, value));
        }
    }
    let mut from_images = lines.len();
    let mut with_images = 0;
    while from_images > 0 && with_images < images {
        from_images -= 1;
        with_images += count_lines(record, &lines[from_images].1);
    }
    let mut entries = Vec::new();
    apply_lines(&mut entries, record, &lines, from_images);
    if let Some(before) = before {
        entries.retain(|e| e.key < before);
        results_ahead(record, &mut entries, end);
    }
    let cut = entries.len() > limit;
    entries.drain(..entries.len().saturating_sub(limit));
    DiskPage { entries, older: edge > 0 || cut, end: read_to.unwrap_or(edge) }
}

/// Las llamadas del borde de una página tienen su resultado más adelante, en lo que el celular
/// ya tiene.
fn results_ahead(record: &Record, entries: &mut [KeyedEntry], from: u64) {
    let pending = |entries: &[KeyedEntry]| {
        entries.iter().any(|e| e.entry.tool.as_ref().is_some_and(|t| !t.id.is_empty() && t.status == ToolStatus::Running))
    };
    let len = record.len();
    let (mut at, mut size) = (from, CHUNK);
    while at < len && at - from < RESULT_AHEAD && pending(entries) {
        let Some(found) = record.chunk(at, at.saturating_add(size)) else {
            return;
        };
        if found.end <= at {
            if at.saturating_add(size) >= len {
                return;
            }
            size = size.saturating_mul(2);
            continue;
        }
        for (_, value) in &found.lines {
            for entry in record.entries(value, false).into_iter().filter(is_result) {
                merge_result(entries, entry);
            }
        }
        at = found.end;
    }
}

/// Lo que se va leyendo del registro de la conversación que se mira.
struct DiskWindow {
    record: Record,
    end: u64,
    entries: Vec<KeyedEntry>,
    older: bool,
    /// Sube si el archivo se reescribió: las claves de antes ya no calzan.
    generation: u32,
}

enum Polled {
    Same,
    Changed,
}

impl DiskWindow {
    fn load(record: Record, generation: u32) -> Self {
        let page = disk_page(&record, None, WINDOW, IMAGE_TAIL, CHUNK);
        Self { record, end: page.end, entries: page.entries, older: page.older, generation }
    }

    fn poll(&mut self) -> Polled {
        let len = self.record.len();
        if len < self.end {
            *self = Self::load(self.record.clone(), self.generation + 1);
            return Polled::Changed;
        }
        if len == self.end {
            return Polled::Same;
        }
        let Some(found) = self.record.chunk(self.end, len) else {
            return Polled::Same;
        };
        if found.end <= self.end {
            return Polled::Same;
        }
        apply_lines(&mut self.entries, &self.record, &found.lines, 0);
        self.end = found.end;
        // Con holgura, para no correr la ventana a cada línea.
        if self.entries.len() > WINDOW + WINDOW / 4 {
            self.entries.drain(..self.entries.len() - WINDOW);
            self.older = true;
        }
        Polled::Changed
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            source: format!("d:{}:{}", self.record.name(), self.generation),
            entries: self.entries.clone(),
            queued: Vec::new(),
            older: self.older,
        }
    }
}

// --- La memoria de Atic Code ---------------------------------------------------

/// Las partes con clave de lo que dio la ventana (`agents::chat_entries` o `chat_page`).
fn from_memory(found: &ChatEntries) -> Vec<KeyedEntry> {
    let images: HashMap<_, _> = found.images.iter().map(|(key, images)| (*key, images)).collect();
    found
        .entries
        .iter()
        // El primer pedido suelto, antes de las últimas, lo trae la página que le toque.
        .filter(|((item, _), _)| *item >= found.start)
        .flat_map(|(key, entry)| {
            let mut entry = entry.clone();
            if let Some(images) = images.get(key) {
                entry.images = (*images).clone();
            }
            keyed(MEM_BASE + key.0 as u64, key.1, entry)
        })
        .collect()
}

fn memory_snapshot(found: &ChatEntries, agent_id: &str) -> Snapshot {
    Snapshot {
        source: format!("m:{}", found.session.as_deref().unwrap_or(agent_id)),
        entries: from_memory(found),
        queued: found.queued.clone(),
        older: found.start > 0,
    }
}

/// Si el registro trae algo anterior a lo primero que la ventana tiene cargado.
fn disk_has_older(record: &Record, anchor: &str) -> bool {
    match (record.offset_of(anchor), record.first_entry_offset()) {
        (Some(at), Some(first)) => at > first,
        _ => false,
    }
}

// --- Lo que se mira ------------------------------------------------------------

/// La fuente de lo que mira un celular, para que las páginas salgan de la misma.
#[derive(Clone)]
enum Source {
    Disk(Record),
    Memory { anchor: Option<String>, record: Option<Record> },
}

#[derive(Clone)]
struct Live {
    agent_id: String,
    epoch: String,
    source: Source,
}

/// Lo último que miró cada celular. Queda al dejar de mirar: el celular puede pedir más atrás.
static LIVE: LazyLock<Mutex<HashMap<String, Live>>> = LazyLock::new(Default::default);
static EPOCHS: AtomicU64 = AtomicU64::new(1);

/// Distinto en cada foto completa y en cada arranque de la pill.
fn new_epoch() -> String {
    let boot = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{boot:x}-{}", EPOCHS.fetch_add(1, Ordering::Relaxed))
}

struct Sent {
    snapshot: Snapshot,
    epoch: String,
    rev: u64,
}

/// Lo que tenía cada celular al dejar de mirar (o al cortarse) y de qué conversación era.
static LEFT: LazyLock<Mutex<HashMap<String, (String, Sent)>>> = LazyLock::new(Default::default);

/// Lo mandado en esta vuelta. Al terminar (la tarea se corta sin avisar) queda en `LEFT`.
struct Watching {
    device: String,
    agent_id: String,
    sent: Option<Sent>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        if let Some(sent) = self.sent.take() {
            LEFT.lock_or_recover().insert(self.device.clone(), (self.agent_id.clone(), sent));
        }
    }
}

/// El `epoch` y el `rev` de una foto completa. Si lo que el celular tenía al irse sigue calzando,
/// se mantiene el `epoch`: así no pierde lo que ya había pedido por páginas en cada corte de red.
fn stamp(left: Option<Sent>, now: &Snapshot) -> (String, u64) {
    match left.filter(|left| !matches!(diff(&left.snapshot, now), Change::Reset)) {
        Some(left) => (left.epoch, left.rev + 1),
        None => (new_epoch(), 1),
    }
}

/// El celular anunció que entiende los parches.
pub(super) fn wanted(device: &str) -> bool {
    RUNNING.lock_or_recover().as_ref().is_some_and(|r| r.desktop.phone_features(device).iter().any(|f| f == feature::CHAT_PATCH))
}

fn send_patch(device: &str, patch: ChatPatch) -> bool {
    let entries: Vec<AgentEntry> = patch.entries.iter().map(|e| e.entry.clone()).collect();
    // Las rutas que nombró el agente son las que el celular puede pedir (`chat_paths`).
    chat_paths::note_entries(&patch.agent_id, &entries);
    RUNNING.lock_or_recover().as_ref().is_some_and(|running| running.desktop.send_chat_patch(device, patch))
}

/// Manda lo que cambió desde `sent`. `false`: el celular ya no está.
fn push(device: &str, agent_id: &str, sent: &mut Option<Sent>, now: Snapshot, source: &Source) -> bool {
    let change = sent.as_ref().map_or(Change::Reset, |s| diff(&s.snapshot, &now));
    match change {
        Change::Nothing => true,
        Change::Delta(delta) => {
            let Some(state) = sent.as_mut() else {
                return true;
            };
            // El registro puede haberse abierto después: las páginas salen de lo de ahora.
            if let Some(live) = LIVE.lock_or_recover().get_mut(device).filter(|live| live.epoch == state.epoch) {
                live.source = source.clone();
            }
            for batch in batches(delta) {
                state.rev += 1;
                let patch = ChatPatch {
                    agent_id: agent_id.to_string(),
                    epoch: state.epoch.clone(),
                    rev: state.rev,
                    entries: batch.entries,
                    appends: batch.appends,
                    removed: batch.removed,
                    queued: batch.queued,
                    ..ChatPatch::default()
                };
                if !send_patch(device, patch) {
                    return false;
                }
            }
            state.snapshot = known(&state.snapshot, now);
            true
        }
        Change::Reset => {
            let mut snapshot = now;
            let older = newest_that_fit(&mut snapshot.entries) || snapshot.older;
            // Solo la primera de esta vuelta: después, un `Reset` es porque ya no calza.
            let left = if sent.is_none() { LEFT.lock_or_recover().remove(device).filter(|(id, _)| id == agent_id).map(|(_, left)| left) } else { None };
            let (epoch, rev) = stamp(left, &snapshot);
            LIVE.lock_or_recover().insert(device.to_string(), Live { agent_id: agent_id.to_string(), epoch: epoch.clone(), source: source.clone() });
            let patch = ChatPatch {
                agent_id: agent_id.to_string(),
                epoch: epoch.clone(),
                rev,
                reset: true,
                entries: snapshot.entries.clone(),
                older,
                queued: Some(snapshot.queued.clone()),
                ..ChatPatch::default()
            };
            *sent = Some(Sent { snapshot, epoch, rev });
            send_patch(device, patch)
        }
    }
}

/// El registro de la sesión, siguiéndola si se traspasó.
async fn open_record(session: String) -> Option<Record> {
    tokio::task::spawn_blocking(move || Record::open(&crate::code::link::followed_session(&session))).await.ok().flatten()
}

/// Lo que dejó la ventana desde la versión `seen`.
fn read_watch(agent_id: &str, seen: u64) -> Option<(u64, Option<ChatEntries>)> {
    let watches = CHAT_WATCH.lock_or_recover();
    let watch = watches.get(agent_id).filter(|w| w.version != seen)?;
    Some((watch.version, watch.seen.clone()?))
}

/// Como `watch_entries`, por parches, hasta que deja de mirar o se desconecta.
pub(super) async fn run(device: String, agent_id: String) {
    // La ventana busca la conversación mientras dure esto (`publish_watched`).
    let _guard = ChatWatchGuard::new(&agent_id);
    let open_chat = super::is_chat(&agent_id);
    let started = Instant::now();
    let mut record = open_record(agent_id.clone()).await;
    let mut disk: Option<DiskWindow> = None;
    let mut disk_checked = Instant::now();
    let mut memory: Option<ChatEntries> = None;
    // El registro de la conversación en memoria: su sesión y lo que se abrió.
    let mut memory_record: Option<(String, Option<Record>)> = None;
    let mut gone_since: Option<Instant> = None;
    let (mut version, mut answered) = (0, false);
    let mut watching = Watching { device: device.clone(), agent_id: agent_id.clone(), sent: None };
    loop {
        let mut dirty = false;
        if let Some((now, found)) = read_watch(&agent_id, version) {
            version = now;
            answered = true;
            match found {
                // Una abierta que todavía carga su historial no le gana al registro.
                Some(found) if !found.entries.is_empty() || record.is_none() => {
                    memory = Some(found);
                    gone_since = None;
                    dirty = true;
                }
                _ => {
                    gone_since.get_or_insert_with(Instant::now);
                }
            }
        }
        if memory.is_some() && gone_since.is_some_and(|at| at.elapsed() >= GONE_AFTER) {
            memory = None;
            dirty = true;
        }
        let use_disk = memory.is_none() && record.is_some() && (!open_chat || answered || started.elapsed() >= CHAT_WAIT);
        if use_disk {
            if disk.is_none() || disk_checked.elapsed() >= DISK_EVERY {
                disk_checked = Instant::now();
                let (current, wanted) = (disk.take(), record.clone());
                let read = tokio::task::spawn_blocking(move || match current {
                    Some(mut window) => {
                        let changed = matches!(window.poll(), Polled::Changed);
                        (Some(window), changed)
                    }
                    None => (wanted.map(|record| DiskWindow::load(record, 0)), true),
                })
                .await;
                let Ok((window, changed)) = read else {
                    return;
                };
                disk = window;
                dirty |= changed;
            }
        } else if memory.is_some() {
            disk = None;
        } else if started.elapsed() >= CHAT_WAIT && (watching.sent.is_none() || disk_checked.elapsed() >= LOOK_AGAIN) {
            // Sin ninguna de las dos: puede que el registro recién aparezca. Buscarlo recorre
            // carpetas, así que no a cada vuelta.
            disk_checked = Instant::now();
            record = open_record(agent_id.clone()).await;
            if record.is_none() && watching.sent.is_none() {
                not_found(&device, &agent_id);
                return;
            }
        }
        if dirty {
            let alive = if let Some(found) = &memory {
                if memory_record.as_ref().map(|(session, _)| Some(session)) != Some(found.session.as_ref()) {
                    let session = found.session.clone();
                    memory_record = match session {
                        Some(session) => Some((session.clone(), open_record(session).await)),
                        None => None,
                    };
                }
                let source = Source::Memory { anchor: found.anchor.clone(), record: memory_record.as_ref().and_then(|(_, r)| r.clone()) };
                let mut now = memory_snapshot(found, &agent_id);
                // Lo anterior a lo cargado puede estar en el registro (una compactación). Solo
                // al mandar todo: recorre el archivo.
                let resets = watching.sent.as_ref().is_none_or(|s| matches!(diff(&s.snapshot, &now), Change::Reset));
                if resets && !now.older {
                    if let Source::Memory { anchor: Some(anchor), record: Some(record) } = &source {
                        let (anchor, record) = (anchor.clone(), record.clone());
                        now.older = tokio::task::spawn_blocking(move || disk_has_older(&record, &anchor)).await.unwrap_or(false);
                    }
                }
                push(&device, &agent_id, &mut watching.sent, now, &source)
            } else if let Some(window) = &disk {
                push(&device, &agent_id, &mut watching.sent, window.snapshot(), &Source::Disk(window.record.clone()))
            } else {
                true
            };
            if !alive {
                return;
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

/// Ni en memoria ni en disco: se dice en la conversación.
fn not_found(device: &str, agent_id: &str) {
    let entry = AgentEntry { kind: EntryKind::Notice, text: crate::i18n::t("pill.phone.agentNotFound").into(), images: Vec::new(), tool: None };
    send_patch(
        device,
        ChatPatch {
            agent_id: agent_id.to_string(),
            epoch: new_epoch(),
            rev: 1,
            reset: true,
            entries: vec![KeyedEntry { key: EntryKey { seq: 0, part: 0 }, entry }],
            queued: Some(Vec::new()),
            ..ChatPatch::default()
        },
    );
}

// --- Lo anterior ---------------------------------------------------------------

/// Partes por página si el celular no dice cuántas.
const PAGE: usize = 100;

/// Contesta `ChatHistory` desde la misma fuente que los parches, con su `epoch`.
pub(super) async fn history(device: String, agent_id: String, req_id: String, before: Option<EntryKey>, limit: u32) {
    let limit = if limit == 0 { PAGE } else { (limit as usize).min(atic_sync::MAX_CHAT_PAGE) };
    let live = LIVE.lock_or_recover().get(&device).filter(|live| live.agent_id == agent_id).cloned();
    let (epoch, page) = match live {
        None => (String::new(), Err(crate::i18n::t("pill.phone.code.gone").to_string())),
        Some(live) => {
            let page = match live.source {
                Source::Disk(record) => Ok(disk_history(record, before, limit).await),
                Source::Memory { anchor, record } => memory_history(&device, &agent_id, anchor, record, before, limit).await,
            };
            (live.epoch, page)
        }
    };
    if let Ok((entries, _)) = &page {
        let entries: Vec<AgentEntry> = entries.iter().map(|e| e.entry.clone()).collect();
        chat_paths::note_entries(&agent_id, &entries);
    }
    if let Some(running) = RUNNING.lock_or_recover().as_ref() {
        running.desktop.send_chat_page(&device, agent_id, req_id, epoch, page);
    }
}

async fn disk_history(record: Record, before: Option<EntryKey>, limit: usize) -> (Vec<KeyedEntry>, bool) {
    tokio::task::spawn_blocking(move || {
        let page = disk_page(&record, before, limit, limit, CHUNK);
        (page.entries, page.older)
    })
    .await
    .unwrap_or_default()
}

/// La página anterior a `before` de una conversación en memoria: la da la ventana y, cuando
/// se acaba lo que tiene cargado, el registro desde su primer mensaje hacia atrás.
async fn memory_history(
    device: &str,
    agent_id: &str,
    anchor: Option<String>,
    record: Option<Record>,
    before: Option<EntryKey>,
    limit: usize,
) -> Result<(Vec<KeyedEntry>, bool), String> {
    // Una clave de disco: ya se pasó a las páginas del registro.
    if let Some(key) = before.filter(|key| key.seq < MEM_BASE) {
        return Ok(match record {
            Some(record) => disk_history(record, Some(key), limit).await,
            None => (Vec::new(), false),
        });
    }
    let item = before.map(|key| [key.seq - MEM_BASE, (key.part / PART_STEP) as u64]);
    let input = serde_json::json!({ "session": agent_id, "before": item, "limit": limit });
    let found = super::ops::ask_code(device, "chat.page", input, false).await.map_err(|error| error.message)?;
    let found: ChatEntries = serde_json::from_value(found).map_err(|error| error.to_string())?;
    let mut entries = from_memory(&found);
    if let Some(before) = before {
        entries.retain(|e| e.key < before);
    }
    let cut = entries.len() > limit;
    entries.drain(..entries.len().saturating_sub(limit));
    if cut || found.start > 0 {
        return Ok((entries, true));
    }
    // Se llegó al primer mensaje cargado: lo que haya antes está en el registro.
    let (Some(anchor), Some(record)) = (anchor, record) else {
        return Ok((entries, false));
    };
    let looked = {
        let record = record.clone();
        tokio::task::spawn_blocking(move || disk_has_older(&record, &anchor).then(|| record.offset_of(&anchor)).flatten()).await
    };
    match looked.ok().flatten() {
        Some(offset) if entries.is_empty() => Ok(disk_history(record, Some(EntryKey { seq: offset, part: 0 }), limit).await),
        older => Ok((entries, older.is_some())),
    }
}

// --- La salida completa de una herramienta -------------------------------------

/// Cuánto va por página si no se dice, y a lo más.
const OUTPUT_PAGE: usize = 64 * 1024;
const OUTPUT_PAGE_MAX: usize = 512 * 1024;

/// `text` desde `offset`, hasta `limit` bytes, sin cortar un carácter: el trozo, desde dónde
/// sigue y cuánto es en total.
pub(crate) fn text_page(text: &str, offset: usize, limit: usize) -> (&str, Option<usize>, usize) {
    let total = text.len();
    let limit = if limit == 0 { OUTPUT_PAGE } else { limit.min(OUTPUT_PAGE_MAX) };
    let mut from = offset.min(total);
    while !text.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = from.saturating_add(limit).min(total);
    while !text.is_char_boundary(to) {
        to -= 1;
    }
    // Un `limit` menor que un carácter igual avanza uno.
    if to <= from && from < total {
        to = from + text[from..].chars().next().map_or(0, char::len_utf8);
    }
    (&text[from..to], (to < total).then_some(to), total)
}

/// La herramienta `tool_id` con todo: del registro (que la trae entera) o, si todavía no está
/// ahí o el agente no deja uno, de lo que tiene Atic Code.
pub(super) async fn full_tool(device: &str, agent_id: &str, tool_id: &str) -> Result<ToolCall, super::ops::OpError> {
    let live = LIVE.lock_or_recover().get(device).filter(|live| live.agent_id == agent_id).map(|live| live.source.clone());
    let record = match live {
        Some(Source::Disk(record)) => Some(record),
        Some(Source::Memory { record, .. }) => record,
        None => open_record(agent_id.to_string()).await,
    };
    if let Some(record) = record {
        let id = tool_id.to_string();
        if let Ok(Some(call)) = tokio::task::spawn_blocking(move || record.tool(&id)).await {
            return Ok(call);
        }
    }
    let input = serde_json::json!({ "session": agent_id, "toolId": tool_id });
    let found = super::ops::ask_code(device, "chat.tool", input, false).await?;
    serde_json::from_value(found).map_err(|error| super::ops::OpError::failed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(kind: EntryKind, text: &str) -> AgentEntry {
        AgentEntry { kind, text: text.into(), images: Vec::new(), tool: None }
    }

    fn used(id: &str, status: ToolStatus) -> AgentEntry {
        let call = ToolCall { id: id.into(), verb: "Bash".into(), target: "ls".into(), status, detail: Some("ls".into()), diff: None, truncated: false };
        AgentEntry { tool: Some(call), ..said(EntryKind::Tool, "Ejecutando ls") }
    }

    fn at(seq: u64, entry: AgentEntry) -> KeyedEntry {
        KeyedEntry { key: EntryKey { seq, part: 0 }, entry }
    }

    fn photo(entries: Vec<KeyedEntry>) -> Snapshot {
        Snapshot { source: "a".into(), entries, queued: Vec::new(), older: false }
    }

    fn delta(sent: &Snapshot, now: &Snapshot) -> Delta {
        match diff(sent, now) {
            Change::Delta(delta) => delta,
            other => panic!("se esperaba una diferencia y salió {other:?}"),
        }
    }

    #[test]
    fn la_diferencia_lleva_solo_lo_que_crecio_o_cambio() {
        let before = photo(vec![at(1, said(EntryKind::User, "Revisa")), at(2, used("t1", ToolStatus::Running)), at(3, said(EntryKind::Assistant, "Hay"))]);
        assert_eq!(diff(&before, &before), Change::Nothing);
        // El texto crece: solo lo nuevo.
        let mut grown = before.clone();
        grown.entries[2].entry.text = "Hay dos".into();
        let got = delta(&before, &grown);
        assert_eq!(got.appends, vec![TextAppend { key: EntryKey { seq: 3, part: 0 }, text: " dos".into() }]);
        assert!(got.entries.is_empty() && got.removed.is_empty() && got.queued.is_none());
        // Termina la herramienta (se reemplaza) y llega una parte nueva.
        let mut next = grown.clone();
        next.entries[1].entry = used("t1", ToolStatus::Done);
        next.entries.push(at(4, said(EntryKind::Assistant, "Listo")));
        let got = delta(&grown, &next);
        assert_eq!(got.entries.iter().map(|e| e.key.seq).collect::<Vec<_>>(), vec![2, 4]);
        assert!(got.appends.is_empty());
        // Un texto que cambia sin ser un añadido se reemplaza.
        let mut rewritten = next.clone();
        rewritten.entries[2].entry.text = "Otra cosa".into();
        assert_eq!(delta(&next, &rewritten).entries.len(), 1);
    }

    #[test]
    fn lo_borrado_va_como_borrado_y_lo_que_no_calza_va_de_nuevo() {
        let before = photo(vec![at(1, said(EntryKind::User, "uno")), at(2, said(EntryKind::Assistant, "dos")), at(3, said(EntryKind::User, "tres"))]);
        // Un Rewind saca lo último.
        let rewound = photo(before.entries[..2].to_vec());
        assert_eq!(delta(&before, &rewound).removed, vec![EntryKey { seq: 3, part: 0 }]);
        // Si desaparece lo primero que tiene el celular (o todo), no hay parche que valga.
        assert_eq!(diff(&before, &photo(Vec::new())), Change::Reset);
        assert_eq!(diff(&before, &photo(vec![at(0, said(EntryKind::User, "otra"))])), Change::Reset);
        // Cambia la fuente (se abrió Atic Code): todo de nuevo.
        let other = Snapshot { source: "b".into(), ..before.clone() };
        assert_eq!(diff(&before, &other), Change::Reset);
        // Bajo la misma clave hay otra cosa (se cargó historial y se corrieron).
        let mut shifted = before.clone();
        shifted.entries[1].entry = said(EntryKind::User, "uno");
        assert_eq!(diff(&before, &shifted), Change::Reset);
    }

    #[test]
    fn la_ventana_que_se_corre_no_borra_y_lo_anterior_no_se_manda_solo() {
        let before = photo(vec![at(5, said(EntryKind::User, "cinco")), at(6, said(EntryKind::Assistant, "seis"))]);
        let slid = photo(vec![at(6, said(EntryKind::Assistant, "seis")), at(7, said(EntryKind::Assistant, "siete"))]);
        let got = delta(&before, &slid);
        assert!(got.removed.is_empty());
        assert_eq!(got.entries.len(), 1);
        assert_eq!(known(&before, slid.clone()), slid);
        // Algo anterior a lo que tiene (una página más atrás) no viaja por los parches.
        let longer = photo(vec![at(4, said(EntryKind::User, "cuatro")), before.entries[0].clone(), before.entries[1].clone()]);
        assert_eq!(diff(&before, &longer), Change::Nothing);
        assert_eq!(known(&before, longer), before);
    }

    #[test]
    fn al_volver_a_mirar_sigue_la_misma_conversacion_si_calza() {
        let left = |snapshot: &Snapshot| Some(Sent { snapshot: snapshot.clone(), epoch: "e".into(), rev: 7 });
        let before = photo(vec![at(5, said(EntryKind::User, "cinco")), at(6, said(EntryKind::Assistant, "seis"))]);
        // Creció (o la ventana se corrió) mientras no se miraba: el celular conserva lo suyo.
        let grown = photo(vec![at(6, said(EntryKind::Assistant, "seis")), at(7, said(EntryKind::Assistant, "siete"))]);
        assert_eq!(stamp(left(&before), &grown), ("e".into(), 8));
        // Otra fuente u otro contenido bajo la misma clave: de cero.
        let other = Snapshot { source: "b".into(), ..before.clone() };
        let mut shifted = before.clone();
        shifted.entries[0].entry.text = "otra".into();
        for now in [other, shifted] {
            let (epoch, rev) = stamp(left(&before), &now);
            assert!(epoch != "e" && rev == 1);
        }
        assert_eq!(stamp(None, &before).1, 1);
    }

    #[test]
    fn la_cola_viaja_solo_cuando_cambia() {
        let before = photo(vec![at(1, said(EntryKind::User, "uno"))]);
        let queued = Snapshot { queued: vec![QueuedPrompt { id: "1".into(), text: "y esto".into(), attachments: 2 }], ..before.clone() };
        assert_eq!(delta(&before, &queued).queued, Some(queued.queued.clone()));
        assert_eq!(delta(&queued, &before).queued, Some(Vec::new()));
    }

    #[test]
    fn un_parche_grande_se_parte_sin_perder_nada() {
        let big = "x".repeat(300 * 1024);
        let full = Delta {
            entries: (0..5).map(|n| at(n, said(EntryKind::Assistant, &big))).collect(),
            appends: vec![TextAppend { key: EntryKey { seq: 9, part: 0 }, text: big.clone() }],
            removed: vec![EntryKey { seq: 8, part: 0 }],
            queued: Some(Vec::new()),
        };
        let parts = batches(full);
        assert!(parts.len() >= 3);
        assert_eq!(parts.iter().map(|p| p.entries.len()).sum::<usize>(), 5);
        assert_eq!(parts.iter().map(|p| p.appends.len()).sum::<usize>(), 1);
        assert_eq!(parts[0].removed.len(), 1);
        assert!(parts[0].queued.is_some() && parts[1..].iter().all(|p| p.queued.is_none() && p.removed.is_empty()));
        assert!(parts.iter().all(|p| p.entries.iter().map(|e| weight(&e.entry).0).sum::<usize>() <= BATCH_TEXT));

        let mut entries: Vec<KeyedEntry> = (0..5).map(|n| at(n, said(EntryKind::Assistant, &big))).collect();
        assert!(newest_that_fit(&mut entries));
        assert_eq!(entries.iter().map(|e| e.key.seq).collect::<Vec<_>>(), vec![3, 4]);
    }

    #[test]
    fn un_texto_largo_se_parte_sin_perder_nada_y_solo_crece_el_ultimo_trozo() {
        let text = format!("{}\n\n```rust\n{}```\n\nfin", "Un párrafo con eñes.\n\n".repeat(6), "let a = 1;\n".repeat(20));
        let parts = split_text(&text, 80);
        assert!(parts.len() > 3);
        assert!(parts.iter().all(|p| p.len() <= 80 + 4), "{parts:?}");
        // Ningún trozo queda con un bloque de código abierto, y las líneas están todas.
        assert!(parts.iter().all(|p| p.matches("```").count() % 2 == 0), "{parts:?}");
        let lines = |text: &str| text.lines().filter(|l| !l.is_empty() && !l.starts_with("```")).map(str::to_string).collect::<Vec<_>>();
        assert_eq!(lines(&parts.join("\n")), lines(&text));
        // Mientras el texto crece, los trozos cerrados no cambian y el último solo se alarga.
        let mut before: Vec<String> = Vec::new();
        for end in (40..text.len()).filter(|end| text.is_char_boundary(*end)) {
            let now = split_text(text[..end].trim_end(), 80);
            for (n, part) in before.iter().enumerate().take(before.len().saturating_sub(2)) {
                assert_eq!(now.get(n), Some(part), "con {end} bytes");
            }
            before = now;
        }
    }

    #[test]
    fn la_salida_se_entrega_por_paginas_sin_cortar_caracteres() {
        let text = "añoño".repeat(3);
        let mut got = String::new();
        let mut offset = 0;
        loop {
            let (page, next, total) = text_page(&text, offset, 3);
            assert_eq!(total, text.len());
            got.push_str(page);
            let Some(next) = next else { break };
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(got, text);
        assert_eq!(text_page("año", 2, 1), ("ñ", Some(3), 4));
        assert_eq!(text_page("ab", 9, 0), ("", None, 2));
    }

    // --- El registro en disco ---

    struct Temp(std::path::PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("atic-watch-{}-{name}.jsonl", std::process::id()));
            std::fs::write(&path, "").unwrap();
            Self(path)
        }
        fn add(&self, line: Value) {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
            writeln!(file, "{line}").unwrap();
        }
        fn record(&self) -> Record {
            Record::at(self.0.clone(), false)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn user(uuid: &str, text: &str) -> Value {
        json!({ "type": "user", "uuid": uuid, "message": { "content": text } })
    }

    fn assistant(blocks: Value) -> Value {
        json!({ "type": "assistant", "message": { "content": blocks } })
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        assistant(json!([{ "type": "tool_use", "id": id, "name": name, "input": input }]))
    }

    fn result(id: &str, output: &str) -> Value {
        json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": output }] } })
    }

    fn texts(entries: &[KeyedEntry]) -> Vec<String> {
        entries.iter().map(|e| e.entry.tool.as_ref().map_or_else(|| e.entry.text.clone(), |t| t.id.clone())).collect()
    }

    #[test]
    fn el_registro_se_lee_hacia_atras_por_paginas_hasta_el_comienzo() {
        let file = Temp::new("paginas");
        file.add(user("u1", "primero"));
        file.add(json!({ "type": "user", "isMeta": true, "message": { "content": "interno" } }));
        file.add(assistant(json!([{ "type": "text", "text": "Voy" }, { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } }])));
        file.add(result("t1", "a.rs"));
        file.add(json!({ "type": "system", "subtype": "compact_boundary" }));
        file.add(json!({ "type": "user", "isCompactSummary": true, "message": { "content": "resumen" } }));
        // Una línea más larga que el tramo de lectura.
        file.add(assistant(json!([{ "type": "text", "text": "z".repeat(500) }])));
        file.add(user("u2", "segundo"));
        let record = file.record();

        let mut all = Vec::new();
        let mut before = None;
        loop {
            let page = disk_page(&record, before, 2, 2, 64);
            before = page.entries.first().map(|e| e.key);
            all.splice(0..0, page.entries);
            if !page.older {
                break;
            }
        }
        let compacted = crate::i18n::t("pill.code.view.compacted");
        assert_eq!(texts(&all), vec!["primero", "Voy", "t1", compacted, &"z".repeat(500), "segundo"]);
        // Las claves suben y el resultado quedó en la llamada, aunque cayera en otra página.
        assert!(all.windows(2).all(|pair| pair[0].key < pair[1].key));
        let tool = all[2].entry.tool.as_ref().unwrap();
        assert_eq!((tool.status, tool.detail.as_deref()), (ToolStatus::Done, Some("a.rs")));
        // Las mismas claves que leyendo todo de una vez.
        let whole = disk_page(&record, None, 100, 100, CHUNK);
        assert_eq!(whole.entries, all);
        assert!(!whole.older);
        assert_eq!(whole.end, record.len());
        assert_eq!(record.offset_of("u2"), Some(all[5].key.seq));
        assert!(disk_has_older(&record, "u2") && !disk_has_older(&record, "u1"));
    }

    #[test]
    fn lo_nuevo_del_registro_sale_como_parche() {
        let file = Temp::new("sigue");
        file.add(user("u1", "lista"));
        file.add(call("t1", "Bash", json!({ "command": "ls" })));
        let mut window = DiskWindow::load(file.record(), 0);
        let first = window.snapshot();
        assert_eq!(first.entries.len(), 2);
        assert!(matches!(window.poll(), Polled::Same));
        file.add(result("t1", "a.rs"));
        file.add(assistant(json!([{ "type": "text", "text": "Hay uno" }])));
        assert!(matches!(window.poll(), Polled::Changed));
        let got = delta(&first, &window.snapshot());
        assert_eq!(texts(&got.entries), vec!["t1", "Hay uno"]);
        assert_eq!(got.entries[0].key, first.entries[1].key);
        assert_eq!(got.entries[0].entry.tool.as_ref().unwrap().detail.as_deref(), Some("a.rs"));
        // El archivo se reescribió: claves nuevas.
        std::fs::write(&file.0, "").unwrap();
        file.add(user("u9", "otra"));
        assert!(matches!(window.poll(), Polled::Changed));
        assert_eq!(diff(&first, &window.snapshot()), Change::Reset);
    }

    #[test]
    fn lo_que_toca_un_archivo_con_claves_no_sale_del_pc() {
        let file = Temp::new("claves");
        file.add(call("t1", "Read", json!({ "file_path": "/repo/.env" })));
        file.add(result("t1", "TOKEN=abc123"));
        file.add(call("t2", "Edit", json!({ "file_path": "/repo/config/credentials.json", "old_string": "clave-vieja", "new_string": "clave-nueva" })));
        file.add(call("t3", "Bash", json!({ "command": "echo abc123 > .env.local" })));
        file.add(result("t3", "ok abc123"));
        file.add(call("t4", "Bash", json!({ "command": "grep -r TOKEN ." })));
        file.add(result("t4", "./.env:TOKEN=abc123\n./src/a.rs:let token = 1;"));
        let record = file.record();
        let page = disk_page(&record, None, 100, 100, CHUNK);
        let sent = serde_json::to_string(&page.entries).unwrap();
        assert!(!sent.contains("abc123") && !sent.contains("clave-"), "{sent}");
        assert!(sent.contains("let token = 1;"));
        for id in ["t1", "t2", "t3"] {
            let tool = record.tool(id).unwrap();
            assert_eq!((tool.detail.as_deref(), tool.diff.as_deref()), (Some(crate::agents::hidden()), None), "{id}");
        }
        assert!(!record.tool("t4").unwrap().detail.unwrap().contains("abc123"));
    }

    #[test]
    fn la_herramienta_completa_sale_entera_del_registro() {
        let file = Temp::new("entera");
        let long = "línea\n".repeat(20_000);
        file.add(call("t1", "Bash", json!({ "command": "cat grande.txt" })));
        file.add(result("t1", &long));
        let tool = file.record().tool("t1").unwrap();
        assert_eq!((tool.status, tool.detail.as_deref()), (ToolStatus::Done, Some(long.trim())));
        // En los parches va recortada y avisando.
        let page = disk_page(&file.record(), None, 10, 10, CHUNK);
        assert!(page.entries[0].entry.tool.as_ref().unwrap().truncated);
        assert_eq!(file.record().tool("otra"), None);
    }

    #[test]
    fn de_la_memoria_salen_las_ultimas_con_claves_despues_de_las_del_disco() {
        let entry = |text: &str| said(EntryKind::Assistant, text);
        let found = ChatEntries {
            start: 2,
            entries: vec![((0, 0), said(EntryKind::User, "primer pedido")), ((2, 0), entry("a")), ((3, 0), entry("b")), ((3, 1), entry("c"))],
            ..ChatEntries::default()
        };
        let keyed = from_memory(&found);
        assert_eq!(keyed.iter().map(|e| (e.key.seq - MEM_BASE, e.key.part)).collect::<Vec<_>>(), vec![(2, 0), (3, 0), (3, PART_STEP)]);
        let now = memory_snapshot(&found, "s1");
        assert!(now.older);
        assert_eq!(now.source, "m:s1");
    }
}
