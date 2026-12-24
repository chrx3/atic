//! Las @-menciones de la caja de texto, como las de la referencia (`Agent.tsx`):
//! escribir `@algo` junto al cursor abre una lista con los archivos del
//! proyecto que coinciden (el índice de `files.rs`), ↑↓ mueven, Enter o Tab
//! eligen y Esc la cierra. Elegir uno deja `@ruta ` en el lugar del token.

use crate::i18n::{t, tf};
use std::path::{Path, PathBuf};

use gpui::{anchored, deferred, div, point, prelude::*, px, AnyElement, Context, Anchor, Div, Hsla, ScrollHandle, SharedString, Window};
use gpui_m3::{match_ranges, rank_mentions, Chip, Icon, Kbd, Menu, MenuItem, Scheme, SuggestionNav};

use super::files::{self, Indexed};
use super::model_mention::{self, ModelCandidate};
use super::subscriptions;
use super::CodeView;

/// Cuántas sugerencias muestra la lista (las de la referencia).
pub const MAX_SUGGESTIONS: usize = 8;

/// El token `@consulta` que termina en el cursor: el byte de la `@` y lo que
/// se lleva escrito después. Como `/(^|\s)@([^\s@]*)$/` sobre el texto previo.
pub fn mention_at(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.chars().any(char::is_whitespace) {
        return None;
    }
    // La `@` va al inicio o tras un espacio: «correo@sitio» no es una mención.
    if before[..at].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    Some((at, query))
}

/// El texto con el token que empieza en `start` y llega hasta `cursor`
/// cambiado por `@ruta ` y dónde queda el cursor (después del espacio).
pub fn apply_mention(text: &str, start: usize, cursor: usize, path: &str) -> Option<(String, usize)> {
    let head = text.get(..start)?;
    let tail = text.get(cursor.max(start)..)?;
    let next = format!("{head}@{path} {tail}");
    Some((next, start + path.len() + 2))
}

/// La lista abierta: dónde empieza el token, lo escrito, las sugerencias
/// (abiertos y cambiados primero), los modelos que calzan, la fila resaltada
/// (modelos primero, archivos después) y el scroll que la mantiene visible.
#[derive(Clone)]
pub struct Mention {
    pub start: usize,
    pub query: String,
    pub nav: SuggestionNav,
    pub matches: Vec<Indexed>,
    groups: Vec<MentionGroup>,
    pub models: Vec<ModelCandidate>,
    pub models_loading: bool,
    scroll: ScrollHandle,
}

/// Los mejores archivos para `query` (hasta [`MAX_SUGGESTIONS`]): el nombre que
/// empieza con ella, luego el que la contiene, la ruta y la subsecuencia.
pub fn rank(files: &[Indexed], query: &str) -> Vec<Indexed> {
    rank_mentions(files.iter(), query, MAX_SUGGESTIONS, |f| f.rel.as_str()).into_iter().cloned().collect()
}

impl Indexed {
    /// Cómo se escribe la mención: con varias carpetas, `carpeta/ruta`.
    pub fn mention_path(&self, several: bool) -> String {
        if several {
            format!("{}/{}", self.root, self.rel)
        } else {
            self.rel.clone()
        }
    }
}

/// Una fila de la lista unificada (modelos primero): el índice dentro de
/// `models` o de `matches`. Es la única correspondencia entre la navegación
/// (`nav`), lo dibujado (`mention_layer`) y lo elegido (`pick_mention`): los
/// tres usan `entry_at`, así la fila resaltada y la insertada no se desajustan.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum MentionPick {
    Model(usize),
    File(usize),
}

/// Con qué se compara un candidato para seguirlo si la lista se rearma con la
/// misma consulta (termina el índice, llegan suscripciones): el id del modelo
/// o la raíz y la ruta del archivo.
#[derive(Clone, PartialEq, Eq, Debug)]
enum MentionKey {
    Model(String),
    File(String, String),
}

impl Mention {
    /// La fila `row` de la navegación → qué candidato es (modelos primero).
    /// `None` si la fila ya no existe (la lista se achicó entre moverse y Enter).
    pub(super) fn entry_at(&self, row: usize) -> Option<MentionPick> {
        if row < self.models.len() {
            Some(MentionPick::Model(row))
        } else {
            let at = row - self.models.len();
            (at < self.matches.len()).then_some(MentionPick::File(at))
        }
    }

    /// Lo que `pick_mention` deja en el compositor para la fila `row`: el id
    /// del modelo o la ruta del archivo (`several` = varias carpetas).
    pub(super) fn resolve(&self, row: usize, several: bool) -> Option<String> {
        match self.entry_at(row)? {
            MentionPick::Model(at) => self.models.get(at).map(|c| c.id.clone()),
            MentionPick::File(at) => self.matches.get(at).map(|f| f.mention_path(several)),
        }
    }

