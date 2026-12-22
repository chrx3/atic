//! Lo que la lista muestra (buscar, ordenar) y los encabezados que quedan
//! pegados arriba.
//!
//! La búsqueda mira el título y también lo que se dijo y lo que se resumió:
//! al releer la lista se arma (fuera del hilo de UI) un índice con el texto de
//! cada reunión, normalizado sin tildes ni mayúsculas. Coinciden las reuniones
//! que tienen todas las palabras, en el título o en el contenido; las que
//! coinciden por contenido muestran el pedazo donde aparece.
//!
//! El índice guarda la fecha de los archivos: al releer solo se vuelve a leer
//! lo que cambió.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use atic_core::Recording;
use chrono::{Local, NaiveDate};
use gpui::{
    actions, div, point, prelude::*, px, svg, AnyElement, App, ClickEvent, Context, Entity,
    Focusable, FontWeight, HighlightStyle, KeyBinding, NoAction, ScrollHandle, SharedString,
    StyledText, Subscription, Window,
};

use super::data::Source;
use super::order::{self, Slot, SortBy, TitleKind};
use super::query;
use super::row_peek::{self, Preview};
use super::summary::{self, Block as SummaryBlock, Section};
use super::text::{self, Block};
use super::{find, hsla, MeetingsView, Tab, FAINT, KEY_CONTEXT, MUTED, TEXT};
use crate::i18n::{t, tf};
use crate::text_input::{self, TextInput};

actions!(meetings_search, [FocusSearch, ClearSearch, LeaveSearch]);

/// El campo de búsqueda: Esc lo limpia, Enter vuelve a la lista. Las flechas
/// ↑/↓ siguen hacia la lista (recorren lo filtrado).
const SEARCH_CONTEXT: &str = "MeetingsSearch";

