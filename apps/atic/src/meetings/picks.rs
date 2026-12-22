//! Lo que se decide sin dibujar al elegir varias reuniones (`multi`) y al
//! eliminarlas: qué queda elegido, qué se puede hacer con cada una, cómo se
//! llaman los archivos exportados y el plazo de «Deshacer».
//!
//! Solo `std`: se prueba aparte, sin compilar la pill.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// --- Qué queda elegido ---------------------------------------------------------

/// Las reuniones elegidas, por id (no por posición: sobreviven a releer, a
/// ordenar y a que llegue otra). Se está eligiendo mientras haya alguna.
#[derive(Default, Debug)]
pub(super) struct Picks {
    ids: HashSet<String>,
    /// Lo elegido cuando se fijó el ancla: un tramo con ⇧ se suma a esto.
    base: HashSet<String>,
    /// Desde dónde mide ⇧.
    anchor: Option<String>,
    /// Hasta dónde llegó ⇧↑/↓.
    cursor: Option<String>,
}

fn at(visible: &[String], id: &str) -> Option<usize> {
    visible.iter().position(|v| v == id)
}

impl Picks {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// El ancla y el cursor quedan en `id`, con lo elegido hasta ahora de base.
    fn mark(&mut self, id: &str) {
        if self.ids.is_empty() {
            self.clear();
            return;
        }
        self.anchor = Some(id.to_string());
        self.cursor = Some(id.to_string());
        self.base = self.ids.clone();
    }

    /// ⌘clic, o un clic mientras se elige. `open`: la abierta, si se ve; al
    /// empezar a elegir ya se veía marcada, así que entra también.
    pub fn toggle(&mut self, id: &str, open: Option<&str>) {
        if self.ids.is_empty() {
            if let Some(open) = open.filter(|open| *open != id) {
                self.ids.insert(open.to_string());
            }
        }
        if !self.ids.remove(id) {
            self.ids.insert(id.to_string());
        }
        self.mark(id);
    }

    /// «Elegir varias» del menú de una fila: suma esa, sin quitar ninguna.
    pub fn add(&mut self, id: &str) {
        self.ids.insert(id.to_string());
        self.mark(id);
    }

    /// ⇧clic: el tramo entre el ancla y `id` según el orden que se ve. Sin
    /// nada elegido, el ancla es la abierta.
    pub fn range(&mut self, visible: &[String], id: &str, open: Option<&str>) {
        let Some(to) = at(visible, id) else {
            return;
        };
        if self.ids.is_empty() {
            self.clear();
        }
        let from = self
            .anchor
            .as_deref()
            .and_then(|a| at(visible, a))
            .or_else(|| open.and_then(|o| at(visible, o)))
            .unwrap_or(to);
        self.ids = self.base.clone();
        self.ids.extend(visible[from.min(to)..=from.max(to)].iter().cloned());
        self.anchor = Some(visible[from].clone());
        self.cursor = Some(id.to_string());
    }

    /// ⇧↑/⇧↓: mueve el extremo del tramo. Devuelve la fila a la que llegó,
    /// para dejarla a la vista.
    pub fn extend(&mut self, visible: &[String], delta: isize, open: Option<&str>) -> Option<String> {
        let first = visible.first()?;
        let picking = !self.ids.is_empty();
        let from = self
            .cursor
            .as_deref()
            .filter(|_| picking)
            .and_then(|c| at(visible, c))
            .or_else(|| open.and_then(|o| at(visible, o)));
        let to = match from {
            Some(from) => (from as isize + delta).clamp(0, visible.len() as isize - 1) as usize,
            None => 0,
        };
        let target = visible.get(to).unwrap_or(first).clone();
        // Sin ancla (nada elegido o filtrada), parte desde donde estaba.
        if picking && self.anchor.as_deref().and_then(|a| at(visible, a)).is_none() {
            self.anchor = from.map(|from| visible[from].clone());
        }
        self.range(visible, &target, open);
        Some(target)
    }

    /// ⌘A: todas las que se ven.
    pub fn all(&mut self, visible: &[String], open: Option<&str>) {
        self.clear();
        let Some(anchor) = open.filter(|o| at(visible, o).is_some()).map(str::to_string).or_else(|| visible.first().cloned())
        else {
            return;
        };
        self.ids = visible.iter().cloned().collect();
        self.anchor = Some(anchor.clone());
        self.cursor = Some(anchor);
    }