    /// El hijo del scroll de `Menu` para la fila `row` (`scroll_to_item` cuenta
    /// también los encabezados de sección).
    pub(super) fn scroll_child(&self, row: usize) -> usize {
        scroll_child(self.models.len(), &self.groups, row)
    }

    /// A qué candidato apunta la selección, para seguirlo si la lista se
    /// rearma con la misma consulta.
    fn picked_key(&self) -> Option<MentionKey> {
        let row = self.nav.current()?;
        match self.entry_at(row)? {
            MentionPick::Model(at) => self.models.get(at).map(|c| MentionKey::Model(c.id.clone())),
            MentionPick::File(at) => {
                self.matches.get(at).map(|f| MentionKey::File(f.root.clone(), f.rel.clone()))
            }
        }
    }
}

/// La fila `row` (modelos primero) como hijo del scroll de `Menu`: el
/// encabezado «Modelos» va delante de todo y cada encabezado de grupo de
/// archivos delante de su primer archivo (solo con varios grupos; con uno
/// solo la lista de archivos va plana, como antes).
fn scroll_child(model_count: usize, groups: &[MentionGroup], row: usize) -> usize {
    let mut child = row;
    if model_count > 0 {
        child += 1;
    }
    let Some(&first) = groups.first() else {
        return child;
    };
    if groups.iter().all(|group| *group == first) {
        return child;
    }
    // Los modelos van antes y no tienen grupos: solo cuentan los encabezados
    // hasta el archivo de la fila.
    if row < model_count {
        return child;
    }
    let files = row - model_count;
    let mut last: Option<MentionGroup> = None;
    for (at, group) in groups.iter().enumerate() {
        if at > files {
            break;
        }
        if Some(*group) != last {
            child += 1;
            last = Some(*group);
        }
    }
    child
}

/// Dónde quedó `key` en la lista rearmada (modelos primero): para dejar la
/// selección en el mismo candidato si sigue listado. `None` si ya no está.
fn row_of_key(models: &[ModelCandidate], matches: &[Indexed], key: &MentionKey) -> Option<usize> {
    match key {
        MentionKey::Model(id) => models.iter().position(|c| &c.id == id),
        MentionKey::File(root, rel) => {
            matches.iter().position(|f| &f.root == root && &f.rel == rel).map(|at| models.len() + at)
        }
    }
}

/// En qué parte de la lista va un archivo: abierto en una pestaña, cambiado
/// según git, o el resto del proyecto.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum MentionGroup {
    Open,
    Changed,
    Rest,
}

/// El grupo de `path` según las pestañas abiertas y los cambios de git.
fn group_of(path: &Path, open: &[PathBuf], changed: &[PathBuf]) -> MentionGroup {
    if open.iter().any(|p| super::same_path(p, path)) {
        MentionGroup::Open
    } else if changed.iter().any(|p| super::same_path(p, path)) {
        MentionGroup::Changed
    } else {
        MentionGroup::Rest
    }
}

/// Los archivos con abiertos y cambiados primero, sin cambiar el ranking que
/// ya traen dentro de cada grupo.
fn group_mentions(files: Vec<Indexed>, open: &[PathBuf], changed: &[PathBuf]) -> Vec<Indexed> {
    let mut groups: [Vec<Indexed>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for f in files {
        groups[group_of(&f.path, open, changed) as usize].push(f);
    }
    groups.into_iter().flatten().collect()
}

/// El título de cada sección de la lista.
fn group_title(group: MentionGroup) -> &'static str {
    match group {
        MentionGroup::Open => t("pill.code.mention.openSection"),
        MentionGroup::Changed => t("pill.code.mention.changedSection"),
        MentionGroup::Rest => t("pill.code.mention.projectSection"),
    }
}

/// El color del ícono según el tipo de archivo, con roles del tema para que se
/// lea en claro y oscuro (el código lleva el primario, como el árbol).
fn kind_tint(kind: files::Kind, scheme: &Scheme) -> Hsla {
    match kind {
        files::Kind::Code => scheme.primary,
        files::Kind::Style => scheme.tertiary,
        files::Kind::Doc => scheme.secondary,
        files::Kind::Config => scheme.warning,
        files::Kind::Image => scheme.success,
        files::Kind::Other => scheme.on_surface_variant,
    }
}

/// El pie de la lista: los atajos con su tecla.
fn hint_footer(scheme: &Scheme, hints: &[(&'static str, &'static str)]) -> Div {
    let mut row =
        div().flex().flex_wrap().items_center().justify_center().gap(px(10.)).px(px(8.)).pt(px(4.));
    for &(key, label) in hints {
        row = row.child(
            div().flex().items_center().gap(px(4.))
                .child(Kbd::new(key).small(true).muted(true))
                .child(div().text_size(px(11.)).text_color(scheme.on_surface_variant).child(label)),
        );
    }
    row
}