pub fn bind_keys(cx: &mut App) {
    let search = Some(SEARCH_CONTEXT);
    cx.bind_keys([
        // Ctrl+F es de la transcripción.
        KeyBinding::new(&crate::keymap::primary("ctrl-k"), FocusSearch, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", ClearSearch, search),
        KeyBinding::new("enter", LeaveSearch, search),
        // Escribiendo, el espacio es un espacio (no ▶) y Ctrl+Z no resucita
        // una reunión borrada.
        KeyBinding::new("space", NoAction, search),
        KeyBinding::new(&crate::keymap::primary("ctrl-z"), NoAction, search),
    ]);
}

/// El pozo del buscador: más oscuro que el panel (como los campos de Ajustes).
const FIELD: u32 = crate::theme::SUNKEN;
const FIELD_H: f32 = 34.0;

// --- Texto -------------------------------------------------------------------------

/// Una letra en minúscula y sin tilde. Siempre una letra por letra: así una
/// posición en el texto normalizado es la misma en el original.
fn fold(c: char) -> char {
    let lower = c.to_lowercase().next().unwrap_or(c);
    match lower {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        c if c.is_whitespace() => ' ',
        c => c,
    }
}

pub(crate) fn normalize(text: &str) -> String {
    text.chars().map(fold).collect()
}

/// Lo escrito, palabra por palabra: normalizadas y sin signos en los bordes.
fn words(query: &str) -> Vec<String> {
    normalize(query)
        .split(' ')
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// Las palabras buscadas, sin repetidas.
pub(crate) fn terms(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in words(query) {
        if !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

/// El texto de una reunión para buscar: el resumen y después lo que se dijo,
/// en una sola línea.
pub(crate) fn doc_text(sections: &[Section], blocks: &[Block]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for section in sections {
        for block in &section.blocks {
            match block {
                SummaryBlock::Paragraph(text) => parts.push(text),
                SummaryBlock::List { items, .. } => parts.extend(items.iter().map(|i| i.text.as_str())),
            }
        }
    }
    parts.extend(blocks.iter().map(|b| b.text.as_str()));
    let joined = parts.join(" · ");
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lo indexado de una reunión.
pub(crate) struct Doc {
    stamp: Stamp,
    text: String,
    norm: String,
    /// El comienzo del resumen o, si no hay, de lo que se dijo: la segunda línea
    /// de la fila (ver `row_peek::pick`).
    pub(super) line: Option<SharedString>,
    /// Transcrita, pero sin nada que alguien haya dicho.
    pub(super) silent: bool,
}

/// Las fechas de la transcripción y del resumen al leerlos.
type Stamp = (Option<SystemTime>, Option<SystemTime>);

impl Doc {
    pub(crate) fn new(text: String) -> Self {
        Self { stamp: (None, None), norm: normalize(&text), text, line: None, silent: false }
    }
}

/// El pedazo del contenido donde aparece lo buscado; `marks` son rangos (en
/// bytes de `text`) de las palabras encontradas.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Snippet {
    pub text: String,
    pub marks: Vec<Range<usize>>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Hit {
    Title,
    Content(Snippet),
}

/// ¿Coincide? Todas las palabras tienen que estar en el título o en el
/// contenido. Si alguna está solo en el contenido, va el pedazo donde aparece
/// primero.
pub(crate) fn find(title: &str, doc: Option<&Doc>, terms: &[String]) -> Option<Hit> {
    let title = normalize(title);
    let mut first: Option<usize> = None;
    for term in terms {
        if title.contains(term.as_str()) {
            continue;
        }
        let at = doc?.norm.find(term.as_str())?;
        first = Some(first.map_or(at, |b| b.min(at)));
    }
    match (first, doc) {
        (Some(at), Some(doc)) => Some(Hit::Content(snippet(&doc.text, &doc.norm, at, terms))),
        _ => Some(Hit::Title),
    }
}

/// Como `find`, para la lista: una fecha buscada también calza con la del audio
/// o la de agregada (`dates`).
fn find_listed(title: &str, doc: Option<&Doc>, asked: &[query::Clause], dates: &[NaiveDate]) -> Option<Hit> {
    let words = query::pending(asked, dates);
    if words.is_empty() {
        return (!asked.is_empty()).then_some(Hit::Title);
    }
    find(title, doc, &words)
}

/// Los días por los que se encuentra una reunión: el del audio y el de agregada.
fn dates(rec: &Recording) -> [NaiveDate; 2] {
    [rec.started_at.with_timezone(&Local).date_naive(), rec.added().with_timezone(&Local).date_naive()]
}

/// Lo que se lee del resumen, en el orden en que se ve.
fn summary_texts(sections: &[Section]) -> Vec<&str> {
    let mut out = Vec::new();
    for block in sections.iter().flat_map(|s| &s.blocks) {
        match block {
            SummaryBlock::Paragraph(text) => out.push(text.as_str()),
            SummaryBlock::List { items, .. } => out.extend(items.iter().map(|i| i.text.as_str())),
        }
    }
    out
}

/// Letras de contexto antes de lo encontrado y largo del pedazo: una línea
/// de la fila (~280 px a 12 px son unas 48 letras), con margen para las
/// anchas y para no partir palabras.
const BEFORE: usize = 14;
const SNIPPET: usize = 44;

/// El pedazo de `text` alrededor de `at` (posición en bytes de `norm`), sin
/// cortar palabras, con «…» donde sigue y las palabras marcadas.
pub(super) fn snippet(text: &str, norm: &str, at: usize, terms: &[String]) -> Snippet {
    let at_char = norm[..at].chars().count();
    let mut start = at_char.saturating_sub(BEFORE);
    let window: Vec<char> = text.chars().skip(start).take(SNIPPET + BEFORE).collect();
    let mut from = 0;
    if start > 0 {
        // Desde la palabra siguiente, si hay una antes de lo encontrado.
        if let Some(space) = window[..at_char - start].iter().position(|c| *c == ' ') {
            from = space + 1;
        }
    }
    // Ni espacios ni el «·» que separa partes al comienzo.
    while start > 0 && window.get(from).is_some_and(|c| *c == ' ' || *c == '·') && from < at_char - start {
        from += 1;
    }
    start += from;
    let mut chars: Vec<char> = window[from..].to_vec();
    let cut = chars.len() > SNIPPET;
    let more = cut || start + chars.len() < text.chars().count();
    if cut {
        chars.truncate(SNIPPET);
        // Sin dejar media palabra, pero sin comerse lo encontrado.
        let found_end = (at_char - start + 1).min(chars.len());
        if let Some(space) = chars[found_end..].iter().rposition(|c| *c == ' ') {
            chars.truncate(found_end + space);
        }
    }
    while chars.last().is_some_and(|c| *c == ' ' || *c == '·') {
        chars.pop();
    }

    // Las marcas se buscan en el pedazo normalizado (misma cantidad de letras).
    let folded: Vec<char> = chars.iter().map(|c| fold(*c)).collect();
    let mut spans: Vec<Range<usize>> = Vec::new();
    for term in terms {
        let needle: Vec<char> = term.chars().collect();
        if needle.is_empty() || needle.len() > folded.len() {
            continue;
        }
        for i in 0..=folded.len() - needle.len() {
            if folded[i..i + needle.len()] == needle[..] {
                spans.push(i..i + needle.len());
            }
        }
    }
    spans.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }

    let lead = if start > 0 { "…" } else { "" };
    let mut out = String::from(lead);
    let mut offsets = Vec::with_capacity(chars.len() + 1);
    for c in &chars {
        offsets.push(out.len());
        out.push(*c);
    }
    offsets.push(out.len());
    // Tras un punto final, la frase ya cerró: sin «…» pegado.
    if more && !chars.last().is_some_and(|c| matches!(c, '.' | '!' | '?')) {
        out.push('…');
    }
    let marks = merged.into_iter().map(|r| offsets[r.start]..offsets[r.end]).collect();
    Snippet { text: out, marks }
}

// --- Índice ------------------------------------------------------------------------

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Lee lo que cambió desde `old` (en un hilo aparte).
fn build_index(source: Source, ids: Vec<String>, old: Arc<HashMap<String, Arc<Doc>>>) -> HashMap<String, Arc<Doc>> {
    let mut docs = HashMap::with_capacity(ids.len());
    for id in ids {
        let stamp: Stamp = match source.paths() {
            Some(paths) => (modified(&paths.transcript_path(&id)), modified(&paths.summary_path(&id))),
            None => (None, None),
        };
        if let Some(doc) = old.get(&id).filter(|d| d.stamp == stamp) {
            docs.insert(id, doc.clone());
            continue;
        }
        let sections = source
            .summary(&id)
            .ok()
            .flatten()
            .map(|s| summary::parse(&s.body, t("page.summary.title")))
            .unwrap_or_default();
        let transcript = source.transcript(&id).ok().flatten();
        let blocks = transcript.as_ref().map(|t| text::blocks(&t.segments)).unwrap_or_default();
        let mut doc = Doc::new(doc_text(&sections, &blocks));
        doc.stamp = stamp;
        match row_peek::pick(&sections, &blocks, transcript.is_some()) {
            Preview::Summary(line) | Preview::Transcript(line) => doc.line = Some(line.into()),
            Preview::Silent => doc.silent = true,
            Preview::Nothing => {}
        }
        docs.insert(id, Arc::new(doc));
    }
    docs
}

// --- Estado --------------------------------------------------------------------------

/// El título como sale en la lista: el de fábrica y los nombres de archivo de
/// WhatsApp no dicen nada (ver `order::title_kind`).
pub(super) fn list_title(title: &str) -> String {
    match order::title_kind(title) {
        TitleKind::Factory => t("pill.meetings.list.recording").into(),
        TitleKind::WhatsApp => t("pill.meetings.list.whatsapp").into(),
        TitleKind::Own => title.into(),
    }
}

/// Los textos de una fila, armados al cambiar los datos, el orden o la
/// búsqueda: así no se rehacen en cada cuadro.
#[derive(Clone)]
pub(super) struct RowText {
    /// El título verdadero con que se armó `title`: al renombrar cambia antes de releer.
    pub raw: SharedString,
    pub title: SharedString,
    /// La hora (en grupos por día) o la fecha corta (por nombre y duración).
    pub when: SharedString,
    pub duration: SharedString,
    /// «audio del 11 dic», en las que llegaron después de grabarse.
    pub audio_of: Option<SharedString>,
}

impl RowText {
    pub(super) fn new(rec: &Recording, by: SortBy, today: NaiveDate) -> Self {
        let started = rec.started_at.with_timezone(&Local);
        let later = rec.arrived_later();
        let when = match by {
            // Ordenando por agregadas, la hora es la de cuando llegó.
            SortBy::Added if later => rec.added().with_timezone(&Local).format("%H:%M").to_string(),
            SortBy::Added | SortBy::Date => started.format("%H:%M").to_string(),
            SortBy::Name | SortBy::Duration => text::short_date(started.date_naive(), today),
        };
        Self {
            raw: rec.title.clone().into(),
            title: list_title(&rec.title).into(),
            when: when.into(),
            duration: text::duration(rec.duration_secs).into(),
            audio_of: later.then(|| {
                let date = text::short_date(started.date_naive(), today);
                tf("pill.meetings.list.audioOf", &[("date", &date)]).into()
            }),
        }
    }
}

#[derive(Default)]
pub(super) struct Search {
    input: Option<Entity<TextInput>>,
    _changed: Option<Subscription>,
    terms: Vec<String>,
    /// Lo escrito con las repetidas y en orden: de ahí salen las fechas.
    words: Vec<String>,
    /// La reunión y lo buscado con que ya se fue a donde coincide (ver `sync_aim`).
    aimed: Option<(String, Vec<String>)>,
    /// Lo que se resalta en el resumen de esa reunión.
    mark: Option<find::SummaryMark>,
    docs: Arc<HashMap<String, Arc<Doc>>>,
    /// Sube con cada relectura: un índice que llega tarde se descarta.
    epoch: u64,
    /// Las filas que se ven, en orden (índices en `items`); todas sin búsqueda.
    visible: Vec<usize>,
    /// Los hijos del scroll: esas filas con sus encabezados.
    slots: Vec<Slot>,
    /// Los textos de cada reunión, por su índice en `items`.
    pub(super) rows: Vec<RowText>,
    pub(super) sort: SortBy,
    snippets: HashMap<usize, Snippet>,
    pub(super) scroll: ScrollHandle,
}

impl Search {
    /// La reunión se abre de nuevo desde arriba: se vuelve a ir a lo buscado.
    pub(super) fn forget_aim(&mut self) {
        self.aimed = None;
        self.mark = None;
    }
}

impl MeetingsView {
    pub(super) fn install_search(&mut self, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextInput::new(t("page.common.search"), hsla(TEXT), hsla(MUTED), hsla(TEXT), cx));
        let changed = cx.subscribe(&input, |v, input, _: &text_input::Changed, cx| {
            let text = input.read(cx).text().to_string();
            let words = words(&text);
            if words != v.search.words {
                v.search.terms = terms(&text);
                v.search.words = words;
                v.search.scroll.set_offset(point(px(0.), px(0.)));
                v.apply_search(true, cx);
            }
        });
        // `PILL_MEETINGS_QUERY=…` (solo en debug): abre buscando, para una captura.
        if let Some(query) = std::env::var("PILL_MEETINGS_QUERY").ok().filter(|_| cfg!(debug_assertions)) {
            input.update(cx, |input, cx| {
                input.set_text(query, cx);
                cx.emit(text_input::Changed);
            });
        }
        self.search.input = Some(input);
        self.search._changed = Some(changed);
    }

    /// Tras releer la lista: se filtra al tiro con lo que hay y el índice se
    /// pone al día por detrás.
    pub(super) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.apply_search(false, cx);
        let source = match self.source.as_ref() {
            Some(source) => match source.paths() {
                Some(paths) => Source::Atic(paths.clone()),
                None => Source::Demo,
            },
            None => return,
        };
        self.search.epoch += 1;
        let epoch = self.search.epoch;
        let ids: Vec<String> = self.items.iter().map(|r| r.id.clone()).collect();
        let old = self.search.docs.clone();
        cx.spawn(async move |this, cx| {
            let docs = cx.background_spawn(async move { build_index(source, ids, old) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.search.epoch != epoch {
                    return;
                }
                v.search.docs = Arc::new(docs);
                if !v.search.terms.is_empty() {
                    v.apply_search(false, cx);
                }
                // La segunda línea de las filas sale del índice.
                cx.notify();
            });
        })
        .detach();
    }

    /// Recalcula lo que se ve y en qué orden. `follow`: si la elegida quedó
    /// fuera, se elige la primera que coincide (al escribir; al releer no se
    /// mueve nada).
    pub(super) fn apply_search(&mut self, follow: bool, cx: &mut Context<Self>) {
        let search = &mut self.search;
        search.snippets.clear();
        search.visible.clear();
        let order = order::arrange(&self.items, search.sort, list_title);
        if search.terms.is_empty() {
            search.visible = order;
        } else {
            let asked = query::clauses(&search.words, crate::i18n::english(), Local::now().date_naive());
            for ix in order {
                let rec = &self.items[ix];
                match find_listed(&rec.title, search.docs.get(&rec.id).map(|d| &**d), &asked, &dates(rec)) {
                    Some(Hit::Title) => search.visible.push(ix),
                    Some(Hit::Content(snippet)) => {
                        search.visible.push(ix);
                        search.snippets.insert(ix, snippet);
                    }
                    None => {}
                }
            }
        }
        search.slots = order::slots(&self.items, &search.visible, search.sort, list_title);
        let today = Local::now().date_naive();
        search.rows = self.items.iter().map(|rec| RowText::new(rec, search.sort, today)).collect();
        let first = search.visible.first().copied();
        let outside = !self.selected.is_some_and(|ix| self.search.visible.contains(&ix));
        if follow && outside && first.is_some() {
            self.load_detail(first, true);
        }
        cx.notify();
    }

    /// Con una búsqueda activa, la reunión elegida se abre donde coincide: en
    /// la transcripción con su buscador puesto o, si solo está en el resumen,
    /// ahí resaltado. Se llama antes de dibujar y actúa una sola vez por
    /// reunión y búsqueda: al volver a ella no la mueve. No toca el foco.
    pub(super) fn sync_aim(&mut self, cx: &mut Context<Self>) {
        if self.search.terms.is_empty() {
            self.search.forget_aim();
            self.drop_aimed_find(cx);
            return;
        }
        let Some(ix) = self.selected else {
            return;
        };
        let (Some(rec), Some(detail)) = (self.items.get(ix), self.detail.as_ref()) else {
            return;
        };
        if self.search.aimed.as_ref().is_some_and(|(id, words)| *id == detail.id && *words == self.search.words) {
            return;
        }
        // Filtrada fuera (o el índice aún no llega): no hay a dónde ir.
        if !self.search.visible.contains(&ix) {
            self.search.mark = None;
            self.drop_aimed_find(cx);
            return;
        }
        let asked = query::clauses(&self.search.words, crate::i18n::english(), Local::now().date_naive());
        let title = normalize(&rec.title);
        // Lo que coincide por el título o la fecha no está «en» ningún lado.
        let mut inside = query::pending(&asked, &dates(rec));
        inside.retain(|word| !title.contains(word.as_str()));
        let (mut spoken, mut written) = (None, None);
        if !inside.is_empty() {
            let phrases = [self.search.words.join(" "), inside.join(" ")];
            let said: Vec<&str> = detail.blocks.iter().map(|b| b.text.as_str()).collect();
            spoken = query::aim(&said, &phrases, &inside);
            if spoken.is_none() {
                written = query::aim(&summary_texts(&detail.sections), &phrases, &inside);
            }
        }
        self.search.aimed = Some((detail.id.clone(), self.search.words.clone()));
        self.search.mark = None;
        match (spoken, written) {
            (Some(found), _) => {
                self.set_tab(Tab::Transcript, cx);
                self.aim_find(&found, cx);
            }
            (None, Some(found)) => {
                self.drop_aimed_find(cx);
                self.set_tab(Tab::Summary, cx);
                self.search.mark = Some(find::SummaryMark::new(&found, self.detail_scroll.clone()));
            }
            (None, None) => self.drop_aimed_find(cx),
        }
    }

    /// Lo que hay que resaltar en el resumen que se dibuja.
    pub(super) fn summary_mark(&self) -> Option<find::SummaryMark> {
        self.search.mark.clone()
    }

    /// Las filas que se ven, en orden: lo que recorren ↑ y ↓.
    pub(super) fn visible_rows(&self) -> &[usize] {
        &self.search.visible
    }

    pub(super) fn searching(&self) -> bool {
        !self.search.terms.is_empty()
    }

    /// Los hijos del scroll de la lista: un encabezado al cambiar de grupo.
    pub(super) fn list_slots(&self) -> &[Slot] {
        &self.search.slots
    }

    /// El hijo del scroll que le toca a ese puesto de `list_slots`: el único
    /// lugar que sabe que el indicador de la elegida va antes.
    pub(super) fn scroll_child(&self, slot: usize) -> usize {
        order::scroll_child(slot, crate::theme::expressive().is_some())
    }

    fn child_of_row(&self, ix: usize) -> Option<usize> {
        let slot = self.search.slots.iter().position(|s| *s == Slot::Row(ix))?;
        Some(self.scroll_child(slot))
    }

    /// Deja a la vista una fila de una lista recién rearmada (al importar o al
    /// cambiar el orden). Parte desde arriba: la fila queda donde ya se ve o
    /// contra el borde de abajo, nunca bajo el encabezado fijo. `_up` se
    /// conserva por quien llama.
    pub(super) fn reveal_row(&self, ix: usize, _up: bool) {
        let Some(child) = self.child_of_row(ix) else {
            return;
        };
        let scroll = &self.search.scroll;
        scroll.set_offset(point(px(0.), px(0.)));
        // Se aplica al medir la lista nueva.
        scroll.scroll_to_item(child);
    }

    /// Como `reveal_row` con la lista ya medida (↑/↓): se mueve lo justo.
    pub(super) fn keep_row_in_view(&self, ix: usize) {
        let Some(child) = self.child_of_row(ix) else {
            return;
        };
        let handle = &self.search.scroll;
        let Some(bounds) = handle.bounds_for_item(child) else {
            handle.scroll_to_item(child);
            return;
        };
        let view = handle.bounds();
        let offset = handle.offset();
        let scroll = order::reveal_scroll(
            f32::from(bounds.top() - view.top()),
            f32::from(bounds.bottom() - view.top()),
            f32::from(view.size.height),
            -f32::from(offset.y),
            STUCK_H,
            LIST_PAD,
        );
        handle.set_offset(point(offset.x, px(-scroll)));
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.search.input {
            window.focus(&input.focus_handle(cx), cx);
        }
    }

    /// Si se estaba escribiendo en el buscador, el foco vuelve a la lista
    /// (sin borrar lo buscado): así Espacio vuelve a ser ▶.
    pub(super) fn leave_search(&self, window: &mut Window, cx: &mut App) {
        if self.search.input.as_ref().is_some_and(|i| i.focus_handle(cx).is_focused(window)) {
            window.focus(&self.focus, cx);
        }
    }

    /// Vacía el campo (al importar, para que lo nuevo se vea).
    pub(super) fn clear_search_text(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.search.input.clone() {
            if !input.read(cx).text().is_empty() {
                input.update(cx, |input, cx| input.clear(cx));
            }
        }
    }

    pub(super) fn search_actions(el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        el.on_action(cx.listener(|v, _: &FocusSearch, window, cx| v.focus_search(window, cx)))
    }

    // --- Dibujo ------------------------------------------------------------------

    /// El campo arriba de la lista, con el contador y el botón de importar.
    pub(super) fn search_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.search.input.as_ref()?;
        let active = self.searching();
        // Expressive: la barra de búsqueda de M3 (48 de alto, en el contenedor
        // alto, letra del esquema y texto body-large).
        let expressive = crate::theme::expressive();
        let well = div()
            .key_context(SEARCH_CONTEXT)
            .on_action(cx.listener(|v, _: &ClearSearch, window, cx| {
                v.clear_search_text(cx);
                window.focus(&v.focus, cx);
            }))
            .on_action(cx.listener(|v, _: &LeaveSearch, window, cx| {
                // Con el foco en «Limpiar», Enter aprieta el botón.
                if super::on_control(window, cx) {
                    cx.propagate();
                } else {
                    window.focus(&v.focus, cx);
                }
            }))
            .flex_1()
            .min_w_0()
            .h(px(if expressive.is_some() { 48. } else { FIELD_H }))
            .pl(px(if expressive.is_some() { 16. } else { 12. }))
            .pr(px(if active { 4. } else if expressive.is_some() { 16. } else { 12. }))
            .flex()
            .items_center()
            .gap(px(if expressive.is_some() { 12. } else { 8. }))
            // Con estilo, la barra de búsqueda de M3: una píldora en el contenedor.
            .map(|el| match (&expressive, crate::theme::styled()) {
                (Some(t), _) => el.rounded(gpui_m3::theme::corner::FULL).bg(t.control2).font_family(t.font),
                (None, Some(t)) => el.rounded_full().bg(t.control),
                (None, None) => el.rounded(px(12.)).bg(hsla(FIELD)),
            })
            .child(
                svg()
                    .path("icons/search.svg")
                    .size(px(if expressive.is_some() { 20. } else { 14. }))
                    .flex_none()
                    .text_color(match &expressive {
                        Some(t) => t.muted,
                        None => hsla(if active { MUTED } else { FAINT }),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .map(|el| match &expressive {
                        Some(_) => el.text_size(px(16.)).line_height(px(24.)),
                        None => el.text_size(px(13.)),
                    })
                    .child(input.clone()),
            )
            .when(!active, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(expressive.map_or(hsla(FAINT), |t| t.muted))
                        .child(crate::keymap::hint("Ctrl+K")),
                )
            })
            .when(active, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(expressive.map_or(hsla(MUTED), |t| t.muted))
                        .child(tf("pill.meetings.search.count", &[("shown", &self.search.visible.len()), ("total", &self.items.len())])),
                )
                .child(super::close_button(
                    "meetings-search-clear",
                    t("pill.meetings.search.clear"),
                    cx.listener(|v, _: &ClickEvent, window, cx| {
                        v.clear_search_text(cx);
                        window.focus(&v.focus, cx);
                    }),
                ))
            });
        Some(
            div()
                .flex_none()
                .px(px(8.))
                .pt(px(8.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(well)
                .children(self.import_button(cx))
                .into_any_element(),
        )
    }

    /// El pedazo donde aparece lo buscado, con las palabras marcadas. Ocupa la
    /// segunda línea de la fila.
    pub(super) fn snippet_line(&self, ix: usize) -> Option<StyledText> {
        let snippet = self.search.snippets.get(&ix)?;
        let bright = HighlightStyle { color: Some(hsla(TEXT)), ..Default::default() };
        Some(
            StyledText::new(SharedString::from(snippet.text.clone()))
                .with_highlights(snippet.marks.iter().map(|r| (r.clone(), bright))),
        )
    }

    /// El pedazo indexado de una reunión; `None` mientras no se ha leído.
    pub(super) fn doc(&self, id: &str) -> Option<&Doc> {
        self.search.docs.get(id).map(|d| &**d)
    }

    /// Nada coincide.
    pub(super) fn no_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self
            .search
            .input
            .as_ref()
            .map(|i| i.read(cx).text().trim().to_string())
            .unwrap_or_default();
        // El estado vacío de M3, más chico: va en la lista.
        div()
            .flex_1()
            .px(px(8.))
            .pb(px(40.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                super::empty_state(
                    "search-empty",
                    "icons/search.svg",
                    tf("pill.meetings.search.noneFor", &[("query", &query)]).into(),
                    t("pill.meetings.search.tryOther").into(),
                )
                .size(px(56.))
                // Su acción: volver a ver todas (lo mismo que Esc).
                .action(
                    gpui_m3::Button::new("search-empty-clear", t("overlay.clearSearch"))
                        .tonal()
                        .size(gpui_m3::ButtonSize::Small)
                        .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                            v.clear_search_text(cx);
                            window.focus(&v.focus, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

// --- Encabezados de día ----------------------------------------------------------

/// Medidas de un encabezado: el texto a 12 px en una línea de 16, con 6 de
/// aire arriba (14 entre días) y 4 abajo. El scroll tiene 8 de margen arriba.
pub(super) const DAY_LINE: f32 = 16.0;
const LIST_PAD: f32 = 8.0;
const FIRST_PT: f32 = 6.0;
const DAY_PT: f32 = 14.0;
/// Dónde queda el texto del encabezado fijo (como el primero sin scroll).
const STUCK_TEXT: f32 = LIST_PAD + FIRST_PT;
const STUCK_H: f32 = STUCK_TEXT + DAY_LINE + 4.0;

pub(super) fn day_header(label: String, first: bool) -> impl IntoElement {
    div()
        .px(px(12.))
        .pt(px(if first { FIRST_PT } else { DAY_PT }))
        .pb(px(4.))
        .text_size(px(12.))
        .line_height(px(DAY_LINE))
        .map(day_ink)
        .child(label)
}

/// El color y el peso del día: en Expressive, el primario, como los títulos de grupo de M3.
fn day_ink<E: Styled>(el: E) -> E {
    match crate::theme::expressive() {
        Some(t) => el.font_weight(FontWeight::SEMIBOLD).text_color(t.accent),
        None => el.font_weight(FontWeight::MEDIUM).text_color(hsla(MUTED)),
    }
}

/// Dónde va el encabezado fijo: cuál día y cuánto lo empuja el siguiente.
/// `tops`: el borde de arriba de cada encabezado dentro del contenido, con su
/// aire (`pt`); `scroll`: cuánto se bajó.
pub(super) fn stuck(tops: &[(f32, f32)], scroll: f32) -> Option<(usize, f32)> {
    if scroll <= 0.5 {
        return None;
    }
    let text_top = |(top, pt): (f32, f32)| top + pt;
    let current = tops.iter().rposition(|t| text_top(*t) <= scroll + STUCK_TEXT)?;
    let shift = match tops.get(current + 1) {
        // El siguiente empuja cuando su texto llega al pie del fijo; cuando
        // llega a su lugar, el fijo ya salió del todo.
        Some(next) => (text_top(*next) - scroll - STUCK_TEXT - DAY_LINE - 14.0).min(0.0),
        None => 0.0,
    };
    Some((current, shift))
}

impl MeetingsView {
    /// El encabezado del día de arriba, pegado al borde mientras se baja, y
    /// cuánto de arriba de la lista queda tapado por él (las filas se cortan
    /// ahí). GPUI no tiene `sticky`: se calcula con las medidas del cuadro
    /// anterior y el scroll de ahora (que sí está al día), así no se atrasa ni
    /// parpadea.
    /// `days`: el puesto de cada encabezado en `list_slots` y su texto.
    pub(super) fn sticky_day(&self, days: &[(usize, String)]) -> Option<(AnyElement, f32)> {
        let handle = &self.search.scroll;
        let origin = handle.bounds().top();
        let mut tops = Vec::with_capacity(days.len());
        for (n, (slot, _)) in days.iter().enumerate() {
            let bounds = handle.bounds_for_item(self.scroll_child(*slot))?;
            let pt = if n == 0 && *slot == 0 { FIRST_PT } else { DAY_PT };
            tops.push((f32::from(bounds.top() - origin), pt));
        }
        let scroll = -f32::from(handle.offset().y);
        let (current, shift) = stuck(&tops, scroll)?;
        let label = days.get(current)?.1.clone();
        let header = div()
            .absolute()
            .top(px(shift))
            .left_0()
            .right_0()
            .h(px(STUCK_H))
            // Sin fondo: las filas se cortan bajo él (en el vidrio un fondo
            // translúcido dejaba leer el día repetido por debajo).
            // Tapa las filas de abajo también para el cursor, pero deja
            // pasar la rueda al scroll.
            .block_mouse_except_scroll()
            .px(px(LIST_PAD))
            .pt(px(STUCK_TEXT))
            .child(
                div()
                    .px(px(12.))
                    .text_size(px(12.))
                    .line_height(px(DAY_LINE))
                    .map(day_ink)
                    .child(label),
            )
            .into_any_element();
        Some((header, (STUCK_H + shift).max(0.)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn normaliza_tildes_y_mayusculas_letra_por_letra() {
        assert_eq!(normalize("Reunión Ñandú ÁÉÍÓÚ"), "reunion nandu aeiou");
        let text = "Planificación\tdel AÑO";
        assert_eq!(normalize(text).chars().count(), text.chars().count());
        assert_eq!(normalize(text), "planificacion del ano");
    }

    #[test]
    fn las_palabras_buscadas_sin_signos_ni_repetidas() {
        assert_eq!(terms("  Licencias,  ¿PRECIO? licencias "), t(&["licencias", "precio"]));
        assert_eq!(terms("q4"), t(&["q4"]));
        assert!(terms(" , ").is_empty());
    }

    #[test]
    fn la_lista_tambien_encuentra_por_fecha() {
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        let asked = |text: &str| query::clauses(&words(text), false, day(12, 22));
        let doc = Doc::new("El presupuesto de diciembre.".into());
        let december = [day(12, 11), day(12, 11)];
        let november = [day(11, 3), day(11, 3)];
        // Por la fecha, sin nada escrito: como por el título.
        assert_eq!(find_listed("Llamada", None, &asked("11 dic"), &december), Some(Hit::Title));
        assert_eq!(find_listed("Llamada", None, &asked("11 dic"), &november), None);
        // Fuera de diciembre, lo que se dijo sigue encontrándose.
        assert!(matches!(find_listed("Llamada", Some(&doc), &asked("diciembre"), &november), Some(Hit::Content(_))));
        assert_eq!(find_listed("Llamada", Some(&doc), &asked("diciembre"), &december), Some(Hit::Title));
        assert!(matches!(find_listed("Llamada", Some(&doc), &asked("diciembre presupuesto"), &december), Some(Hit::Content(_))));
        assert_eq!(find_listed("Llamada", Some(&doc), &asked("diciembre licencias"), &december), None);
    }

    #[test]
    fn coincide_solo_con_todas_las_palabras() {
        let doc = Doc::new("El precio sube un ocho por ciento en enero.".into());
        assert_eq!(find("Llamada con proveedor", Some(&doc), &t(&["proveedor"])), Some(Hit::Title));
        assert!(matches!(find("Llamada con proveedor", Some(&doc), &t(&["proveedor", "enero"])), Some(Hit::Content(_))));
        assert_eq!(find("Llamada con proveedor", Some(&doc), &t(&["proveedor", "febrero"])), None);
        // Sin índice todavía: solo el título.
        assert_eq!(find("Llamada", None, &t(&["enero"])), None);
        assert_eq!(find("Llamada", None, &t(&["llam"])), Some(Hit::Title));
    }

    #[test]
    fn busca_sin_tildes_en_ambos_lados() {
        let doc = Doc::new("Revisión del diseño con Camila.".into());
        let Some(Hit::Content(snippet)) = find("Notch", Some(&doc), &terms("revision DISENO")) else {
            panic!("debía coincidir por contenido");
        };
        let marked: Vec<&str> = snippet.marks.iter().map(|r| &snippet.text[r.clone()]).collect();
        assert_eq!(marked, ["Revisión", "diseño"]);
    }

    #[test]
    fn el_pedazo_rodea_lo_encontrado_sin_cortar_palabras() {
        let text = "Partamos. La idea hoy es cerrar qué entra en el cuarto trimestre. Tenemos tres frentes \
                    abiertos: la app de escritorio, el móvil y el sitio. Desde producto, lo que más piden \
                    los clientes son los resúmenes automáticos de reuniones.";
        let doc = Doc::new(text.into());
        let Some(Hit::Content(snippet)) = find("Q4", Some(&doc), &t(&["movil"])) else {
            panic!("debía coincidir");
        };
        assert!(snippet.text.starts_with('…'), "{}", snippet.text);
        assert!(snippet.text.ends_with('…'), "{}", snippet.text);
        assert!(snippet.text.chars().count() <= SNIPPET + 2);
        let body = snippet.text.trim_matches('…');
        // Empieza y termina en palabras enteras del original.
        assert!(text.contains(body), "{body}");
        let at = text.find(body).unwrap();
        assert!(text[..at].ends_with(' '));
        assert!(text[at + body.len()..].starts_with(' '));
        assert_eq!(&snippet.text[snippet.marks[0].clone()], "móvil");
    }

    #[test]
    fn el_pedazo_no_empieza_con_el_separador() {
        for n in 1..40 {
            let text = format!("{} · Camila pidió las esquinas redondas", "x".repeat(n));
            let doc = Doc::new(text);
            let Some(Hit::Content(snippet)) = find("Notch", Some(&doc), &t(&["esquinas"])) else {
                panic!("debía coincidir");
            };
            assert!(!snippet.text.starts_with("…·") && !snippet.text.starts_with("… "), "{n}: {}", snippet.text);
            assert_eq!(&snippet.text[snippet.marks[0].clone()], "esquinas");
        }
    }

    #[test]
    fn el_pedazo_del_comienzo_no_lleva_puntos_adelante() {
        let doc = Doc::new("Hola, ¿me escuchas bien?".into());
        let Some(Hit::Content(snippet)) = find("Llamada", Some(&doc), &t(&["escuchas"])) else {
            panic!("debía coincidir");
        };
        assert_eq!(snippet.text, "Hola, ¿me escuchas bien?");
        assert_eq!(&snippet.text[snippet.marks[0].clone()], "escuchas");
    }

    #[test]
    fn marca_cada_aparicion_y_une_las_que_se_tocan() {
        let doc = Doc::new("licencia y licencias".into());
        let Some(Hit::Content(snippet)) = find("x", Some(&doc), &t(&["licencia", "licencias"])) else {
            panic!("debía coincidir");
        };
        let marked: Vec<&str> = snippet.marks.iter().map(|r| &snippet.text[r.clone()]).collect();
        assert_eq!(marked, ["licencia", "licencias"]);
    }

    #[test]
    fn el_texto_de_busqueda_junta_resumen_y_transcripcion() {
        let sections = summary::parse("## Resumen\nSe habló del **precio**.\n\n## Tareas\n- [ ] Llamar a Ana", "Resumen");
        let blocks = vec![Block { me: true, label: "Yo".into(), start_ms: 0, text: "Hola\n  a todos".into() }];
        assert_eq!(doc_text(&sections, &blocks), "Se habló del precio. · Llamar a Ana · Hola a todos");
    }

    #[test]
    fn el_encabezado_fijo_es_el_del_dia_de_arriba_y_el_siguiente_lo_empuja() {
        // Tres días: el primero arriba del todo, los otros más abajo.
        let tops = [(8.0, FIRST_PT), (200.0, DAY_PT), (500.0, DAY_PT)];
        // Sin bajar no hay fijo: el de verdad está en su lugar.
        assert_eq!(stuck(&tops, 0.0), None);
        // Bajando un poco, queda el primero, sin empujar.
        assert_eq!(stuck(&tops, 40.0), Some((0, 0.0)));
        // El segundo se acerca: el fijo sube lo mismo que él.
        let (day, shift) = stuck(&tops, 190.0).unwrap();
        assert_eq!(day, 0);
        assert!(shift < 0.0);
        // El texto del segundo llega a su lugar: el fijo pasa a ser el segundo.
        assert_eq!(stuck(&tops, 200.0 + DAY_PT - STUCK_TEXT), Some((1, 0.0)));
        assert_eq!(stuck(&tops, 600.0), Some((2, 0.0)));
    }

    #[test]
    fn el_empuje_saca_al_fijo_entero_antes_del_cambio() {
        let tops = [(8.0, FIRST_PT), (200.0, DAY_PT)];
        // Justo antes de que el segundo tome el lugar, el fijo ya no se ve.
        let (day, shift) = stuck(&tops, 200.0 + DAY_PT - STUCK_TEXT - 0.01).unwrap();
        assert_eq!(day, 0);
        assert!(STUCK_TEXT + DAY_LINE + shift <= 0.1, "{shift}");
    }
}