    /// Al moverse con ↑/↓ mientras se elige, ⇧ sigue desde ahí.
    pub fn point_at(&mut self, id: &str) {
        if !self.ids.is_empty() {
            self.mark(id);
        }
    }

    /// Lo que dejó de verse (una búsqueda, una eliminada) sale de la selección.
    pub fn retain(&mut self, visible: &HashSet<&str>) {
        self.ids.retain(|id| visible.contains(id.as_str()));
        self.base.retain(|id| visible.contains(id.as_str()));
        self.anchor = self.anchor.take().filter(|id| visible.contains(id.as_str()));
        self.cursor = self.cursor.take().filter(|id| visible.contains(id.as_str()));
        if self.ids.is_empty() {
            self.clear();
        }
    }
}

// --- Qué se puede hacer con cada una ---------------------------------------------

/// Lo que se sabe de una elegida.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Facts {
    pub audio: bool,
    pub transcript: bool,
    /// Espera su turno para transcribirse.
    pub queued: bool,
    /// Tiene un trabajo en marcha (o en la cola).
    pub running: bool,
    /// Grabándose, transcribiéndose o resumiéndose.
    pub busy: bool,
}

impl Facts {
    pub fn can_transcribe(self) -> bool {
        self.audio && !self.transcript && !self.queued && !self.running && !self.busy
    }

    /// Una que solo espera su turno sí: sale de la cola. Las demás con un
    /// trabajo en marcha escribirían en una carpeta que se va a borrar.
    pub fn can_delete(self) -> bool {
        self.queued || (!self.running && !self.busy)
    }

    /// Tiene algo que escribir en un documento.
    pub fn can_export(self) -> bool {
        self.transcript
    }
}

/// Por qué no hay ninguna que transcribir (para el globito del botón).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Blocker {
    /// Todas tienen transcripción.
    Done,
    /// Alguna ya espera o se está haciendo.
    Waiting,
    /// Las que faltan no tienen audio.
    NoAudio,
}

/// `None` si alguna se puede transcribir.
pub(super) fn transcribe_blocker(facts: &[Facts]) -> Option<Blocker> {
    if facts.iter().any(|f| f.can_transcribe()) {
        return None;
    }
    Some(if facts.iter().any(|f| f.queued || f.running || f.busy) {
        Blocker::Waiting
    } else if facts.iter().all(|f| f.transcript) {
        Blocker::Done
    } else {
        Blocker::NoAudio
    })
}

/// Al eliminar la abierta, cuál toma su lugar: la primera que queda hacia abajo
/// y, si no hay, hacia arriba.
pub(super) fn neighbor<'a>(visible: &'a [String], open: &str, gone: &HashSet<&str>) -> Option<&'a str> {
    let from = at(visible, open)?;
    let stays = |id: &&String| !gone.contains(id.as_str());
    visible[from..]
        .iter()
        .find(stays)
        .or_else(|| visible[..from].iter().rev().find(stays))
        .map(String::as_str)
}

// --- Nombres de los archivos exportados ------------------------------------------

/// Lo más largo de un nombre, en bytes: macOS admite 255 y todavía faltan la
/// extensión y el « (2)».
const STEM_BYTES: usize = 180;
const STEM_CHARS: usize = 80;

/// El título como nombre de archivo, sin extensión: sin lo que Windows no
/// admite, sin puntos en los bordes (en Mac quedaría oculto) y sin sus nombres
/// reservados. Vacío si no queda nada.
pub(super) fn file_stem(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut stem = String::new();
    for c in clean.trim_start_matches(['.', ' ']).chars().take(STEM_CHARS) {
        if stem.len() + c.len_utf8() > STEM_BYTES {
            break;
        }
        stem.push(c);
    }
    let stem = stem.trim_end_matches(['.', ' ']);
    if reserved(stem) {
        format!("_{stem}")
    } else {
        stem.to_string()
    }
}