/// Una fila de la lista: el nombre, la carpeta, la ruta para mencionar y su grupo.
#[derive(Clone)]
struct MentionRow {
    name: SharedString,
    dir: SharedString,
    kind: files::Kind,
    group: MentionGroup,
}

/// Una fila de modelos: lo que se ve (nombre legible y proveedor o agente) y si
/// responde. Sin id: al elegir se busca en la lista abierta, como los archivos.
#[derive(Clone)]
struct ModelRow {
    name: SharedString,
    detail: SharedString,
    usable: bool,
}

/// Lo que dibuja la lista mientras sale: las filas, lo escrito, la resaltada y
/// si el índice todavía se está armando. Los modelos van primero y los
/// archivos después, en una sola navegación (la fila es modelos + archivos).
#[derive(Clone)]
pub struct MentionShown {
    rows: Vec<MentionRow>,
    models: Vec<ModelRow>,
    query: SharedString,
    selected: usize,
    loading: bool,
    models_loading: bool,
}

/// Las teclas de la lista abierta (↑ ↓ Enter Tab Esc), en el contenedor de la caja.
pub(super) fn with_keys(el: gpui::Div, cx: &mut Context<CodeView>) -> gpui::Div {
    use gpui_m3::{SuggestionAccept, SuggestionDismiss, SuggestionNext, SuggestionPrevious};
    el.on_action(cx.listener(|view, _: &SuggestionNext, _, cx| view.mention_move(true, cx)))
        .on_action(cx.listener(|view, _: &SuggestionPrevious, _, cx| view.mention_move(false, cx)))
        .on_action(cx.listener(|view, _: &SuggestionAccept, window, cx| view.pick_mention(None, window, cx)))
        .on_action(cx.listener(|view, _: &SuggestionDismiss, _, cx| view.close_mention(cx)))
}

/// El puntero sobre la fila `row` de la lista: la resalta y el scroll la sigue.
/// Para los dos `on_mouse_move` de `mention_layer` (modelos y archivos).
fn follow_mention_row(view: &mut CodeView, row: usize) -> bool {
    let Some(mention) = view.mention.as_mut() else {
        return false;
    };
    if !mention.nav.hover(row) {
        return false;
    }
    let child = mention.scroll_child(row);
    mention.scroll.scroll_to_item(child);
    true
}

impl CodeView {
    /// Las @-menciones valen con un proyecto abierto (no en un chat suelto).
    pub(super) fn mentions_enabled(&self) -> bool {
        self.workspaces.active().is_some() && !self.in_loose_chat()
    }

    /// Todos los modelos que la pill ya conoce para `@`: los de Claude y los de
    /// cada agente ACP probado. Las suscripciones solo se leen si hay un
    /// borrador de OpenCode (es una lectura de disco por tecla mientras se
    /// escribe el `@`).
    pub(super) fn known_models(&self) -> Vec<ModelCandidate> {
        let mut drafts: Vec<model_mention::DraftModels<'_>> =
            self.acp_drafts.iter().map(|(cli, draft)| model_mention::DraftModels { backend: *cli, draft }).collect();
        // La sesión abierta puede traer opciones que el borrador aún no tiene.
        if let Some(chat) = self.active_chat().filter(|c| c.acp.is_some() && !c.acp_cfg.is_empty()) {
            if let Some(cli) = chat.acp.filter(|cli| !drafts.iter().any(|d| d.backend == *cli)) {
                drafts.push(model_mention::DraftModels { backend: cli, draft: &chat.acp_cfg });
            }
        }
        let subs = drafts.iter().any(|d| d.backend == "opencode").then(subscriptions::opencode).unwrap_or_default();
        model_mention::all_known_models(&self.models, &drafts, &subs)
    }

    /// Mira el token junto al cursor y arma (o cierra) la lista. Los archivos
    /// piden proyecto; los modelos valen donde se puede enviar (también en un
    /// chat suelto).
    pub(super) fn update_mention(&mut self, cx: &mut Context<Self>) {
        let (text, cursor) = {
            let area = self.composer.read(cx);
            (area.text().to_string(), area.cursor())
        };
        let files_on = self.mentions_enabled();
        let token = if files_on || self.active_chat().is_some() { mention_at(&text, cursor) } else { None };
        let Some((start, query)) = token else {
            self.close_mention(cx);
            return;
        };
        // Sin índice todavía: se arma en segundo plano y la lista muestra la espera.
        let loading = files_on && self.file_index.is_none();
        if loading {
            self.ensure_index(cx);
        }
        let (matches, groups) = if files_on {
            let found = self.file_index.as_ref().map(|(_, files)| rank(files, query)).unwrap_or_default();
            // Abiertos y cambiados primero, sin cambiar el ranking dentro de cada grupo.
            let open_paths: Vec<PathBuf> = self.tabs.files.iter().map(|f| f.path.clone()).collect();
            let changed_paths: Vec<PathBuf> =
                self.repos.iter().flat_map(|r| r.files.iter().map(|f| f.path.clone())).collect();
            let matches = group_mentions(found, &open_paths, &changed_paths);
            let groups = matches.iter().map(|f| group_of(&f.path, &open_paths, &changed_paths)).collect();
            (matches, groups)
        } else {
            (Vec::new(), Vec::new())
        };
        // Los modelos del agente actual llegan con su probe; los demás, si ya se leyeron.
        if let Some(cli) = self.current_agent().filter(|cli| !self.acp_drafts.contains_key(*cli)) {
            self.probe_agent(cli, cx);
        }
        let known = self.known_models();
        let models = model_mention::rank_models(&known, query);
        let models_loading = known.is_empty() && !self.acp_probing.is_empty();
        let mut nav = SuggestionNav::new(models.len() + matches.len());
        let mut scroll = ScrollHandle::new();
        // Si solo cambió el cursor dentro del mismo token, la fila se mantiene;
        // y si la lista se rearmó entremedio (terminó el índice, llegaron
        // suscripciones), se sigue al mismo candidato si sigue listado en vez
        // de quedarse en su número de fila, que ya puede ser otro.
        if let Some(old) = self.mention.as_ref().filter(|m| m.start == start && m.query == query) {
            nav = old.nav;
            nav.set_len(models.len() + matches.len());
            scroll = old.scroll.clone();
            if let Some(key) = old.picked_key() {
                if let Some(row) = row_of_key(&models, &matches, &key) {
                    let mut aimed = SuggestionNav::new(models.len() + matches.len());
                    for _ in 0..row {
                        aimed.next();
                    }
                    if aimed.selected() != nav.selected() {
                        nav = aimed;
                        scroll.scroll_to_item(scroll_child(models.len(), &groups, row));
                    }
                }
            }
        }
        self.mention = Some(Mention { start, query: query.to_string(), nav, matches, groups, models, models_loading, scroll });
        // La lista se ve también cargando o sin resultados: Esc la cierra.
        self.composer.update(cx, |area, cx| area.set_suggesting(true, cx));
        cx.notify();
    }

    pub(super) fn close_mention(&mut self, cx: &mut Context<Self>) {
        if self.mention.take().is_some() {
            self.composer.update(cx, |area, cx| area.set_suggesting(false, cx));
            cx.notify();
        }
    }

    /// Las carpetas del espacio son varias: las menciones llevan la carpeta.
    fn several_roots(&self) -> bool {
        self.workspaces.active().is_some_and(|w| w.folders.len() > 1)
    }

    pub(super) fn mention_move(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(mention) = self.mention.as_mut() {
            if next {
                mention.nav.next();
            } else {
                mention.nav.previous();
            }
            // La fila resaltada no se sale de la vista: el scroll la sigue
            // (también al saltar de archivos a modelos y de vuelta, y al envolver).
            if let Some(row) = mention.nav.current() {
                let child = mention.scroll_child(row);
                mention.scroll.scroll_to_item(child);
            }
            cx.notify();
        }
    }