/// `CON`, `NUL`, `COM1`…: Windows no los admite, ni con extensión.
fn reserved(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.ends_with(|c: char| c.is_ascii_digit() && c != '0'))
}

/// `acta.pdf` → `acta (2).pdf` con `n` = 2.
pub(super) fn numbered(name: &str, n: usize) -> String {
    if n < 2 {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

/// Aparta en `dir` un archivo nuevo para `name` (o `name (2)`…): lo crea vacío,
/// así nunca se escribe sobre uno que ya estaba.
pub(super) fn reserve(dir: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 1..10_000 {
        let path = dir.join(numbered(name, n));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

// --- El plazo de «Deshacer» ------------------------------------------------------

/// Lo eliminado que todavía se puede devolver, con un solo plazo para todo: cada
/// eliminación se suma y lo reinicia; con el cursor encima del aviso se detiene.
pub(super) struct Bin<T> {
    items: Vec<T>,
    /// Lo que quedaba la última vez que la cuenta partió o se detuvo.
    left: Duration,
    since: Instant,
    held: bool,
    /// Cambia con cada movimiento del plazo: un temporizador viejo no vale.
    generation: u64,
}

impl<T> Default for Bin<T> {
    fn default() -> Self {
        Self { items: Vec::new(), left: Duration::ZERO, since: Instant::now(), held: false, generation: 0 }
    }
}

impl<T> Bin<T> {
    pub fn items(&self) -> &[T] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn held(&self) -> bool {
        self.held
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn add(&mut self, items: impl IntoIterator<Item = T>, ttl: Duration, now: Instant) {
        self.items.extend(items);
        self.left = ttl;
        self.since = now;
        self.generation += 1;
    }

    /// Lo que le queda.
    pub fn remaining(&self, now: Instant) -> Duration {
        if self.held {
            self.left
        } else {
            self.left.saturating_sub(now.saturating_duration_since(self.since))
        }
    }

    /// Detiene o sigue la cuenta. `false` si ya estaba así.
    pub fn hold(&mut self, held: bool, now: Instant) -> bool {
        if held == self.held || (held && self.items.is_empty()) {
            return false;
        }
        self.left = self.remaining(now);
        self.since = now;
        self.held = held;
        self.generation += 1;
        true
    }

    /// Saca todo: para borrarlo o para devolverlo.
    pub fn take(&mut self) -> Vec<T> {
        self.held = false;
        self.left = Duration::ZERO;
        self.generation += 1;
        std::mem::take(&mut self.items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<String> {
        ["a", "b", "c", "d", "e"].map(String::from).to_vec()
    }

    fn picked(p: &Picks) -> Vec<&str> {
        let mut ids: Vec<&str> = p.ids.iter().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn sumar_y_quitar_de_a_una() {
        let mut p = Picks::default();
        // Al empezar, la abierta ya se veía marcada: entra con la del ⌘clic.
        p.toggle("c", Some("a"));
        assert_eq!(picked(&p), ["a", "c"]);
        p.toggle("e", Some("a"));
        assert_eq!(picked(&p), ["a", "c", "e"]);
        p.toggle("a", Some("a"));
        assert_eq!(picked(&p), ["c", "e"]);
        p.toggle("c", Some("a"));
        p.toggle("e", Some("a"));
        assert!(p.is_empty());
        // ⌘clic en la abierta: solo ella.
        p.toggle("a", Some("a"));
        assert_eq!(picked(&p), ["a"]);
    }

    #[test]
    fn el_menu_suma_sin_quitar() {
        let mut p = Picks::default();
        p.add("b");
        p.add("b");
        p.add("d");
        assert_eq!(picked(&p), ["b", "d"]);
    }

    #[test]
    fn el_tramo_sale_del_orden_que_se_ve() {
        let mut p = Picks::default();
        p.range(&rows(), "d", Some("b"));
        assert_eq!(picked(&p), ["b", "c", "d"]);
        // Otro ⇧clic cambia el tramo, desde la misma ancla.
        p.range(&rows(), "a", Some("b"));
        assert_eq!(picked(&p), ["a", "b"]);
        // En otro orden, el tramo es otro.
        let reordered: Vec<String> = ["e", "b", "a", "d", "c"].map(String::from).to_vec();
        p.range(&reordered, "c", Some("b"));
        assert_eq!(picked(&p), ["a", "b", "c", "d"]);
    }

    #[test]
    fn el_tramo_se_suma_a_lo_elegido_de_a_una() {
        let mut p = Picks::default();
        p.toggle("a", None);
        p.toggle("c", None);
        p.range(&rows(), "e", None);
        assert_eq!(picked(&p), ["a", "c", "d", "e"]);
        p.range(&rows(), "c", None);
        assert_eq!(picked(&p), ["a", "c"]);
    }

    #[test]
    fn al_vaciarse_el_ancla_vuelve_a_ser_la_abierta() {
        let mut p = Picks::default();
        p.toggle("e", None);
        p.toggle("e", None);
        p.range(&rows(), "b", Some("a"));
        assert_eq!(picked(&p), ["a", "b"]);
    }

    #[test]
    fn con_mayusculas_y_flechas_se_estira_y_se_encoge() {
        let mut p = Picks::default();
        assert_eq!(p.extend(&rows(), 1, Some("b")).as_deref(), Some("c"));
        assert_eq!(picked(&p), ["b", "c"]);
        p.extend(&rows(), 1, Some("b"));
        assert_eq!(picked(&p), ["b", "c", "d"]);
        p.extend(&rows(), -1, Some("b"));
        p.extend(&rows(), -1, Some("b"));
        p.extend(&rows(), -1, Some("b"));
        assert_eq!(picked(&p), ["a", "b"]);
        // En el borde no se pasa.
        p.extend(&rows(), -1, Some("b"));
        assert_eq!(picked(&p), ["a", "b"]);
        // Tras moverse con ↑/↓, sigue desde ahí sin soltar lo anterior.
        p.point_at("d");
        p.extend(&rows(), 1, Some("d"));
        assert_eq!(picked(&p), ["a", "b", "d", "e"]);
        assert_eq!(Picks::default().extend(&[], 1, None), None);
    }

    #[test]
    fn elegir_todas() {
        let mut p = Picks::default();
        p.all(&rows(), Some("c"));
        assert_eq!(p.len(), 5);
        p.range(&rows(), "d", Some("c"));
        assert_eq!(picked(&p), ["c", "d"]);
        p.all(&[], None);
        assert!(p.is_empty());
    }

    #[test]
    fn lo_que_se_deja_de_ver_sale_de_la_seleccion() {
        let mut p = Picks::default();
        p.toggle("a", None);
        p.toggle("c", None);
        p.range(&rows(), "d", None);
        p.retain(&HashSet::from(["a", "b", "d"]));
        assert_eq!(picked(&p), ["a", "d"]);
        // El ancla se fue con la búsqueda: el tramo parte de la abierta, y lo
        // filtrado no vuelve.
        p.range(&rows(), "b", Some("a"));
        assert_eq!(picked(&p), ["a", "b"]);
        p.retain(&HashSet::from(["e"]));
        assert!(p.is_empty() && p.anchor.is_none() && p.base.is_empty());
    }

    fn facts(audio: bool, transcript: bool, queued: bool, running: bool, busy: bool) -> Facts {
        Facts { audio, transcript, queued, running, busy }
    }

    #[test]
    fn que_se_puede_transcribir_y_borrar() {
        let fresh = facts(true, false, false, false, false);
        let done = facts(true, true, false, false, false);
        let queued = facts(true, false, true, true, false);
        let working = facts(true, false, false, true, true);
        let elsewhere = facts(true, false, false, false, true);
        let silent_file = facts(false, false, false, false, false);
        assert!(fresh.can_transcribe() && fresh.can_delete() && !fresh.can_export());
        assert!(!done.can_transcribe() && done.can_delete() && done.can_export());
        assert!(!queued.can_transcribe() && queued.can_delete());
        assert!(!working.can_delete() && !working.can_transcribe());
        assert!(!elsewhere.can_delete() && !elsewhere.can_transcribe());
        assert!(!silent_file.can_transcribe() && silent_file.can_delete());

        assert_eq!(transcribe_blocker(&[done, fresh]), None);
        assert_eq!(transcribe_blocker(&[done, done]), Some(Blocker::Done));
        assert_eq!(transcribe_blocker(&[done, queued]), Some(Blocker::Waiting));
        assert_eq!(transcribe_blocker(&[done, silent_file]), Some(Blocker::NoAudio));
    }

    #[test]
    fn la_vecina_de_la_abierta() {
        let rows = rows();
        assert_eq!(neighbor(&rows, "b", &HashSet::from(["b", "c"])), Some("d"));
        assert_eq!(neighbor(&rows, "e", &HashSet::from(["e", "d"])), Some("c"));
        assert_eq!(neighbor(&rows, "a", &HashSet::from(["a", "b", "c", "d", "e"])), None);
        assert_eq!(neighbor(&rows, "x", &HashSet::new()), None);
    }

    #[test]
    fn nombres_validos_en_windows_y_en_mac() {
        assert_eq!(file_stem("Plan: Q4 / 2026?"), "Plan Q4 2026");
        assert_eq!(file_stem("  ...  "), "");
        assert_eq!(file_stem(".notas."), "notas");
        assert_eq!(file_stem("CON"), "_CON");
        assert_eq!(file_stem("lpt1.acta"), "_lpt1.acta");
        assert_eq!(file_stem("Conversación"), "Conversación");
        assert_eq!(file_stem("COM0"), "COM0");
        let emoji = file_stem(&"🎙".repeat(100));
        assert!(emoji.len() <= STEM_BYTES && !emoji.is_empty());
        assert_eq!(file_stem(&"ñ".repeat(100)).chars().count(), STEM_CHARS);
    }

    #[test]
    fn los_nombres_repetidos_se_numeran() {
        assert_eq!(numbered("acta.pdf", 1), "acta.pdf");
        assert_eq!(numbered("acta.pdf", 2), "acta (2).pdf");
        assert_eq!(numbered("v1.2 final.md", 3), "v1.2 final (3).md");
        assert_eq!(numbered("sin", 2), "sin (2)");
    }

    #[test]
    fn apartar_no_pisa_lo_que_ya_estaba() {
        let dir = std::env::temp_dir().join(format!("atic-picks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("acta.md"), "mía").unwrap();
        let second = reserve(&dir, "acta.md").unwrap();
        let third = reserve(&dir, "acta.md").unwrap();
        assert_eq!(second, dir.join("acta (2).md"));
        assert_eq!(third, dir.join("acta (3).md"));
        assert_eq!(std::fs::read_to_string(dir.join("acta.md")).unwrap(), "mía");
        assert!(reserve(&dir.join("no-existe"), "acta.md").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn las_eliminadas_se_suman_y_reinician_el_plazo() {
        let ttl = Duration::from_secs(12);
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        let mut bin = Bin::default();
        bin.add(["a"], ttl, start);
        assert_eq!(bin.remaining(after(5)), Duration::from_secs(7));
        let first = bin.generation();
        bin.add(["b", "c"], ttl, after(5));
        assert_eq!(bin.items(), ["a", "b", "c"]);
        assert_eq!(bin.remaining(after(5)), ttl);
        assert_ne!(bin.generation(), first);
        assert_eq!(bin.remaining(after(60)), Duration::ZERO);
        assert_eq!(bin.take(), ["a", "b", "c"]);
        assert!(bin.is_empty());
    }

    #[test]
    fn con_el_cursor_encima_la_cuenta_se_detiene() {
        let ttl = Duration::from_secs(12);
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        let mut bin = Bin::default();
        // Sin nada que devolver no hay qué detener.
        assert!(!bin.hold(true, start));
        bin.add(["a"], ttl, start);
        assert!(bin.hold(true, after(4)));
        assert!(!bin.hold(true, after(6)));
        assert_eq!(bin.remaining(after(100)), Duration::from_secs(8));
        // Otra eliminación mientras se mira: plazo entero y sigue detenida.
        bin.add(["b"], ttl, after(100));
        assert!(bin.held());
        assert_eq!(bin.remaining(after(200)), ttl);
        assert!(bin.hold(false, after(200)));
        assert_eq!(bin.remaining(after(203)), Duration::from_secs(9));
        // Al vaciarse no queda detenida para la próxima.
        bin.hold(true, after(203));
        bin.take();
        assert!(!bin.held());
    }
}