    /// Elige la fila `row` (el clic, o Enter y Tab con la resaltada): modelos
    /// primero, archivos después (el orden de `entry_at`). Elegir un modelo
    /// deja su id exacto con `@` en el mensaje, como texto (igual que
    /// `apply_mention` hace con las rutas).
    pub(super) fn pick_mention(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mention) = self.mention.clone() else {
            return;
        };
        let current = row.or(mention.nav.current());
        let (text, cursor) = {
            let area = self.composer.read(cx);
            (area.text().to_string(), area.cursor())
        };
        let picked = current.and_then(|row| mention.resolve(row, self.several_roots()));
        let Some(path) = picked else {
            return;
        };
        if let Some((next, at)) = apply_mention(&text, mention.start, cursor, &path) {
            self.composer.update(cx, |area, cx| area.set_text_at(&next, at, cx));
        }
        self.close_mention(cx);
        self.focus_composer(window, cx);
    }

    /// El «Borrar filtro» del estado sin resultados: deja solo la `@` y vuelve
    /// a listar todos los archivos.
    pub(super) fn clear_mention_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mention) = self.mention.clone() else {
            return;
        };
        let (text, cursor) = {
            let area = self.composer.read(cx);
            (area.text().to_string(), area.cursor())
        };
        let (Some(head), Some(tail)) =
            (text.get(..mention.start), text.get(cursor.max(mention.start)..))
        else {
            return;
        };
        let next = format!("{head}@{tail}");
        let at = mention.start + 1;
        self.composer.update(cx, |area, cx| area.set_text_at(&next, at, cx));
        self.update_mention(cx);
        self.focus_composer(window, cx);
    }

    /// «Mencionar archivo… @» del menú: escribe la `@` y abre la lista.
    pub(super) fn start_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mentions_enabled() {
            self.show_toast(t("pill.code.mention.openProject"), cx);
            return;
        }
        self.insert("@", window, cx);
        self.update_mention(cx);
    }

    /// La lista sobre la caja de texto; se sigue dibujando mientras sale.
    pub(super) fn mention_layer(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let scheme = *gpui_m3::Theme::of(cx);
        let several = self.several_roots();
        // Sin proyecto no hay índice que esperar: las filas de archivos quedan vacías.
        let loading = self.mentions_enabled() && self.file_index.is_none();
        // Las filas en el orden en que se muestran (el de `update_mention`).
        let now = self.mention.as_ref().map(|m| MentionShown {
            rows: m
                .matches
                .iter()
                .zip(m.groups.iter())
                .map(|(f, group)| {
                    let dir = f.dir(several);
                    MentionRow {
                        name: SharedString::from(f.name().to_string()),
                        dir: SharedString::from(if dir.is_empty() {
                            t("pill.code.mention.noDir").to_string()
                        } else {
                            dir
                        }),
                        kind: files::kind_of(f.name()),
                        group: *group,
                    }
                })
                .collect(),
            models: m
                .models
                .iter()
                .map(|c| {
                    let (label, detail, group) = super::acp::model_entry(&c.id, &c.name);
                    let agent = if c.backend == "claude" {
                        "Claude".to_string()
                    } else {
                        super::acp::agent(&c.backend).map_or_else(|| c.backend.clone(), |a| a.name.to_string())
                    };
                    let mut sub = group.unwrap_or(agent);
                    if let Some(detail) = detail.filter(|d| !d.is_empty()) {
                        sub = format!("{sub} · {detail}");
                    }
                    if !c.usable {
                        sub = format!("{sub} · {}", t("pill.code.mention.modelsUnavailable"));
                    }
                    ModelRow { name: SharedString::from(label), detail: SharedString::from(sub), usable: c.usable }
                })
                .collect(),
            query: SharedString::from(m.query.clone()),
            selected: m.nav.selected(),
            loading,
            models_loading: m.models_loading,
        });
        let shown = self.mention_last.show("mention-presence", now, window, cx)?;
        let bounds = self.composer_bounds.get()?;
        // Abre hacia arriba desde la caja: el pie con las pistas queda del lado del
        // ancla y no se mueve al filtrar (solo la lista cambia de alto).
        let mut menu = Menu::new("mention-list")
            .width(((bounds.size.width / px(1.)).min(460.) - 16.).max(280.))
            .max_h(px(320.))
            .origin(Anchor::BottomLeft)
            .pin_to_anchor(true);
        // La fila resaltada se mantiene visible al moverse con ↑/↓: el scroll
        // la sigue (`mention_move` y el puntero piden `scroll_to_item`).
        if let Some(scroll) = self.mention.as_ref().map(|m| m.scroll.clone()) {
            menu = menu.scroll_handle(scroll);
        }
        if !shown.value.models.is_empty() {
            // Los modelos primero: al escribir `@muse` se ven sin bajar.
            menu = menu.section(t("pill.code.mention.modelsTitle"));
            let view = cx.entity();
            let hover_view = view.clone();
            for (row, item) in shown.value.models.iter().enumerate() {
                let pick_view = view.clone();
                let tint = if item.usable { scheme.primary } else { scheme.on_surface_variant };
                let entry = MenuItem::new(("mention-model", row), item.name.clone())
                    .leading(Icon::new("icons/sparkles.svg").size(px(16.)).color(tint))
                    .sublabel(item.detail.clone())
                    .label_highlights(match_ranges(&item.name, &shown.value.query))
                    .selected(row == shown.value.selected)
                    .hover_fill(false)
                    .on_click(move |_, window, cx| {
                        pick_view.update(cx, |view, cx| view.pick_mention(Some(row), window, cx));
                    });
                let hover = hover_view.clone();
                menu = menu.item(
                    div()
                        .id(("mention-row", row))
                        .when(!item.usable, |el| el.opacity(0.55))
                        .on_mouse_move(move |_, _, cx| {
                            hover.update(cx, |view, cx| {
                                if follow_mention_row(view, row) {
                                    cx.notify();
                                }
                            });
                        })
                        .child(entry),
                );
            }
        } else if shown.value.models_loading {
            menu = menu.section(t("pill.code.mention.modelsTitle"));
            menu = menu.item(
                MenuItem::new("mention-models-loading", t("pill.code.mention.modelsLoading"))
                    .icon("icons/sparkles.svg")
                    .static_row(true),
            );
        }
        if shown.value.loading && shown.value.rows.is_empty() {
            menu = menu.section(t("pill.code.mention.loadingTitle"));
            menu = menu.item(
                MenuItem::new("mention-loading", t("pill.code.mention.loadingRow"))
                    .icon("file")
                    .static_row(true),
            );
        } else if !shown.value.rows.is_empty() {
            // Secciones solo cuando aportan: con un solo grupo la lista va plana.
            let multi = shown.value.rows.iter().any(|r| r.group != shown.value.rows[0].group);
            let mut last: Option<MentionGroup> = None;
            let base = shown.value.models.len();
            let view = cx.entity();
            let hover_view = view.clone();
            for (index, item) in shown.value.rows.iter().enumerate() {
                let row = base + index;
                if multi && Some(item.group) != last {
                    menu = menu.section(group_title(item.group));
                    last = Some(item.group);
                }
                let pick_view = view.clone();
                let entry = MenuItem::new(("mention-pick", row), item.name.clone())
                    .leading(Icon::new("file").size(px(16.)).color(kind_tint(item.kind, &scheme)))
                    .sublabel(item.dir.clone())
                    .label_highlights(match_ranges(&item.name, &shown.value.query))
                    .selected(row == shown.value.selected)
                    .hover_fill(false)
                    .on_click(move |_, window, cx| {
                        pick_view.update(cx, |view, cx| view.pick_mention(Some(row), window, cx));
                    });
                let hover = hover_view.clone();
                menu = menu.item(div().id(("mention-row", row)).on_mouse_move(move |_, _, cx| {
                    hover.update(cx, |view, cx| {
                        if follow_mention_row(view, row) {
                            cx.notify();
                        }
                    });
                }).child(entry));
            }
        }
        let selectable = !shown.value.rows.is_empty() || !shown.value.models.is_empty();
        if selectable {
            menu = menu.footer(hint_footer(
                &scheme,
                &[
                    ("↑↓", t("pill.code.mention.hintMove")),
                    ("Enter", t("pill.code.mention.hintPick")),
                    ("Esc", t("pill.code.mention.hintClose")),
                ],
            ));
        } else if shown.value.loading || shown.value.models_loading {
            menu = menu.footer(hint_footer(&scheme, &[("Esc", t("pill.code.mention.hintClose"))]));
        } else {
            let view = cx.entity();
            menu = menu.item(
                MenuItem::new("mention-empty", tf("pill.code.mention.noResults", &[("query", &shown.value.query)]))
                    .icon("search")
                    .static_row(true)
                    .action(Chip::new("mention-clear", t("pill.code.mention.clearFilter")).on_click(
                        move |_, window, cx| {
                            view.update(cx, |view, cx| view.clear_mention_query(window, cx));
                        },
                    )),
            );
            menu = menu.footer(hint_footer(&scheme, &[("Esc", t("pill.code.mention.hintClose"))]));
        }
        Some(
            deferred(
                anchored()
                    .position(point(bounds.left() + px(8.), bounds.top() - px(8.)))
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(shown.shrink(gpui_m3::PopDirection::Up, menu)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn el_token_termina_en_el_cursor() {
        assert_eq!(mention_at("@", 1), Some((0, "")));
        assert_eq!(mention_at("mira @src/ma", 12), Some((5, "src/ma")));
        assert_eq!(mention_at("mira @src/ma y más", 12), Some((5, "src/ma")));
        // Tras un espacio ya no es el token.
        assert_eq!(mention_at("mira @src ", 10), None);
        // Una `@` pegada a una palabra es un correo, no una mención.
        assert_eq!(mention_at("a@b.cl", 6), None);
        // Tras un salto de línea sí vale.
        assert_eq!(mention_at("hola\n@ab", 8), Some((5, "ab")));
        // Otra `@` en el medio corta el token.
        assert_eq!(mention_at("@a@b", 4), None);
        assert_eq!(mention_at("sin nada", 8), None);
    }

    #[test]
    fn el_token_respeta_los_limites_de_caracter() {
        let text = "ver @añ";
        assert_eq!(mention_at(text, text.len()), Some((4, "añ")));
        // Un cursor en medio de una letra de dos bytes no es una posición válida.
        assert_eq!(mention_at(text, text.len() - 1), None);
    }

    #[test]
    fn elegir_reemplaza_el_token_y_deja_el_cursor_despues() {
        let (next, cursor) = apply_mention("mira @sr y más", 5, 8, "src/main.rs").unwrap();
        assert_eq!(next, "mira @src/main.rs  y más");
        assert_eq!(cursor, 5 + "src/main.rs".len() + 2);
        let (next, cursor) = apply_mention("@", 0, 1, "a.rs").unwrap();
        assert_eq!(next, "@a.rs ");
        assert_eq!(cursor, next.len());
        // Con tildes: los offsets son bytes.
        let (next, _) = apply_mention("año @ma", 5, 8, "mañana.md").unwrap();
        assert_eq!(next, "año @mañana.md ");
    }

    #[test]
    fn el_ranking_prefiere_el_nombre() {
        let file = |rel: &str| Indexed { path: PathBuf::from(rel), rel: rel.to_string(), root: "r".into() };
        let files = vec![file("docs/view/notes.md"), file("src/code/view.rs"), file("src/view.rs"), file("src/main.rs")];
        let found: Vec<String> = rank(&files, "view").into_iter().map(|f| f.rel).collect();
        assert_eq!(found[0], "src/view.rs");
        assert_eq!(found.len(), 3);
        // Sin consulta: los primeros del índice.
        assert_eq!(rank(&files, "").len(), 4);
        assert!(rank(&files, "zzz").is_empty());
        assert_eq!(files[1].mention_path(true), "r/src/code/view.rs");
        assert_eq!(files[1].mention_path(false), "src/code/view.rs");
    }

    #[test]
    fn elegir_un_modelo_deja_su_id_con_arroba() {
        // Igual que un archivo: el `@query` se cambia por `@id ` y el cursor va después.
        let id = "opencode-go/muse-spark-1.3-contributor";
        let (next, cursor) = apply_mention("mira @muse y más", 5, 10, id).unwrap();
        assert_eq!(next, format!("mira @{id}  y más"));
        assert_eq!(cursor, 5 + id.len() + 2);
    }

    fn archivo(rel: &str) -> Indexed {
        Indexed { path: PathBuf::from(rel), rel: rel.to_string(), root: "r".into() }
    }

    fn modelo(id: &str) -> ModelCandidate {
        let provider = id.split_once('/').map_or("", |(prefix, _)| prefix).to_string();
        ModelCandidate { backend: "opencode".into(), id: id.into(), name: id.into(), provider, usable: true, rank: 0 }
    }

    fn lista(models: Vec<ModelCandidate>, matches: Vec<Indexed>, groups: Vec<MentionGroup>) -> Mention {
        Mention {
            start: 0,
            query: "muse".into(),
            nav: SuggestionNav::new(models.len() + matches.len()),
            matches,
            groups,
            models,
            models_loading: false,
            scroll: ScrollHandle::new(),
        }
    }

    #[test]
    fn la_navegacion_lo_dibujado_y_lo_elegido_comparten_el_indice() {
        // Modelos primero: las filas 0..M son modelos y luego van los archivos
        // (lo que dibuja `mention_layer` y lo que elige `pick_mention`).
        let mention = lista(
            vec![modelo("opencode-go/muse-spark-1.3-contributor"), modelo("opencode-go/muse-spark-1.2-contributor")],
            vec![archivo("mouse.svg"), archivo("macos-audio-sistema.md")],
            vec![MentionGroup::Rest, MentionGroup::Rest],
        );
        assert_eq!(mention.entry_at(0), Some(MentionPick::Model(0)));
        assert_eq!(mention.entry_at(1), Some(MentionPick::Model(1)));
        assert_eq!(mention.entry_at(2), Some(MentionPick::File(0)));
        assert_eq!(mention.entry_at(3), Some(MentionPick::File(1)));
        assert_eq!(mention.entry_at(4), None);
        // `resolve` es lo que `pick_mention` inserta: el id del modelo o la ruta.
        assert_eq!(mention.resolve(0, false), Some("opencode-go/muse-spark-1.3-contributor".to_string()));
        assert_eq!(mention.resolve(1, false), Some("opencode-go/muse-spark-1.2-contributor".to_string()));
        assert_eq!(mention.resolve(2, false), Some("mouse.svg".to_string()));
        assert_eq!(mention.resolve(4, false), None);
        // Y coincide con el token que se inserta en el compositor.
        let id = mention.resolve(0, false).unwrap();
        assert_eq!(model_mention::mention_token(&mention.models[0]), format!("@{id}"));
        let (next, _) = apply_mention("mira @muse y más", 5, 10, &id).unwrap();
        assert_eq!(next, format!("mira @{id}  y más"));
    }

    #[test]
    fn sin_modelos_todo_queda_como_antes() {
        // Sin modelos que calcen no hay sección ni filas de modelos: la fila 0
        // es el primer archivo, como antes del cambio.
        let mention =
            lista(vec![], vec![archivo("mouse.svg"), archivo("probe.rs")], vec![MentionGroup::Rest, MentionGroup::Rest]);
        assert_eq!(mention.entry_at(0), Some(MentionPick::File(0)));
        assert_eq!(mention.entry_at(1), Some(MentionPick::File(1)));
        assert_eq!(mention.entry_at(2), None);
        assert_eq!(mention.resolve(0, false), Some("mouse.svg".to_string()));
        assert_eq!(mention.scroll_child(0), 0);
        assert_eq!(mention.scroll_child(1), 1);
    }

    #[test]
    fn solo_modelos_van_desde_la_fila_cero() {
        let mention = lista(
            vec![modelo("opencode-go/muse-spark-1.3-contributor")],
            vec![],
            vec![],
        );
        assert_eq!(mention.entry_at(0), Some(MentionPick::Model(0)));
        assert_eq!(mention.entry_at(1), None);
        assert_eq!(mention.scroll_child(0), 1);
    }

    #[test]
    fn el_scroll_cuenta_los_encabezados_de_seccion() {
        use MentionGroup::{Changed, Open, Rest};
        // Modelos + archivos de un solo grupo: solo el encabezado «Modelos».
        let solo = vec![Rest, Rest];
        assert_eq!(scroll_child(2, &solo, 0), 1);
        assert_eq!(scroll_child(2, &solo, 1), 2);
        assert_eq!(scroll_child(2, &solo, 2), 3);
        // Varios grupos: un encabezado por grupo, delante de su primer archivo.
        let varios = vec![Open, Changed, Changed, Rest];
        assert_eq!(scroll_child(1, &varios, 0), 1);
        assert_eq!(scroll_child(1, &varios, 1), 3);
        assert_eq!(scroll_child(1, &varios, 2), 5);
        assert_eq!(scroll_child(1, &varios, 3), 6);
        assert_eq!(scroll_child(1, &varios, 4), 8);
        // Sin modelos ni grupos, la fila es el hijo (como antes).
        assert_eq!(scroll_child(0, &[], 0), 0);
        let ninguno: Vec<MentionGroup> = vec![];
        assert_eq!(scroll_child(0, &ninguno, 2), 2);
    }

    #[test]
    fn la_seleccion_sigue_al_mismo_candidato_si_la_lista_se_rearma() {
        // Termina el índice: llegan archivos delante con la misma consulta; la
        // fila guardada (el modelo) sigue siendo el mismo candidato.
        let models = vec![modelo("opencode-go/muse-spark-1.3-contributor")];
        let old = lista(models.clone(), vec![], vec![]);
        let key = old.picked_key().unwrap();
        assert_eq!(key, MentionKey::Model("opencode-go/muse-spark-1.3-contributor".to_string()));
        let matches = vec![archivo("mouse.svg"), archivo("probe.rs")];
        let groups = vec![MentionGroup::Rest, MentionGroup::Rest];
        // Con modelos primero, el modelo sigue en la fila 0 aunque haya archivos.
        assert_eq!(row_of_key(&models, &matches, &key), Some(0));
        // Y un archivo se encuentra tras los modelos.
        let file_key = MentionKey::File("r".to_string(), "probe.rs".to_string());
        assert_eq!(row_of_key(&models, &matches, &file_key), Some(2));
        assert_eq!(row_of_key(&models, &matches, &MentionKey::File("r".to_string(), "otro.rs".to_string())), None);
    }

    #[test]
    fn los_abiertos_y_cambiados_van_primero_sin_romper_el_ranking() {
        let file = |rel: &str| Indexed { path: PathBuf::from(rel), rel: rel.to_string(), root: "r".into() };
        let files = vec![file("src/view.rs"), file("src/code/view.rs"), file("docs/view/notes.md")];
        let open = vec![PathBuf::from("docs/view/notes.md")];
        let changed = vec![PathBuf::from("src/code/view.rs")];
        let grouped: Vec<String> =
            group_mentions(files, &open, &changed).into_iter().map(|f| f.rel).collect();
        assert_eq!(grouped, vec!["docs/view/notes.md", "src/code/view.rs", "src/view.rs"]);
        // Sin abiertos ni cambiados, el orden no cambia.
        let files = vec![file("b.rs"), file("a.rs")];
        let grouped: Vec<String> =
            group_mentions(files, &[], &[]).into_iter().map(|f| f.rel).collect();
        assert_eq!(grouped, vec!["b.rs", "a.rs"]);
        // Abierto y cambiado a la vez va en abiertos, una sola vez.
        assert_eq!(
            group_of(Path::new("x.rs"), &[PathBuf::from("x.rs")], &[PathBuf::from("x.rs")]),
            MentionGroup::Open
        );
        assert_eq!(group_of(Path::new("y.rs"), &[], &[PathBuf::from("Y.RS")]), MentionGroup::Changed);
    }
}
